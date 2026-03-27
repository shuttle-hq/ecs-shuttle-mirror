use std::collections::HashMap;

use async_trait::async_trait;
use auth0_client::{
    users::{OperateUsers, UserResponse},
    Auth0Client,
};
use sendgrid::v3::Sender;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use crate::{
    config::{SecretArgs, ShuttleEnv},
    email::{send_email, ShuttleEmailData},
};

use super::{Error, HandleSqsMessage, HandlerDirective, SqsListener};

pub type MailEventsWorker = SqsListener<MailerSqsEvent, MailWorkerCtx>;

#[async_trait]
impl HandleSqsMessage<MailerSqsEvent> for MailEventsWorker {
    async fn pre_process_event(&self, event: &serde_json::Value) -> Result<(), Error> {
        tracing::debug!("Received SQS mailer event: {:?}", event);
        Ok(())
    }
    async fn process_event(&self, event: &MailerSqsEvent) -> Result<HandlerDirective, Error> {
        tracing::debug!("Processing SQS mailer event: {:?}", event);
        process_mail_event(event, &self.ctx).await
    }
}

/// Internal representation of messages on the internal service mailer sqs queue. This struct is
/// serialized with a `template_id` field, resolved from the parameters type, to represent the
/// template used by our mailing SaaS platform.
#[derive(Eq, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MailerSqsEvent {
    /// The Auth0 user id, represented in the same column in the DB users table
    pub auth0_id: String,
    /// Email template parameters to populate Sendgrid to assemble the email
    pub parameters: ShuttleEmailData,
}

#[derive(Clone)]
pub struct MailWorkerCtx {
    pub auth0: Auth0Client,
    pub sendgrid: Sender,
    pub env: ShuttleEnv,
}

impl MailWorkerCtx {
    pub fn new(secrets: &SecretArgs, env: ShuttleEnv) -> Self {
        Self {
            auth0: Auth0Client::new(
                &secrets.auth0_creds_id,
                &secrets.auth0_creds_secret,
                &secrets.auth0_domain,
                &secrets.auth0_audience,
            ),
            sendgrid: Sender::new(secrets.sendgrid_api_token.to_owned(), None),
            env,
        }
    }
}

/// Process mail events fetched from the SQS queue
#[tracing::instrument(
    skip_all,
    fields(
        auth0.user.id = event.auth0_id,
        sendgrid.template.id = tracing::field::Empty,
    )
)]
pub async fn process_mail_event(
    event: &MailerSqsEvent,
    ctx: &MailWorkerCtx,
) -> Result<HandlerDirective, Error> {
    let event_span = tracing::Span::current();

    let MailerSqsEvent {
        auth0_id,
        parameters,
    } = event;

    tracing::debug!("Fetching user data from Auth0 for: {}", auth0_id);

    let span = tracing::info_span!("mail.auth0_get_user");
    let UserResponse {
        name,
        nickname,
        email: Some(email),
        ..
    } = ctx.auth0.get_user(auth0_id).instrument(span).await?
    else {
        // Most likely Dev and Staging, but if an auth0 record returns without an email,
        // we don't requeue the message, we drop and continue processing
        tracing::error!("Couldn't find auth0 email address in auth0 for user: {auth0_id}");
        return Ok(HandlerDirective::RemoveFromQueue);
    };

    event_span.record("sendgrid.template.id", parameters.template_id());

    // TODO?: Refactor this into UserManager::send_email and inject the name and nickname there
    let extra_fields =
        HashMap::from([("name".to_owned(), name), ("nickname".to_owned(), nickname)]);
    send_email(
        &ctx.sendgrid,
        &email,
        parameters,
        Some(extra_fields),
        ctx.env,
    )
    .await?;

    Ok(HandlerDirective::RemoveFromQueue)
}
