#![cfg_attr(
    not(all(feature = "requires-docker", feature = "integration-tests")),
    allow(dead_code)
)]

use std::{
    sync::{
        atomic::{AtomicU8, Ordering as AtomicOrdering},
        LazyLock,
    },
    time::Instant,
};

use async_trait::async_trait;
use shuttle_control::orchestrator::workers::{
    BeforeReceiveDirective, Error, HandleSqsMessage, HandlerDirective, SqsListener,
};

mod analytics;
mod codebuild;
mod ecs;
mod mailer;
mod ssm;
mod task_reconciliation;

pub static BEFORE_RECEIVE_COUNT: LazyLock<Counter> = LazyLock::new(Counter::default);
pub static AFTER_PROCESS_COUNT: LazyLock<Counter> = LazyLock::new(Counter::default);

#[derive(Eq, Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TestEvent {
    /// The event's "data"
    content: String,
}

#[derive(Debug, Default)]
pub struct Counter(AtomicU8);

#[allow(dead_code)]
impl Counter {
    /// Set counter's stored value
    pub fn set(&self, value: u8) {
        self.0.store(value, AtomicOrdering::SeqCst)
    }

    /// Get the counter's current value
    pub fn value(&self) -> u8 {
        self.0.load(AtomicOrdering::SeqCst)
    }

    /// Increment the counter's stored value by 1
    pub fn increment(&self) {
        self.set(self.value().saturating_add(1));
    }

    /// Decrement the counter's stored value by exactly 1
    pub fn decrement(&self) {
        self.set(self.value().saturating_sub(1));
    }
}

#[async_trait]
impl HandleSqsMessage<TestEvent> for SqsListener<TestEvent> {
    async fn pre_process_event(&self, _event: &serde_json::Value) -> Result<(), Error> {
        Ok(())
    }

    async fn process_event(
        &self,
        TestEvent { content: event }: &TestEvent,
    ) -> Result<HandlerDirective, Error> {
        let mut trx = self
            .db
            .db
            .begin()
            .await
            .map_err(|error| Error::State(error.into()))?;

        sqlx::query_as::<_, (i32,)>(
            "INSERT INTO test_sqs_listener (event) VALUES ($1) RETURNING CAST(id AS INT4) AS id;",
        )
        .bind(event)
        .fetch_one(&mut *trx)
        .await
        .map(|_| ())
        .map_err(|error| Error::State(error.into()))?;

        trx.commit()
            .await
            .map_err(|error| Error::State(error.into()))?;

        Ok(HandlerDirective::RemoveFromQueue)
    }

    async fn before_receive_messages(
        &self,
        last_received_at: &Instant,
    ) -> Result<BeforeReceiveDirective, (Error, String)> {
        if last_received_at.elapsed().as_secs_f32() < 1.5 {
            Ok(BeforeReceiveDirective::RetainCurrentValue)
        } else {
            BEFORE_RECEIVE_COUNT.increment();
            Ok(BeforeReceiveDirective::SetNextValue)
        }
    }

    async fn after_processed_message_batch(
        &self,
        _: &Instant,
        received: usize,
        process_errors: usize,
        delete_errors: usize,
    ) -> Result<(), (Error, String)> {
        if 0 == process_errors && 0 == delete_errors {
            AFTER_PROCESS_COUNT.set((received as u8).saturating_add(AFTER_PROCESS_COUNT.value()));
        }

        Ok(())
    }
}

#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local",
))]
mod requires_localstack {
    use std::time::Duration;

    use aws_sdk_sqs::{config::Config as SqsConfig, Client as SqsClient};
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_control::state::models::ProjectNonce;
    use testcontainers::{
        localstack::LocalStack,
        postgres::Postgres,
        testcontainers::{runners::AsyncRunner, ContainerAsync as TestContainer, ImageExt},
    };
    use tokio_util::sync::CancellationToken;

    use super::{SqsListener, TestEvent, AFTER_PROCESS_COUNT, BEFORE_RECEIVE_COUNT};
    use crate::util::DbInstance;

