use std::time::Duration;

use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, State, WebSocketUpgrade,
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use http::StatusCode;
use shuttle_common::models::{
    auth::{KeyMessage, TokenMessage},
    error::ApiError,
};
use sqlx::postgres::PgListener;
use tracing::{info_span, instrument, Instrument, Span};

use crate::{
    api::ApiState,
    config::ShuttleEnv,
    state::{
        models::{DeviceAuthRecord, DeviceAuthSessionChange},
        types::DeviceAuthToken,
        users::User,
        Database,
    },
};

#[utoipa::path(
    post,
    path = "/device-auth/{token}",
    tags = ["skip-contract-tests"],
    params(("token" = DeviceAuthToken, Path)),
    responses(
        (status = ACCEPTED),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
    shuttle.device_auth.token = %token,
))]
pub async fn post_device_auth_token(
    user: User,
    State(ApiState { db, .. }): State<ApiState>,
    Path(token): Path<DeviceAuthToken>,
) -> Result<StatusCode, ApiError> {
    db.finalize_device_auth_token(&token, &user.id).await?;

    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    get,
    path = "/device-auth/ws",
    responses(
        (status = SWITCHING_PROTOCOLS),
        (status = BAD_REQUEST),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.device_auth.token,
))]
pub async fn get_device_auth_websocket(
    State(ApiState {
        db, shuttle_env, ..
    }): State<ApiState>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    // Start the auth "session" by generating a token and adding into the DB
    let token = db.create_device_auth_token().await?;

    let current_span = Span::current();
    current_span.record("shuttle.device_auth.token", token.as_ref());

    // Create a listener for changes to the `device_auth_sessions` table
    // Note: we do this *after* inserting the newly created token, meaning
    // we won't get a notification for its insertion - only a notification
    // for any `UPDATE`s made to it
    let listener = match db.create_listener("device_auth_session_changes").await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!(
                %token,
                error = &e as &dyn std::error::Error,
                "failed to create listener"
            );
            return Err(ApiError::internal("Failed to create listener"));
        }
    };

    let ws_span = info_span!(
        parent: None,
        "handle_device_auth_flow",
        "shuttle.device_auth.token" = %token.as_ref(),
    );
    ws_span.follows_from(current_span);

    Ok(ws
        // we don't read messages and only send small ones, so set this fairly low to prevent abuse
        .max_message_size(8192)
        .on_failed_upgrade(|e| {
            tracing::warn!(
                error = &e as &dyn std::error::Error,
                "failed to upgrade websocket"
            );
        })
        .on_upgrade(move |websocket| async move {
            handle_device_auth_flow(db, token, listener, websocket, shuttle_env)
                .instrument(ws_span)
                .await
        }))
}

