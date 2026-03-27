//! ## Integration Tests For `control`'s ECS Events handler

#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use std::sync::Arc;
    use std::{path::PathBuf, str::FromStr};

    use chrono::{DateTime, Utc};
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_common::models::deployment::DeploymentState;
    use shuttle_control::github::GitHubApi;
    use shuttle_control::state::users::SqsMailerClient;
    use shuttle_control::{
        orchestrator::{
            events::ecs::{EcsEvent, EcsTaskState},
            workers::ecs::process_ecs_event,
        },
        state::{
            models::TaskState,
            types::{EcsDeploymentId, TaskId},
        },
    };

    use crate::util::{read_test_events, DbInstance};

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::new().await.unwrap()
    }

    #[rstest]
    #[case::ecs_maintenance_deployment(
        "proj_01JAV71TFVF70B3CC6S032RFHQ",
        "ecs-svc/0038612721299988918",
        "ecs-maintenance-deployment",
        &[
            TaskState {
                id: TaskId::from_str("task_id").unwrap(),
                event_version: 11,
                task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/production-user-cluster-fargate-1/847e7eb922ad4b39a0eef369877fa19f".to_string(),
                state: EcsTaskState::Stopped,
                desired_state: EcsTaskState::Stopped,
                ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/0038612721299988918").unwrap(),
                started_at: Some(DateTime::from_str("2024-11-12T13:38:26.236Z").unwrap()),
                stopping_at: Some(DateTime::from_str("2024-12-08T04:21:27.008Z").unwrap()),
                stopped_at: Some(DateTime::from_str("2024-12-08T04:23:26.046Z").unwrap()),
                stopped_reason: Some("Service proj_01JAV71TFVF70B3CC6S032RFHQ: ECS is performing maintenance on the underlying infrastructure hosting the task".to_string()),
                stop_code: Some("ServiceSchedulerInitiated".to_string()),
                inserted_at: Utc::now(),
                updated_at: Utc::now()
            },
            TaskState {
                id: TaskId::from_str("task_id").unwrap(),
                event_version: 4,
                task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/production-user-cluster-fargate-1/13aef7e586f245c8950c5d778c7e2487".to_string(),
                state: EcsTaskState::Running,
                desired_state: EcsTaskState::Running,
                ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/0038612721299988918").unwrap(),
                started_at: Some(DateTime::from_str("2024-12-08T04:21:25.598Z").unwrap()),
                stopping_at: None,
                stopped_at: None,
                stopped_reason: None,
                stop_code: None,
                inserted_at: Utc::now(),
                updated_at: Utc::now()
            },
        ],
        DeploymentState::Running
    )]
    #[case::stopped_deployment(
        "proj_01JJSF0T70DG05SHJZ6XR9E4X4",
        "ecs-svc/3316443386669200002",
        "stopped-deployment",
        &[TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 11,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/b30ed12d5aca4dbba6507d7587f0db74".to_string(),
            state: EcsTaskState::Stopped,
            desired_state: EcsTaskState::Stopped,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/3316443386669200002").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-29T16:45:29.606Z").unwrap()),
            stopping_at: Some(DateTime::from_str("2025-01-29T18:05:37.821Z").unwrap()),
            stopped_at: Some(DateTime::from_str("2025-01-29T18:07:37.189Z").unwrap()),
            stopped_reason: Some("Scaling activity initiated by (deployment ecs-svc/3316443386669200002)".to_string()),
            stop_code: Some("ServiceSchedulerInitiated".to_string()),
            inserted_at: Utc::now(),
            updated_at: Utc::now()
        }],
        DeploymentState::Stopped
    )]
    #[case::single_healthy_completed_deployment(
        "proj_01JJKZ27J8YH3RXD5Q4Y7ZMKM7",
        "ecs-svc/7687599285894846450",
        "single-healthy-completed-deployment",
        &[TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 6,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/5df5ac62ec874202a1852ed730a59771".to_string(),
            state: EcsTaskState::Running,
            desired_state: EcsTaskState::Running,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/7687599285894846450").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-27T13:30:15.074Z").unwrap()),
            stopping_at: None,
            stopped_at: None,
            stopped_reason: None,
            stop_code: None,
            inserted_at: Utc::now(),
            updated_at: Utc::now()
        }],
        DeploymentState::Running
    )]
    #[case::single_failed_deployment(
        "proj_01JJRQG2TXYFWAKEBN23MAAR7A",
        "ecs-svc/5529211669539429548",
        "single-failed-deployment",
        // First one task is launched, and stopped due to failure, then it retries three times
        // before the deployment circuit breaker kicks in.
        &[TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 9,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/e99c2cfa6cd84763a36c23b1fa35c37c".to_string(),
            state: EcsTaskState::Stopped,
            desired_state: EcsTaskState::Stopped,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/5529211669539429548").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-29T09:54:19.554Z").unwrap()),
            stopping_at: Some(DateTime::from_str("2025-01-29T09:55:02.476Z").unwrap()),
            stopped_at: Some(DateTime::from_str("2025-01-29T09:55:16.836Z").unwrap()),
            stopped_reason: Some("Essential container in task exited".to_string()),
            stop_code: Some("EssentialContainerExited".to_string()),
            inserted_at: Utc::now(),
            updated_at: Utc::now(),
        },
        TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 8,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/441c6d5086164471b322e139a2b1b0b1".to_string(),
            state: EcsTaskState::Stopped,
            desired_state: EcsTaskState::Stopped,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/5529211669539429548").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-29T09:55:40.393Z").unwrap()),
            stopping_at: Some(DateTime::from_str("2025-01-29T09:56:20.924Z").unwrap()),
            stopped_at: Some(DateTime::from_str("2025-01-29T09:56:35.005Z").unwrap()),
            stopped_reason: Some("Essential container in task exited".to_string()),
            stop_code: Some("EssentialContainerExited".to_string()),
            inserted_at: Utc::now(),
            updated_at: Utc::now(),
        },
        TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 7,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/cff1115fee7d4283865330bf92359d56".to_string(),
            state: EcsTaskState::Stopped,
            desired_state: EcsTaskState::Stopped,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/5529211669539429548").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-29T09:56:57.020Z").unwrap()),
            stopping_at: Some(DateTime::from_str("2025-01-29T09:57:36.993Z").unwrap()),
            stopped_at: Some(DateTime::from_str("2025-01-29T09:57:52.383Z").unwrap()),
            stopped_reason: Some("Essential container in task exited".to_string()),
            stop_code: Some("EssentialContainerExited".to_string()),
            inserted_at: Utc::now(),
            updated_at: Utc::now(),
        },
        TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 8,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/0f622103cb92450aabef1a31d4c2a7e4".to_string(),
            state: EcsTaskState::Stopped,
            desired_state: EcsTaskState::Stopped,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/5529211669539429548").unwrap(),
            started_at: Some(DateTime::from_str("2025-01-29T09:58:17.936Z").unwrap()),
            stopping_at: Some(DateTime::from_str("2025-01-29T09:59:01.312Z").unwrap()),
            stopped_at: Some(DateTime::from_str("2025-01-29T09:59:15.457Z").unwrap()),
            stopped_reason: Some("Essential container in task exited".to_string()),
            stop_code: Some("EssentialContainerExited".to_string()),
            inserted_at: Utc::now(),
            updated_at: Utc::now(),
        }],
        DeploymentState::Stopped
    )]
    // These events are copied from single-healthy-deployment, up until the task state is in
    // ACTIVATING.
    #[case::in_progress_deployment(
        "proj_01JJKZ27J8YH3RXD5Q4Y7ZMKM7",
        "ecs-svc/7687599285894846450",
        "in-progress-deployment",
        &[TaskState {
            id: TaskId::from_str("task_id").unwrap(),
            event_version: 4,
            task_arn: "arn:aws:ecs:eu-west-2:111122223333:task/staging-user-cluster-fargate-1/5df5ac62ec874202a1852ed730a59771".to_string(),
            state: EcsTaskState::Activating,
            desired_state: EcsTaskState::Running,
            ecs_deployment_id: EcsDeploymentId::from_str("ecs-svc/7687599285894846450").unwrap(),
            started_at: None,
            stopping_at: None,
            stopped_at: None,
            stopped_reason: None,
            stop_code: None,
            inserted_at: Utc::now(),
            updated_at: Utc::now(),
        }],
        DeploymentState::InProgress
    )]
    // TODO: add test for rolled back healthy deployment?
    // TODO: refactor setup code to ensure events are well ordered.
    #[tokio::test]
    async fn process_well_ordered_ecs_events(
        #[future] database: DbInstance,
        #[case] project_id: &str,
        #[case] ecs_deployment_id: &str,
        #[case] dir: &str,
        #[case] expected: &[TaskState],
        #[case] expected_depl_state: DeploymentState,
    ) {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/stubs/ecs-events/{dir}"));
        let events = read_test_events(path).unwrap();

        let db = database.await;

        db.create_project_with_id_without_domain("state-inference-project", project_id)
            .await;

        let ecs_deployment_id = EcsDeploymentId::from_str(ecs_deployment_id).unwrap();
        let ctx = (
            SqsMailerClient::new("internal-service-mailer-queue.fifo".to_owned()).await,
            Arc::new(GitHubApi::for_tests()),
        );

        for event in events {
            let ecs_event: EcsEvent = serde_json::from_value(event).unwrap();

            process_ecs_event(&db, &ecs_event, &ctx).await.unwrap();
        }

        let deployment = db
            .deployment_by_ecs_depl_id_with_optional_build(&ecs_deployment_id)
            .await
            .unwrap()
            .unwrap();

        let tasks = db.deployment_tasks(&ecs_deployment_id).await.unwrap();

        assert_eq!(tasks.len(), expected.len());
        for i in 0..tasks.len() {
            assert_eq!(tasks[i], expected[i]);
        }

        let state = deployment.state();
        assert_eq!(state, expected_depl_state);
    }
}

