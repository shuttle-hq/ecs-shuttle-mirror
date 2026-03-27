#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local",
))]
mod requires_localstack {
    use std::time::Duration;

    use aws_sdk_ssm::types::ParameterType;
    use rstest::rstest;
    use shuttle_control::{
        orchestrator::{BackgroundHandler, Orchestrator},
        state::Database,
    };

    use crate::util::{DbInstance, LocalStackProContainer, OrchestratorConfigLocalStackBuilder};

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn ssm_orchestrator_initialization_test() -> anyhow::Result<()> {
        let db = DbInstance::new().await?;

        #[allow(unused_variables)]
        let LocalStackProContainer {
            localstack,
            aws_config,
        } = LocalStackProContainer::new().await?;
        let ssm_client = aws_sdk_ssm::Client::new(&aws_config);

        ssm_client
            .put_parameter()
            .name("testing/AUTH_SIDECAR_IMAGE")
            .set_type(Some(ParameterType::String))
            .value("ubuntu")
            .send()
            .await?;

        ssm_client
            .put_parameter()
            .name("testing/OTEL_COLLECTOR_SIDECAR_IMAGE")
            .set_type(Some(ParameterType::String))
            .value("alpine")
            .send()
            .await?;

        let orchestrator_config = OrchestratorConfigLocalStackBuilder::default().build();

        let orchestrator = Orchestrator::new(
            orchestrator_config,
            Database::clone(&db.db),
            BackgroundHandler::new(),
            Some(&aws_config),
        )
        .await?;

        let orchestrator_config = orchestrator.get_orchestrator_config();

        assert_eq!(
            Some("hello-world:linux"),
            orchestrator_config.otel_collector_sidecar_image.as_deref()
        );
        assert_eq!(
            Some("hello-world:linux"),
            orchestrator_config.auth_sidecar_image.as_deref()
        );

        Ok(())
    }
}