pub async fn handle_device_auth_flow(
    db: Database,
    token: DeviceAuthToken,
    listener: PgListener,
    websocket: WebSocket,
    shuttle_env: ShuttleEnv,
) {
    // Split the websocket into a sender/receiver pair
    // Note: this lets us listen for the "hang up" event on the receiver while we use
    // the sender to communicate the necessary data to the waiting Shuttle CLI instance
    let (mut sender, mut receiver) = websocket.split();

    // Send the requested auth token to the Shuttle CLI instance on the other end
    if let Err(e) = sender
        .send(Message::Text(
            serde_json::to_string(&TokenMessage {
                token: token.to_string(),
                url: Some(format!(
                    "{}/device-auth?token={}",
                    shuttle_env.console_base_url(),
                    token.as_ref()
                )),
            })
            .unwrap()
            .into(),
        ))
        .await
    {
        // If we weren't able to send the initial token, we can't proceed
        // with the auth process, so we'll early exit.
        tracing::error!(
            error = &e as &dyn std::error::Error,
            "error sending initial auth token to client"
        );
        return;
    };

    // Use the `receiver` half of the split websocket to watch for when the connection
    // closes and allow the handler to exit (instead of waiting forever)
    let exit_on_close = async move {
        while receiver.next().await.is_some() {
            continue;
        }
    };

    // Use the `sender` half of the split websocket, along with the `PgListener` we
    // created earlier to send the authenticated user's API key to the waiting CLI
    // instance once the user has completed the in-browser auth process
    let send_api_key_on_completion = async move {
        let mut stream = listener.into_stream();

        loop {
            // wait for the next notification from the listener
            let notification = match stream.try_next().await {
                Ok(Some(notification)) => notification,
                Ok(None) => {
                    continue;
                }
                Err(e) => {
                    tracing::error!(
                        error = &e as &dyn std::error::Error,
                        "error listening for device auth db change notification"
                    );
                    break;
                }
            };

            // decode the notification and ...
            let (user_lookup, user_id) =
                match serde_json::from_str::<DeviceAuthSessionChange>(notification.payload()) {
                    // ... if it matches the `token`, and hasn't been "completed" yet, pull the
                    // associated user record from the DB
                    Ok(DeviceAuthSessionChange {
                        record:
                            DeviceAuthRecord {
                                user_id: Some(user_id),
                                completed_at: Some(_),
                                token: session_token,
                                ..
                            },
                        ..
                    }) if token == session_token => {
                        (db.get_bare_user_by_id(&user_id).await, user_id)
                    }
                    // ... if it's a valid notification, but doesn't pertain to the specific token
                    // we created, skip to the next iteration of the loop
                    Ok(_) => {
                        continue;
                    }
                    // ... if it's not decodable, something may either be wrong on the database
                    // side of things, or there's a problem in our code. Either way, we'll log
                    // an error about it so the engineering team can fix it, and break out of the
                    // loop so we don't continue hitting the same problem potentially endlessly
                    Err(e) => {
                        tracing::error!(
                            payload = %notification.payload(),
                            error = &e as &dyn std::error::Error,
                            "error deserializing device auth db change notification"
                        );
                        break;
                    }
                };

            // Inspect the returned user record and ...
            let user = match user_lookup {
                // ... if it's good, carry on
                Ok(Some(user)) => user,
                // ... if no matching user exists, something has gone horribly wrong in the database.
                // Log an error so the engineering team can address it, and break out of the loop
                Ok(None) => {
                    tracing::error!(
                        %user_id,
                        "no user found for `user_id` associated with auth token"
                    );
                    break;
                }
                // ... if the lookup returned an error, log it out so that the engineering team
                // can address it and break out of the loop
                Err(e) => {
                    tracing::error!(
                        %user_id,
                        error = &e as &dyn std::error::Error,
                        "error fetching user by id"
                    );
                    break;
                }
            };

            // At this point, the auth token has been "resolved" by the user from their end,
            // we just need to send the API key to the waiting CLI instance
            if let Err(error) = sender
                .send(Message::Text(
                    serde_json::to_string(&KeyMessage {
                        api_key: user.key.expose().as_ref().to_owned(),
                    })
                    .unwrap()
                    .into(),
                ))
                .await
            {
                // If we weren't able to send the API key though, be sure to log the error so
                // that engineering can troubleshoot if need be
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "error sending API key to CLI websocket"
                );
            };

            // Now that we've sent the CLI instance its auth token, the token has been "resolved",
            // and we've sent the associated user API key to the waiting CLI instance, we're done
            // and can thus stop looping
            break;
        }

        // Close our "half" of the websocket
        if let Err(e) = sender.close().await {
            tracing::error!(
                error = &e as &dyn std::error::Error,
                "error closing websocket connection to user"
            );
        }
    }
    .in_current_span();

    // Wait for either
    // - the auth session to complete
    // - the CLI to close the connection
    // - a timeout
    // then exit this websocket handler
    tokio::select! {
        _ = send_api_key_on_completion => {}
        _ = exit_on_close => {}
        _ = tokio::time::sleep(Duration::from_secs(5 * 60)) => {
            tracing::warn!("device auth websocket timed out");
        }
    }
}
