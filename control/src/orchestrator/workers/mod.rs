use std::{marker::PhantomData, time::Instant};

use async_trait::async_trait;
use aws_sdk_sqs::{types::error::QueueDoesNotExist, Error as SqsError};
use sendgrid::SendgridError;
use tokio_util::sync::CancellationToken;
use tracing::{instrument, Instrument};

use crate::{
    config::aws_config_defaults,
    state::{types::InvalidId, Database},
};

pub mod background;
pub mod codebuild;
pub mod ecs;
pub mod mailer;

pub use self::{codebuild::CodeBuildStatusWorker, ecs::EcsEventsWorker};

#[derive(Eq, Copy, Clone, Debug, PartialEq)]
pub enum HandlerDirective {
    Requeue,
    RemoveFromQueue,
}

#[derive(Eq, Copy, Clone, Debug, PartialEq)]
pub enum BeforeReceiveDirective {
    SetNextValue,
    RetainCurrentValue,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqs(#[from] SqsError),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    State(#[from] crate::state::error::Error),

    #[error(transparent)]
    InvalidId(#[from] InvalidId),

    #[error(transparent)]
    Orchestrator(#[from] crate::orchestrator::Error),

    #[error(transparent)]
    Auth0(#[from] auth0_client::error::Error),

    #[error(transparent)]
    Sendgrid(#[from] SendgridError),

    #[error(r#"Unknown event type "{0}": {1:?}"#)]
    UnknownEventType(String, Box<dyn Send + Sync + std::fmt::Debug>),

    #[error("Event refers to unresolvable target: {0}")]
    UnresolvedEventTarget(String),
}

impl Error {
    pub fn from_sqs(err: impl Into<SqsError>) -> Self {
        Self::Sqs(err.into())
    }
}

#[async_trait]
pub trait HandleSqsMessage<T> {
    #[track_caller]
    /// Persist the raw event as JSON for later use.
    async fn pre_process_event(&self, event: &serde_json::Value) -> Result<(), Error>;

    /// Inspect the supplied `Event`, and update `control`'s internal state appropriately / as needed
    #[track_caller]
    async fn process_event(&self, event: &T) -> Result<HandlerDirective, Error>;

    /// Some (optional) action that should be performed immediately before receiving the next batch
    /// of messages.
    ///
    /// > Note: implementors should return:
    /// >   - `Ok(BeforeReceiveDirective::RetainCurrentValue)` to indicate that no error occurred,
    /// >      but that the `last_received_at` ticker should not be reset
    /// >   - `Ok(BeforeReceiveDirective::SetNextValue)` to indicate that the operation was successful,
    /// >      and the `last_received_at` ticker should be advanced
    /// >   - `Err((Error, String))` to indicate that an error occurred,
    /// >      and should be logged (where the provided `String` value will
    /// >      be used as the log "prefix")
    #[track_caller]
    #[allow(unused_variables)]
    async fn before_receive_messages(
        &self,
        last_received_at: &Instant,
    ) -> Result<BeforeReceiveDirective, (Error, String)> {
        Ok(BeforeReceiveDirective::SetNextValue)
    }

    /// Some (optional) action that should be performed immediately after processing the most
    /// recently received batch  of messages
    #[track_caller]
    #[allow(unused_variables)]
    async fn after_processed_message_batch(
        &self,
        last_batch_end_at: &Instant,
        last_batch_size: usize,
        process_error_count: usize,
        delete_error_count: usize,
    ) -> Result<(), (Error, String)> {
        Ok(())
    }
}

/// Syncs `control`'s internal state with the real-world AWS state by processing
/// events received via SQS from AWS EventBridge
#[derive(Clone)]
pub struct SqsListener<Event, Ctx = ()> {
    /// Extra clonable context for this type of SQS listener, for example more config fields and clients
    pub ctx: Ctx,

    /// The worker's database connection
    pub db: Database,

    /// The worker's bound SQS client instance
    pub sqs: aws_sdk_sqs::Client,

    /// The worker's bound `CancellationToken`, used for synchronizing graceful
    /// shutdown behavior between `control`'s components
    pub token: CancellationToken,

    /// The URL of the SQS queue the worker should process event messages from
    pub queue_url: String,

    /// Marker for the listener's associated lifetime and generic event type
    pub phantom: PhantomData<Event>,
}

impl<Event, Ctx> SqsListener<Event, Ctx>
where
    Event: Send + Sync + std::fmt::Debug + serde::de::DeserializeOwned,
    SqsListener<Event, Ctx>: HandleSqsMessage<Event>,
    Ctx: Sync,
{
    /// ### Arguments
    ///
    /// * `ctx` - The clonable context that this type of listener uses (similar to axum state).
    /// * `db` - The [`Database`](Database) connection to be used by the worker.
    /// * `queue` - Either the name or URL of the SQS queue. If a queue name is provided,
    ///   it will be automatically resolved to a queue URL.
    /// * `token` - A [`CancellationToken`](CancellationToken) for coordinating graceful shutdown.
    ///
    /// ### Errors
    ///
    /// This function will return an error if:
    /// - The AWS configuration fails to load
    /// - The queue URL cannot be resolved (if a queue name was provided)
    ///
    /// ### Usage
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// # use shuttle_control::state::Database;
    /// # use shuttle_control::orchestrator::events::codebuild::CodeBuildEvent;
    /// # use shuttle_control::orchestrator::workers::SqsListener;
    /// # use tokio_util::sync::CancellationToken;
    /// # let db_pool = sqlx::postgres::PgPool::connect("connection_string").await?;
    /// let db = Database::new(db_pool);
    /// let token = CancellationToken::new();
    ///
    /// // Using a queue name
    /// let worker1: SqsListener<CodeBuildEvent> = SqsListener::new(
    ///     (),
    ///     db.clone(),
    ///     "internal-service-mailer.fifo",
    ///     CancellationToken::new(),
    /// ).await?;
    ///
    /// // Using a queue URL
    /// let worker2: SqsListener<CodeBuildEvent> = SqsListener::new(
    ///     (),
    ///     db,
    ///     "https://sqs.eu-west-2.amazonaws.com/111122223333/internal-service-mailer.fifo",
    ///     CancellationToken::new(),
    /// ).await?;
    ///
    /// # Ok(())
    /// # }
    /// ```
    pub async fn new(
        ctx: Ctx,
        db: Database,
        queue_url: &str,
        token: CancellationToken,
    ) -> Result<Self, Error> {
        let mut worker = Self {
            ctx,
            db,
            token,
            sqs: aws_sdk_sqs::Client::new(&aws_config_defaults().await),
            queue_url: String::from(queue_url),
            phantom: Default::default(),
        };

        worker.resolve_queue_url().await?;

        Ok(worker)
    }

    /// The human-readable name of the handler's target SQS queue
    pub fn queue_name(&self) -> &str {
        self.queue_url
            .rsplit_once('/')
            .map(|(_, name)| name)
            .unwrap_or(&self.queue_url)
    }

    /// If the instance's `queue_url` is not an actual HTTP URI,
    /// assume it is a queue's human-readable name and attempt to
    /// resolve its actual URL from SQS
    #[instrument(skip_all)]
    pub async fn resolve_queue_url(&mut self) -> Result<(), Error> {
        if self.queue_url.parse::<http::Uri>().is_err() {
            self.queue_url = self
                .sqs
                .get_queue_url()
                .queue_name(&self.queue_url)
                .send()
                .instrument(tracing::info_span!(
                    "sqs_resolve_queue_url",
                    "shuttle.sqs.client" = true
                ))
                .await
                .map_err(Error::from_sqs)?
                .queue_url
                .ok_or_else(|| {
                    Error::Sqs(SqsError::QueueDoesNotExist(
                        QueueDoesNotExist::builder()
                            .message(&self.queue_url)
                            .build(),
                    ))
                })?;
        }

        Ok(())
    }

    /// Receive a batch of messages from the target SQS queue,
    /// returning the received messages as a collection of SQS
    /// message handle / `Event` pairs
    #[cfg_attr(not(any(test, feature = "integration-tests")), instrument(skip_all))]
    pub async fn receive_messages(&self) -> Vec<(String, Event)> {
        match self
            .sqs
            .receive_message()
            .queue_url(&self.queue_url)
            .send()
            .instrument(tracing::info_span!(
                "sqs_receive_messages",
                "shuttle.sqs.client" = true
            ))
            .await
        {
            Err(error) => {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    queue = self.queue_name(),
                    "could not receive messages from queue"
                );
                Vec::new()
            }
            Ok(batch) => {
                let mut handles_and_events = Vec::new();

                for (message, handle) in batch.messages.into_iter().flatten().flat_map(|message| {
                    if let (Some(body), Some(handle)) = (message.body(), message.receipt_handle()) {
                        Some((body.to_string(), handle.to_string()))
                    } else {
                        tracing::warn!(
                            ?message,
                            queue_name = self.queue_name(),
                            "declining to process malformed message"
                        );
                        None
                    }
                }) {
                    match serde_json::from_str::<serde_json::Value>(&message) {
                        Err(error) => {
                            tracing::error!(
                                message,
                                error = &error as &dyn std::error::Error,
                                queue_name = self.queue_name(),
                                "failed to deserialize message body"
                            );
                        }
                        Ok(value) => {
                            if let Err(error) =
                                <Self as HandleSqsMessage<Event>>::pre_process_event(self, &value)
                                    .await
                            {
                                tracing::error!(
                                    message,
                                    error = &error as &dyn std::error::Error,
                                    queue_name = self.queue_name(),
                                    "failed to pre-process event from message body"
                                );
                            };

                            match serde_json::from_value::<Event>(value) {
                                Ok(event) => {
                                    handles_and_events.push((handle, event));
                                }
                                Err(error) => {
                                    tracing::error!(
                                        message,
                                        error = &error as &dyn std::error::Error,
                                        queue_name = self.queue_name(),
                                        "failed to deserialize message body as event"
                                    );
                                }
                            };
                        }
                    }
                }

                handles_and_events
            }
        }
    }

    /// Handle incoming events from the configured queue
    pub async fn handle_events(self) {
        let (mut last_received_at, mut last_batch_end_at) = (Instant::now(), Instant::now());

        while !self.token.is_cancelled() {
            match <Self as HandleSqsMessage<Event>>::before_receive_messages(
                &self,
                &last_received_at,
            )
            .await
            {
                Ok(BeforeReceiveDirective::RetainCurrentValue) => {}
                Ok(BeforeReceiveDirective::SetNextValue) => {
                    last_received_at = Instant::now();
                }
                Err((error, message)) => {
                    tracing::error!(error = &error as &dyn std::error::Error, "{}", message);
                }
            };

            let (mut last_batch_size, mut process_error_count, mut delete_error_count) =
                (0usize, 0usize, 0usize);

            for (handle, event) in self.receive_messages().await {
                last_batch_size += 1;

                match <Self as HandleSqsMessage<Event>>::process_event(&self, &event).await {
                    // If the handler has explicitly told us to remove the processed message from
                    // the queue, the message assumed to have been handled without issue
                    Ok(HandlerDirective::RemoveFromQueue) => {}

                    // If the handler has explicitly told us to requeue the message, the assumption
                    // is that it *can* handle the message but declined to for some implementation
                    // specific reason, and is expecting the message to be picked back up again and
                    // processed properly in a future batch of messages
                    Ok(HandlerDirective::Requeue) => {
                        continue;
                    }

                    // If the event couldn't be handled, skip straight to the next handle/message pair
                    // without removing it from the queue. The queue configuration in SQS will ensure
                    // that `control` will either pick it back up and try again, or the event will be
                    // pushed into the appropriate `unhandled-{...}-events` queue for later troubleshooting
                    Err(error) => {
                        process_error_count += 1;
                        tracing::error!(
                            ?event,
                            error = &error as &dyn std::error::Error,
                            "failed to handle event"
                        );
                        continue;
                    }
                }

                // If we (somehow) couldn't delete the message from
                // the queue, log out an error so that DataDog can
                // alert the engineering team that something's wrong
                if let Err(error) = self
                    .sqs
                    .delete_message()
                    .queue_url(&self.queue_url)
                    .receipt_handle(&handle)
                    .send()
                    .instrument(tracing::info_span!(
                        "sqs_delete_message",
                        "shuttle.sqs.client" = true
                    ))
                    .await
                {
                    delete_error_count += 1;
                    tracing::error!(
                        error = &error as &dyn std::error::Error,
                        "failed to remove message from queue"
                    );
                }
            }

            if let Err((error, message)) =
                <Self as HandleSqsMessage<Event>>::after_processed_message_batch(
                    &self,
                    &last_batch_end_at,
                    last_batch_size,
                    process_error_count,
                    delete_error_count,
                )
                .await
            {
                tracing::error!(error = &error as &dyn std::error::Error, "{}", message);
            };

            last_batch_end_at = Instant::now();
        }

        // If the worker's token has been cancelled, `control`
        // is in the process of gracefully shutting down
        tracing::info!(queue = self.queue_name(), "shutting down queue listener");
    }
}

#[cfg(any(test, feature = "integration-tests"))]
impl<Event> SqsListener<Event> {
    #[allow(dead_code)]
    /// The total number of unhandled messages in the listener's configured queue
    pub async fn unhandled_message_count(&self) -> u64 {
        use aws_sdk_sqs::types::QueueAttributeName::{
            ApproximateNumberOfMessages, ApproximateNumberOfMessagesDelayed,
            ApproximateNumberOfMessagesNotVisible,
        };

        let mut attributes = self
            .sqs
            .get_queue_attributes()
            .queue_url(&self.queue_url)
            .set_attribute_names(Some(vec![
                ApproximateNumberOfMessages,
                ApproximateNumberOfMessagesDelayed,
                ApproximateNumberOfMessagesNotVisible,
            ]))
            .send()
            .await
            .unwrap()
            .attributes
            .unwrap();

        let visible = attributes
            .entry(ApproximateNumberOfMessages)
            .or_default()
            .parse::<u64>()
            .unwrap();

        let delayed = attributes
            .entry(ApproximateNumberOfMessagesDelayed)
            .or_default()
            .parse::<u64>()
            .unwrap();

        let invisible = attributes
            .entry(ApproximateNumberOfMessagesNotVisible)
            .or_default()
            .parse::<u64>()
            .unwrap();

        visible + delayed + invisible
    }
}