    const CREATE_TABLE_SQL: &str = "\
        CREATE TABLE IF NOT EXISTS test_sqs_listener ( \
           id     SERIAL PRIMARY KEY, \
           event  TEXT UNIQUE NOT NULL \
        ); \
    ";

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::new().await.unwrap()
    }

    #[fixture]
    async fn localstack_and_sqs_client() -> (TestContainer<LocalStack>, SqsClient) {
        let localstack = LocalStack::default()
            .with_tag("latest")
            .with_env_var("SERVICES", "sqs")
            .start()
            .await
            .unwrap();

        let endpoint = format!(
            "http://{}:{}",
            localstack.get_host().await.unwrap(),
            localstack.get_host_port_ipv4(4566).await.unwrap()
        );

        let config = SqsConfig::builder()
            .with_test_defaults()
            .region(aws_config::Region::new("eu-west-2"))
            .endpoint_url(endpoint)
            .build();

        (localstack, SqsClient::from_conf(config))
    }

    #[fixture]
    async fn listener(
        #[future] database: DbInstance,
        #[future] localstack_and_sqs_client: (TestContainer<LocalStack>, SqsClient),
    ) -> (
        SqsListener<TestEvent>,
        TestContainer<Postgres>,
        TestContainer<LocalStack>,
    ) {
        let (
            DbInstance {
                db,
                container: postgres,
                ..
            },
            (localstack, sqs),
        ): (DbInstance, (TestContainer<LocalStack>, SqsClient)) =
            (database.await, localstack_and_sqs_client.await);

        sqlx::raw_sql(CREATE_TABLE_SQL)
            .execute(&db.db)
            .await
            .unwrap();

        let queue_url = sqs
            .create_queue()
            .queue_name(format!("test-queue-{}", ProjectNonce::default().as_ref()))
            .send()
            .await
            .unwrap()
            .queue_url
            .unwrap();

        let listener = SqsListener::<TestEvent> {
            ctx: (),
            db,
            sqs,
            queue_url,
            token: CancellationToken::new(),
            phantom: Default::default(),
        };

        (listener, postgres, localstack)
    }

    /// Test that the `SqsListener` properly removes actioned events from its queue,
    /// but does *not* remove events it cannot handle properly
    #[rstest]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    #[timeout(Duration::from_secs(90))]
    async fn manages_sqs_queue_correctly(
        #[future] listener: (
            SqsListener<TestEvent>,
            TestContainer<Postgres>,
            TestContainer<LocalStack>,
        ),
    ) -> anyhow::Result<()> {
        // resolve the fixture futures
        #[allow(unused_variables)]
        let (mut listener, postgres, localstack): (
            SqsListener<TestEvent>,
            TestContainer<Postgres>,
            TestContainer<LocalStack>,
        ) = listener.await;

        // purely to ensure it's tested, let the listener re-resolve its queue URL
        listener.queue_url = listener.queue_name().to_string();
        listener.resolve_queue_url().await?;

        // start the listener in the "background"
        #[allow(unused_variables)]
        let handler = tokio::spawn(listener.clone().handle_events());

        // test the listener's `before_receive_messages` handling
        assert_eq!(
            BEFORE_RECEIVE_COUNT.value(),
            0,
            "the `before_receive_messages` clock should not have ticked yet"
        );

        // if the counter is never incremented, the test will timeout and de facto fail,
        // so this while loop serves as an analog for an equality assertion
        while 0 < BEFORE_RECEIVE_COUNT.value() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // ensure the rest test's "environment" is sane
        let (db_event_count,) =
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(id) FROM test_sqs_listener;")
                .fetch_one(&listener.db.db)
                .await?;

        assert_eq!(db_event_count, 0, "expected the db to be empty");
        assert_eq!(
            AFTER_PROCESS_COUNT.value(),
            0,
            "no messages should have been processed yet"
        );

        // create a dummy event to be processed
        let event = TestEvent {
            content: "\
            \"If you want to build a ship, don't drum up the men to gather wood, \
            divide the work, and give orders. Instead, teach them to yearn for \
            the vast and endless sea\" - Antoine de Saint-Exupéry
            "
            .to_string(),
        };

        // fire off the event as an SQS message
        listener
            .sqs
            .send_message()
            .queue_url(&listener.queue_url)
            .message_body(serde_json::to_string(&event)?)
            .send()
            .await?;

        // wait for the event to be processed
        while 0 < listener.unhandled_message_count().await {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        // assert that the message was handled as expected (simply entered into the db
        let (db_event_count,) =
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(id) FROM test_sqs_listener;")
                .fetch_one(&listener.db.db)
                .await?;

        assert_eq!(
            db_event_count, 1,
            "expected exactly one event to be in the database"
        );
        assert_eq!(
            AFTER_PROCESS_COUNT.value(),
            1,
            "exactly one message should have been processed"
        );

        // resend the same event again
        listener
            .sqs
            .send_message()
            .queue_url(&listener.queue_url)
            .message_body(serde_json::to_string(&event)?)
            .send()
            .await?;

        // give the listener a couple of seconds to pick up the message
        tokio::time::sleep(Duration::from_secs(2)).await;

        // the listener should have picked up, but failed to process the event due to
        // the UNIQUE constraint in database, so there should be no change in the database
        // *or* the `AFTER_PROCESS_COUNT`
        let (db_event_count,) =
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(id) FROM test_sqs_listener;")
                .fetch_one(&listener.db.db)
                .await?;

        assert_eq!(
            db_event_count, 1,
            "expected exactly one event to be in the database"
        );
        assert_eq!(
            AFTER_PROCESS_COUNT.value(),
            1,
            "exactly one message should have been processed"
        );

        // because the listener wasn't able to process the message, it should still
        // be "hanging around" in the queue (so to speak)
        let unhandled_count = listener.unhandled_message_count().await;

        assert_eq!(
            unhandled_count, 1,
            "expected exactly one event to still be in the queue"
        );

        Ok(())
    }
}
