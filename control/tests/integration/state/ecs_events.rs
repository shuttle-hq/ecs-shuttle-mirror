#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use std::{path::PathBuf, str::FromStr};

    use chrono::{DateTime, Utc};
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};

    use shuttle_common::models::user::AccountTier;
    use shuttle_control::{
        orchestrator::events::ecs::{EcsEvent, EcsTaskState},
        state::{
            models::TaskState,
            types::{EcsDeploymentId, TaskId},
            OutOfOrder,
        },
    };

    use crate::util::DbInstance;

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .user_name("test-admin")
            .user_tier(AccountTier::Admin)
            .build()
            .await
            .unwrap()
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
        ]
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
        }]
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
        }]
    )]
    #[tokio::test]
    async fn upsert_task_state(
        #[future] database: DbInstance,
        #[case] project_id: &str,
        #[case] ecs_deployment_id: &str,
        #[case] dir: &str,
        #[case] expected: &[TaskState],
    ) {
        use shuttle_control::orchestrator::events::ecs::EcsEventDetail;

        use crate::util::read_test_events;

        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/stubs/ecs-events/{dir}"));
        let events = read_test_events(path).unwrap();

        let db = database.await;

        let proj = db
            .create_project_with_id_without_domain("state-inference-project", project_id)
            .await;

        let depl = db
            .create_deployment_with_image(
                &proj.id,
                proj.config.cluster_arn(),
                Some("image-tag".to_string()),
                None,
            )
            .await
            .unwrap();

        let ecs_deployment_id = EcsDeploymentId::from_str(ecs_deployment_id).unwrap();
        db.set_ecs_deployment_id(&depl.id, &ecs_deployment_id)
            .await
            .unwrap();

        for event in events {
            let event = serde_json::from_value::<EcsEvent>(event).unwrap();

            let EcsEvent {
                detail: EcsEventDetail::TaskStateChange(detail),
                ..
            } = event
            else {
                continue;
            };

            db.upsert_task_state_and_update_deployment_state(&detail)
                .await
                .unwrap();
        }

        let tasks = db.deployment_tasks(&ecs_deployment_id).await.unwrap();

        assert_eq!(tasks.len(), expected.len());
        for i in 0..tasks.len() {
            assert_eq!(tasks[i], expected[i]);
        }
    }

    #[rstest]
    #[case::single_healthy_completed_deployment_out_of_order(
        "proj_01JJKZ27J8YH3RXD5Q4Y7ZMKM7",
        "ecs-svc/7687599285894846450",
        "single-healthy-completed-deployment"
    )]
    #[tokio::test]
    async fn fail_on_out_of_order_events(
        #[future] database: DbInstance,
        #[case] project_id: &str,
        #[case] ecs_deployment_id: &str,
        #[case] dir: &str,
    ) {
        use shuttle_control::orchestrator::events::ecs::EcsEventDetail;

        use crate::util::read_test_events;

        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/stubs/ecs-events/{dir}"));
        let events = read_test_events(path).unwrap();

        let db = database.await;

        let proj = db
            .create_project_with_id_without_domain("err-on-out-of-order", project_id)
            .await;

        let depl = db
            .create_deployment_with_image(
                &proj.id,
                proj.config.cluster_arn(),
                Some("image-tag".to_string()),
                None,
            )
            .await
            .unwrap();

        let ecs_deployment_id = EcsDeploymentId::from_str(ecs_deployment_id).unwrap();
        db.set_ecs_deployment_id(&depl.id, &ecs_deployment_id)
            .await
            .unwrap();

        // Insert the second task state change event first.
        let event = serde_json::from_value::<EcsEvent>(events[3].clone()).unwrap();

        let EcsEvent {
            detail: EcsEventDetail::TaskStateChange(detail),
            ..
        } = event
        else {
            panic!("expected task state change event");
        };

        db.upsert_task_state_and_update_deployment_state(&detail)
            .await
            .unwrap();

        // Insert the first task state change event, which would make it out of order.
        let event = serde_json::from_value::<EcsEvent>(events[2].clone()).unwrap();

        let EcsEvent {
            detail: EcsEventDetail::TaskStateChange(detail),
            ..
        } = event
        else {
            panic!("expected task state change event");
        };

        let Ok((Some(OutOfOrder), _)) = db
            .upsert_task_state_and_update_deployment_state(&detail)
            .await
        else {
            panic!("expected out of order")
        };
    }
}
