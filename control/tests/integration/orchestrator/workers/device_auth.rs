//! ## Integration Tests For `control`'s Device Auth Endpoint(s)

#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use std::net::{Ipv4Addr, SocketAddr};

    use anyhow::Result;
    use axum::{
        body::{Body, HttpBody},
        http::{Method, Request, StatusCode},
    };
    use futures_util::StreamExt;
    use pretty_assertions::{assert_eq, assert_str_eq};
    use rstest::{fixture, rstest};
    use serde_json::Value as JsonValue;
    use shuttle_control::{api::ApiState, config::ServiceConfig};
    use tower::{Service, ServiceExt};

    use crate::util::{defer, DbInstance};

    #[fixture]
    async fn control_and_db() -> Result<(ApiState, DbInstance)> {
        let db = DbInstance::new().await?;
        let control = ApiState::for_tests(
            ServiceConfig::for_tests(db.config.clone()),
            Some(db.db.clone()),
        )
        .await?;

        Ok((control, db))
    }

    /// Test the basic "happy path" of `control`'s "automated" device auth flow
    #[rstest]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn handles_simple_auth_flow(
        #[future] control_and_db: Result<(ApiState, DbInstance)>,
    ) -> Result<()> {
        // Let the fixture setup usable `ApiState` and `DbInstance` instances
        let (control, db): (ApiState, DbInstance) = control_and_db.await?;

        // Convert the `ApiState` into an `axum::Router`
        let mut router = control.into_router("-");

        // Set up `control`'s `axum::Router` to be run as a server
        let server = axum::Server::bind(&SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))
            .serve(router.clone().into_make_service());

        // Grab the hostname and port number the server is running on before `server`
        // is consumed by `tokio::spawn`, so we know where to direct requests
        let control_api = server.local_addr();

        // Run the router in a background task so we can connect to it the same way
        // a user's CLI instance would (i.e. via `tokio_tungstenite`)
        let server_handle = tokio::spawn(server);

        // Grab the value of the expected user api key as well, before `db` is passed entirely
        // into a `defer` callable, so we can make the necessary assertions against it
        let expected_api_key = db.user.key.clone().expose().as_ref().to_string();

        // In case anything in the rest of the test panics or fails, ensure that
        // the server we just peeled off into the background doesn't continue to run
        // on the test suite's event loop, and potentially goof up other tests
        let deferred = defer(|| {
            server_handle.abort();
        });

        // Open the websocket connection to start the auth process, then ...
        let (mut socket, _) =
            tokio_tungstenite::connect_async(format!("ws://{control_api}/device-auth/ws")).await?;

        // ... wait for `control` to send us an auth token, and ...
        let token = loop {
            let response = match socket.next().await.transpose()? {
                None => {
                    continue;
                }
                Some(message) if message.is_text() => {
                    serde_json::from_str::<JsonValue>(message.to_text()?)?
                }
                Some(message) => {
                    panic!("unexpected variant for initial auth token message: {message:?}")
                }
            };

            if let JsonValue::Object(mut response) = response {
                match response.remove("token") {
                    Some(JsonValue::String(token)) => break token,
                    None => {
                        panic!("missing 'token' field in initial auth token message: {response:?}")
                    }
                    Some(value) => {
                        panic!("unexpected datatype for 'token' field in initial auth token message: {value:?}")
                    }
                }
            }

            panic!("unexpected shape for initial auth token message: {response:?}")
        };

        // ... prepare the "counter-sign" request, and ...
        let auth_request = Request::builder()
            .uri(format!("http://{control_api}/device-auth/{token}"))
            .method(Method::POST)
            .header("Authorization", format!("Bearer {}", &expected_api_key))
            .body(Body::empty())?;

        // ... send it to `control` to trigger the second half of the auth process.
        let mut response = router.ready().await?.call(auth_request).await?;

        // `control` should respond with a status code of `202` (accepted) to a
        // valid, authenticated request that it was able to update the db with
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        // the response intentionally has an empty body, however, as it is (currently)
        // designed exclusively for use by machines / automated systems
        let response_body = response.data().await.transpose()?.unwrap_or_default();

        assert!(
            response_body.is_empty(),
            "expected an empty response body, but got: {response_body:?}",
        );

        // When we sent the "counter-sign" to `control`, it updated the DB so that the token
        // we sent would be associated to the `user_id` of the user we were "logged in" as at
        // the time. The DB, in turn, sent out a change notification for any affected row(s).
        //
        // In the handler instance that's currently holding open the other "end" of our websocket
        // here, `control` is listening for a change notification for the specific token it sent
        // us to begin with. Once it receives it, it will then pull the matching API key from
        // the `users` table and send it down the wire to us.
        //
        // So, now we just need to wait for it do exactly that, and ...
        let api_key = loop {
            let response = match socket.next().await.transpose()? {
                None => {
                    continue;
                }
                Some(message) if message.is_text() => {
                    serde_json::from_str::<JsonValue>(message.to_text()?)?
                }
                Some(message) => {
                    panic!("unexpected variant for user api key message: {message:?}")
                }
            };

            if let JsonValue::Object(mut response) = response {
                match response.remove("api_key") {
                    Some(JsonValue::String(key)) => break key,
                    None => {
                        panic!("missing 'api_key' field in user api key message: {response:?}")
                    }
                    Some(value) => {
                        panic!("unexpected datatype for 'api_key' field in user api key message: {value:?}")
                    }
                }
            }

            panic!("unexpected shape for user api key message: {response:?}")
        };

        // ... check that we got the key we were expecting to 😁
        assert_str_eq!(api_key, expected_api_key);

        // Finish by triggering the deferred cleanup we "scheduled" at the start of the test
        drop(deferred);

        Ok(())
    }
}
