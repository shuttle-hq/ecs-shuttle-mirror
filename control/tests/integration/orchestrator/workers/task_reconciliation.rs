#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local"
))]
mod requires_localstack {
    use std::time::Duration;

    use aws_sdk_ecs::types::Tag;
    use rstest::{fixture, rstest};
    use shuttle_common::models::user::AccountTier;
    use shuttle_control::{
        orchestrator::{BackgroundHandler, Orchestrator},
        state::{models::BuildArchitecture, Database},
    };
    use testcontainers::{localstack::LocalStackPro, testcontainers::ContainerAsync};

    use crate::util::{DbInstance, LocalStackProContainer, OrchestratorConfigLocalStackBuilder};

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .user_name("test-admin")
            .user_tier(AccountTier::Admin)
            .build()
            .await
            .unwrap()
    }

    async fn bootstrap_orchestrator(
        db: &DbInstance,
        cluster_name: &str,
    ) -> anyhow::Result<(ContainerAsync<LocalStackPro>, Orchestrator)> {
        // Instantiate a LocalstackPro container, and return an SdkConfig instance
        // that is configured to work with Localstack
        let LocalStackProContainer {
            localstack,
            aws_config,
        } = LocalStackProContainer::new().await?;
        let ecs_client = aws_sdk_ecs::Client::new(&aws_config);

        // Create an ECS cluster to create ECS tasks - in docker-compose this is
        // created by a terraform HCL job.
        ecs_client
            .create_cluster()
            .cluster_name(cluster_name)
            .tags(Tag::builder().key("Env").value("Local").build())
            .tags(
                Tag::builder()
                    .key("UserSharedResource")
                    .value("True")
                    .build(),
            )
            .send()
            .await?;

        // Create an orchestrator, using defaults provided in the docker-compose file
        let orchestrator_config = OrchestratorConfigLocalStackBuilder::default()
            .with_cluster_name(cluster_name)
            .build();

        let orchestrator = Orchestrator::new(
            orchestrator_config,
            Database::clone(&db.db),
            BackgroundHandler::new(),
            Some(&aws_config),
        )
        .await?;

        Ok((localstack, orchestrator))
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn describe_services_test() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let cluster_name = "local-user-cluster-fargate-1";

        let project_name = "describe_services_test";

        let mut project = app.create_project(project_name).await;
        match &mut project.config {
            shuttle_control::state::models::ProjectConfig::ALB { cluster_arn, .. } => {
                *cluster_arn = format!("arn:aws:ecs:eu-west-2:000000000000:cluster/{cluster_name}")
            }
            shuttle_control::state::models::ProjectConfig::Pingora { cluster_arn, .. } => {
                *cluster_arn = format!("arn:aws:ecs:eu-west-2:000000000000:cluster/{cluster_name}")
            }
        }

        let (_localstack, orchestrator) = bootstrap_orchestrator(&app, cluster_name).await?;

        let service = orchestrator
            .start_or_update_service(
                &project,
                &app.user,
                "alpine",
                "secret",
                "deployment_id",
                BuildArchitecture::host_arch(),
            )
            .await?;

        assert!(service.is_some());
        assert_eq!(
            Some(project.id.as_ref()),
            service.unwrap().service_name.as_deref()
        );

        let services = orchestrator
            .describe_services(&[&project.id], project.config.cluster_arn())
            .await?;

        assert_eq!(1, services.len());

        let service_name = services
            .into_iter()
            .next()
            .unwrap()
            .service_name
            .unwrap_or_default();

        assert_eq!(project.id.as_ref(), service_name);

        Ok(())
    }
}