#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local",
))]
mod requires_localstack {
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use serde::Deserialize;
    use shuttle_control::github::GitHubApi;
    use shuttle_control::orchestrator::events::ecs::{EcsEventDetail, TaskStateChangeDetail};
    use shuttle_control::orchestrator::workers::mailer::MailerSqsEvent;
    use shuttle_control::orchestrator::{events::ecs::EcsEvent, workers::ecs::process_ecs_event};
    use shuttle_control::state::users::SqsMailerClient;
    use std::sync::Arc;

    use crate::util::{DbInstance, LocalStackProContainer};

    /// Test Fargate spot interruption events are sending a message onto
    /// the internal mailer queue
    #[rstest]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn stopped_fargate_event() -> anyhow::Result<()> {
        let events = serde_yaml::Deserializer::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests",
            "/stubs",
            "/ecs-events",
            "/stopped-fargate-fixture.yaml"
        )))
        .flat_map(EcsEvent::deserialize)
        .collect::<Vec<EcsEvent>>();

        let db = DbInstance::new().await?;

        // Ensure we don't drop the localstack container
        #[allow(unused_variables)]
        let LocalStackProContainer {
            localstack,
            aws_config,
        } = LocalStackProContainer::new().await?;

        let mut ctx = (
            SqsMailerClient::new("internal-service-mailer-queue.fifo".to_owned()).await,
            Arc::new(GitHubApi::for_tests()),
        );
        ctx.0.sqs = aws_sdk_sqs::Client::new(&aws_config);

        ctx.0
            .sqs
            .create_queue()
            .queue_name(&ctx.0.internal_service_mailer_queue_name)
            .attributes(aws_sdk_sqs::types::QueueAttributeName::FifoQueue, "true")
            .send()
            .await?;

        for event in events.into_iter() {
            match &event.detail {
                EcsEventDetail::TaskStateChange(TaskStateChangeDetail {
                    project_id,
                    stop_code,
                    ..
                }) => {
                    assert_eq!(Some("SpotInterruption"), stop_code.as_deref());

                    let project = db
                        .create_project_with_id_without_domain(
                            "stopped-fargate-test",
                            project_id.as_ref(),
                        )
                        .await;

                    let user_res = db.get_bare_user_by_id(&project.user_id).await;

                    assert!(
                        user_res.is_ok(),
                        "expected Ok(User<()>), got: {user_res:#?}"
                    );

                    let user = user_res.expect("couldn't get user");

                    let response = process_ecs_event(&db, &event, &ctx).await;

                    assert!(
                        response.is_ok(),
                        "expected Ok(Json<()>), got: {response:#?}"
                    );

                    let message_res = ctx
                        .0
                        .sqs
                        .receive_message()
                        .queue_url(&ctx.0.internal_service_mailer_queue_name)
                        .send()
                        .await;

                    assert!(
                        message_res.is_ok(),
                        "expected Ok(Json<()>), got: {message_res:#?}"
                    );

                    let message = message_res.expect("couldn't get message");
                    assert!(message.messages.is_some());
                    let messages = message.messages.expect("couldn't get messages");
                    assert_eq!(
                        1,
                        messages.len(),
                        "expected 1 message, got: {}",
                        messages.len()
                    );
                    let first_message = messages
                        .into_iter()
                        .next()
                        .expect("Couldn't get first message");

                    assert!(
                        first_message.body.is_some(),
                        "expected Some(Json<()>), got: {:#?}",
                        first_message.body
                    );
                    let json_res = serde_json::from_str(
                        &first_message.body.expect("Couldn't get body of message"),
                    );
                    assert!(
                        json_res.is_ok(),
                        "expected Ok(MailerSqsEvent<..>), got: {json_res:#?}"
                    );
                    let json: MailerSqsEvent = json_res.expect("Couldn't deserialize json");
                    let auth0_id = user.and_then(|u| u.auth0_id);
                    assert_eq!(
                        auth0_id,
                        Some(json.auth0_id),
                        "expected Some(String), got: {auth0_id:#?}"
                    );
                }
                detail => {
                    panic!("expected a `TaskStateChange` event, but got {detail:#?}");
                }
            }
        }

        Ok(())
    }
}
