use rstest::rstest;
use shuttle_control::config::{AppConfigOptions, ServiceConfig, ShuttleEnv};
use std::time::Duration;

use crate::util::LocalStackProContainer;

#[rstest]
#[timeout(Duration::from_secs(180))]
#[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
#[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
async fn service_config_initialization_test() -> anyhow::Result<()> {
    #[allow(unused_variables)]
    let LocalStackProContainer {
        localstack,
        aws_config,
    } = LocalStackProContainer::new().await?;

    let appconfig_client = aws_sdk_appconfig::Client::new(&aws_config);
    let appconfigdata_client = aws_sdk_appconfigdata::Client::new(&aws_config);

    let application = appconfig_client
        .create_application()
        .name("control")
        .description("Control Shuttle Internal Configuration")
        .send()
        .await?;

    let application_id = application.id.unwrap_or_default();

    // hosted config
    // --

    let configuration_profile = appconfig_client
        .create_configuration_profile()
        .application_id(&application_id)
        .name("control-config-profile")
        .description("Control Configuration Profile")
        .location_uri("hosted")
        .send()
        .await?;

    let config_configuration_profile_id = configuration_profile.id.unwrap_or_default();

    let environment = appconfig_client
        .create_environment()
        .application_id(&application_id)
        .name("control")
        .description("Control Local Environment")
        .send()
        .await?;

    let environment_id = environment.id.unwrap_or_default();

    let hosted_config_raw = r#"{
    "OTLP_ADDRESS": "http://otel-tui:4318",
    "SHUTTLE_ENV": "testing",
    "RUST_LOG": "info,tower_http=debug,axum::rejection=trace,shuttle=trace,auth0=trace",
    "AWS_REGION": "eu-west-2",
    "ECS_CONTAINER_METRICS_BUCKET": "otel-data",
    "VPC_ID": "idk_just_putting_something_here",
    "NO_COLOR": "true",
    "RUST_BACKTRACE": "1",
    "USER_PROJECTS_PUBLIC_FQDN": "local.shuttle.app",
    "BUILDER_ARCHIVES_BUCKET": "local-builder-archives",
    "BUILDER_CODEBUILD_PROJECT_NAME": "user-codebuild-instance-x86",
    "BUILDER_BUILDKIT_IMAGE": "docker.io/moby/buildkit:buildx-stable-1",
    "USER_PROJECTS_TASK_ROLE_ARN": "arn:aws:iam::000000000000:role/user-app-task-role",
    "POSTGRES_HOST": "localhost.localstack.cloud",
    "POSTGRES_PORT": 4515,
    "POSTGRES_DB": "shuttle",
    "BUILDER_CARGO_CHEF_IMAGE": "docker.io/lukemathwalker/cargo-chef:latest-rust-alpine",
    "BUILDER_RUNTIME_BASE_IMAGE": "docker.io/library/alpine:latest",
    "USER_PROJECTS_CLUSTER_ARN": "arn:aws:ecs:eu-west-2:000000000000:cluster/local-user-cluster-fargate-1",
    "USER_PROJECTS_TASK_EXEC_ROLE_ARN": "arn:aws:iam::000000000000:role/user-app-task-exec-role",
    "USER_PROJECTS_SUBNETS": "",
    "USER_PROJECTS_SECURITY_GROUPS": "",
    "USER_PROJECTS_NAMESPACE_IDS": "",
    "CLOUDMAP_INSTANCES_PER_NAMESPACE": 200,
    "OTEL_COLLECTOR_SIDECAR_IMAGE": "000000000000.dkr.ecr.eu-west-2.localhost.localstack.cloud:4566/otel-collector-sidecar:local",
    "USER_PROJECTS_RUST_LOG": "info",
    "SHUTTLINGS_CONCURRENT_DEPLOYMENT_LIMIT": 200,
    "CONTROL_URI": "http://api.local.shuttle.dev",
    "SHARED_PG_HOST": "sharedpg-rds.local.shuttle.dev",
    "SHARED_PG_PORT": 4516,
    "SHARED_PG_DB": "sharedpg",
    "CORS_SUFFIX": "",
    "USER_RDS_SUBNET_GROUP": "user-rds-subnet-group",
    "USER_RDS_SECURITY_GROUP": "sg-00000000000000000",
    "ACME_HTTP_PORT": 80,
    "INTERNAL_SERVICE_MAILER_QUEUE_NAME": "http://sqs.eu-west-2.localhost.localstack.cloud:4566/000000000000/mail-events",
    "AUTH0_DOMAIN": "",
    "AUTH0_AUDIENCE": ""
}"#;

    let hosted_configuration_version = appconfig_client
        .create_hosted_configuration_version()
        .application_id(&application_id)
        .configuration_profile_id(&config_configuration_profile_id)
        .content_type("application/json")
        .content(hosted_config_raw.as_bytes().into())
        .send()
        .await?;

    let configuration_version = hosted_configuration_version.version_number;

    let deployment_strategy = appconfig_client
        .create_deployment_strategy()
        .name("immediate")
        .description("Immediate rollout with zero bake time")
        .deployment_duration_in_minutes(0)
        .growth_factor(100f32)
        .growth_type("LINEAR".into())
        .replicate_to("NONE".into())
        .final_bake_time_in_minutes(0)
        .send()
        .await?;

    let deployment_strategy_id = deployment_strategy.id.unwrap_or_default();

    appconfig_client
        .start_deployment()
        .application_id(&application_id)
        .environment_id(&environment_id)
        .deployment_strategy_id(&deployment_strategy_id)
        .configuration_profile_id(&config_configuration_profile_id)
        .configuration_version(configuration_version.to_string())
        .send()
        .await?;

    // secret config
    // --

    let secret_config_raw = r#"{
    "STRIPE_SECRET_KEY": "",
    "PROXY_ACME_JSON": {
      "directory": "",
      "id": "",
      "key_pkcs8": ""
    },
    "POSTHOG_API_KEY": {
      "api_key": ""
    },
    "AUTH0_CONTROL_CREDS": {
      "id": "",
      "secret": ""
    },
    "SENDGRID_API_TOKEN": ""
}"#;

    let configuration_profile = appconfig_client
        .create_configuration_profile()
        .application_id(&application_id)
        .name("control-secret-profile")
        .description("Control Secret Profile")
        .location_uri("hosted")
        .send()
        .await?;

    let secret_configuration_profile_id = configuration_profile.id.unwrap_or_default();

    let hosted_configuration_version = appconfig_client
        .create_hosted_configuration_version()
        .application_id(&application_id)
        .configuration_profile_id(&secret_configuration_profile_id)
        .content_type("application/json")
        .content(secret_config_raw.as_bytes().into())
        .send()
        .await?;

    let configuration_version = hosted_configuration_version.version_number;

    appconfig_client
        .start_deployment()
        .application_id(&application_id)
        .environment_id(&environment_id)
        .deployment_strategy_id(&deployment_strategy_id)
        .configuration_profile_id(&secret_configuration_profile_id)
        .configuration_version(configuration_version.to_string())
        .send()
        .await?;

    // Shared PG Secret
    // --

    let configuration_profile = appconfig_client
        .create_configuration_profile()
        .application_id(&application_id)
        .name("control-shared-pg-secret-profile")
        .description("Control Shared PG Secret Profile")
        .location_uri("hosted")
        .send()
        .await?;

    let shared_pg_secret_configuration_profile_id = configuration_profile.id.unwrap_or_default();

    let hosted_configuration_version = appconfig_client
        .create_hosted_configuration_version()
        .application_id(&application_id)
        .configuration_profile_id(&shared_pg_secret_configuration_profile_id)
        .content_type("application/json")
        .content(r#"{"username":"shuttle","password":"shuttle"}"#.as_bytes().into())
        .send()
        .await?;

    let configuration_version = hosted_configuration_version.version_number;

    appconfig_client
        .start_deployment()
        .application_id(&application_id)
        .environment_id(&environment_id)
        .deployment_strategy_id(&deployment_strategy_id)
        .configuration_profile_id(&shared_pg_secret_configuration_profile_id)
        .configuration_version(configuration_version.to_string())
        .send()
        .await?;

    // RDS secret
    // --

    let configuration_profile = appconfig_client
        .create_configuration_profile()
        .application_id(&application_id)
        .name("control-rds-secret-profile")
        .description("Control RDS Secret Profile")
        .location_uri("hosted")
        .send()
        .await?;

    let rds_secret_configuration_profile_id = configuration_profile.id.unwrap_or_default();

    let hosted_configuration_version = appconfig_client
        .create_hosted_configuration_version()
        .application_id(&application_id)
        .configuration_profile_id(&rds_secret_configuration_profile_id)
        .content_type("application/json")
        .content(r#"{"username":"shuttle","password":"shuttle"}"#.as_bytes().into())
        .send()
        .await?;

    let configuration_version = hosted_configuration_version.version_number;

    appconfig_client
        .start_deployment()
        .application_id(&application_id)
        .environment_id(&environment_id)
        .deployment_strategy_id(&deployment_strategy_id)
        .configuration_profile_id(&rds_secret_configuration_profile_id)
        .configuration_version(configuration_version.to_string())
        .send()
        .await?;

    let service_config = ServiceConfig::from_appconfig(
        &appconfigdata_client,
        &AppConfigOptions {
            appconfig_application_id: application_id,
            appconfig_environment_id: environment_id,
            appconfig_config_configuration_profile_id: config_configuration_profile_id,
            appconfig_secret_configuration_profile_id: secret_configuration_profile_id,
            appconfig_shared_pg_secret_configuration_profile_id:
                shared_pg_secret_configuration_profile_id,
            appconfig_rds_secret_configuration_profile_id: rds_secret_configuration_profile_id,
        },
    )
    .await?;

    assert_eq!(service_config.orchestrator.shuttle_env, ShuttleEnv::Testing);

    Ok(())
}
