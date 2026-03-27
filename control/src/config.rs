use std::{ffi::OsString, str::FromStr};

pub use aws_config::{BehaviorVersion, SdkConfig as AwsConfig};
use clap::{builder::PossibleValue, Parser};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use thiserror::Error;
use url::Url;

/// SDK config used for all AWS SDK clients
pub async fn aws_config_defaults() -> AwsConfig {
    aws_config::defaults(BehaviorVersion::v2025_08_07())
        .load()
        .await
}

#[cfg_attr(
    any(test, feature = "local", feature = "integration-tests"),
    derive(Default)
)]
#[derive(Eq, Copy, Clone, Debug, PartialEq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum ShuttleEnv {
    #[cfg(feature = "local")]
    #[cfg_attr(
        all(feature = "local", not(any(test, feature = "integration-tests"))),
        default
    )]
    Local,
    #[cfg(any(test, feature = "integration-tests"))]
    #[cfg_attr(any(test, feature = "integration-tests"), default)]
    #[strum(serialize = "ci", serialize = "test", serialize = "testing")]
    Testing,
    #[strum(serialize = "prod", serialize = "production")]
    Production,
    #[strum(serialize = "dev", serialize = "development")]
    Development,
}

impl ShuttleEnv {
    pub fn to_terraform_str(&self) -> &str {
        match self {
            Self::Production => "production",
            Self::Development => "dev",
            #[cfg(any(test, feature = "integration-tests"))]
            Self::Testing => "testing",
            #[cfg(feature = "local")]
            Self::Local => "local",
        }
    }
    pub fn to_email_sender(&self) -> (String, String) {
        match self {
            Self::Production => ("Shuttle".to_owned(), "no-reply@shuttle.dev".to_owned()),
            _ => (
                format!("Shuttle ({})", self.to_terraform_str()),
                format!("no-reply+{}@shuttle.dev", self.to_terraform_str()),
            ),
        }
    }
    pub fn console_base_url(&self) -> &str {
        match self {
            Self::Production => "https://console.shuttle.dev",
            Self::Development => "https://console.dev.shuttle.dev",
            #[cfg(any(test, feature = "integration-tests"))]
            Self::Testing => "http://localhost:3001",
            #[cfg(feature = "local")]
            Self::Local => "http://localhost:3001",
        }
    }
}

impl clap::ValueEnum for ShuttleEnv {
    fn value_variants<'a>() -> &'a [Self] {
        &[
            #[cfg(feature = "local")]
            Self::Local,
            #[cfg(any(test, feature = "integration-tests"))]
            Self::Testing,
            Self::Production,
            Self::Development,
        ]
    }

    fn from_str(input: &str, _: bool) -> Result<Self, String> {
        <Self as FromStr>::from_str(input).map_err(|error| error.to_string())
    }

    fn to_possible_value(&self) -> Option<PossibleValue> {
        match self {
            #[cfg(feature = "local")]
            Self::Local => Some(PossibleValue::new("local")),
            Self::Production => Some(PossibleValue::new("production").aliases(["prod"])),
            Self::Development => Some(PossibleValue::new("development").aliases(["dev"])),
            #[cfg(any(test, feature = "integration-tests"))]
            Self::Testing => Some(PossibleValue::new("testing").aliases(["ci", "test", "testing"])),
        }
    }
}

#[derive(Error, Debug)]
pub enum AppConfigBootstrapError {
    #[error(transparent)]
    AppConfig(#[from] aws_sdk_appconfigdata::Error),

    #[error(transparent)]
    AppConfigSerde(#[from] serde_json::Error),

    #[error(transparent)]
    AppConfigUrlParse(#[from] url::ParseError),

    #[error(transparent)]
    AppConfigStrumParse(#[from] strum::ParseError),

    #[error(transparent)]
    AppConfigClap(#[from] clap::error::Error),

    #[error("Received appconfig token {0}, but failed to retrieve configuration")]
    AppConfigMissingConfiguration(String),

    #[error("Could not receive appconfig token for application {application_id}, environment {environment_id} and configuration_profile {configuration_profile_id}")]
    AppConfigMissingToken {
        application_id: String,
        environment_id: String,
        configuration_profile_id: String,
    },
}

impl AppConfigBootstrapError {
    pub fn from_appconfigdata(err: impl Into<aws_sdk_appconfigdata::Error>) -> Self {
        Self::AppConfig(err.into())
    }
}

#[derive(Parser, Clone, Debug)]
pub struct OrchestratorConfig {
    /// The cluster where the Shuttle projects will be started in.
    pub user_projects_cluster_arn: String,

    /// An ECS task exec role used for various permissions required to start a Shuttle
    /// project's tasks.
    pub user_projects_task_exec_role_arn: String,

    /// A role used for running the user ECS task
    pub user_projects_task_role_arn: String,

    /// Domain name which user apps are assigned a subdomain under
    pub user_projects_public_fqdn: String,

    /// Where this control API is served. Passed to the runtime sidecars.
    pub control_uri: url::Url,

    /// ID of the VPC the service is running in
    pub vpc_id: String,

    /// The region this service is running in
    pub aws_region: String,

    /// The OTEL sidecar container metrics bucket
    pub ecs_container_metrics_bucket: String,

    /// The environment "level" the service is running in
    pub shuttle_env: ShuttleEnv,

    /// Comma-separated list of the Shuttle projects tasks security groups.
    pub user_projects_security_groups: StringValues,

    /// Comma-separated list of the Shuttle projects exposed networks.
    pub user_projects_subnets: StringValues,

    /// Comma-separated list of CloudMap namespaces that can be used to register CloudMap services for projects.
    pub user_projects_namespace_ids: StringValues,

    /// S3 bucket to fetch materialized analytics
    pub s3_materialized_analytics: String,

    /// AWS account limit for CloudMap service instances per namespace.
    pub cloudmap_instances_per_namespace: i32,

    /// The sidecar image that's used for both user-based metrics in the M&O project and
    /// internal Shuttle metrics in the ECS container insights replication project
    pub otel_collector_sidecar_image: Option<String>,

    /// The sidecar image that's used for authenticating and proxying API requests that
    /// stem from the user's application
    pub auth_sidecar_image: Option<String>,

    /// The logging configuration to be passed to user project runtimes
    pub user_projects_rust_log: String,

    /// The port Sidecar proxy exposes to the runtime to proxy requests
    pub proxy_port: u16,

    /// The port runtimes can reach the Sidecar control plane proxy on (same as [`Self::proxy_port`])
    pub control_api_port: u16,

    /// The port Sidecar should check is open on health checks (same as [`Self::control_api_port`])
    pub sidecar_health_port: u16,

    /// The name (or url) of the SQS queue the orchestrator
    /// should listen to and process ECS events from
    pub ecs_events_queue: String,

    /// The name (or url) of the SQS queue the orchestrator
    /// should listen to and process CodeBuild events from
    pub build_events_queue: String,

    /// Number of running shuttlings (CCH) deployments allowed before additional ones are denied
    pub shuttlings_concurrent_deployments_limit: u32,

    /// Account for the SSM parameter store
    pub shared_services_account: String,
}

impl OrchestratorConfig {
    #[cfg(feature = "local")]
    pub fn shuttle_api(&self) -> String {
        let api_url = {
            let mut control_uri = self.control_uri.clone();

            control_uri
                .set_port(Some(self.control_api_port))
                .inspect_err(|_| {
                    tracing::error!(
                        port = %self.control_api_port,
                        "failed to set port for shuttle api url",
                    )
                })
                .ok();

            control_uri.to_string()
        };

        api_url
            .strip_suffix("/")
            .map(str::to_string)
            .unwrap_or(api_url)
    }

    pub fn otel_config_url_arg_for(
        &self,
        project_id: &crate::state::types::ProjectId,
        project_secret: &str,
    ) -> Option<Vec<String>> {
        let mut config_url = self.control_uri.clone();

        #[cfg(feature = "local")]
        if config_url.set_port(Some(self.control_api_port)).is_err() {
            tracing::error!(
                %project_id,
                port = %self.control_api_port,
                "failed to set port while assembling otel config url for project",
            );
            return None;
        };

        if config_url.set_password(Some(project_secret)).is_err() {
            tracing::error!(
                %project_id,
                "failed to set project secret while assembling otel config url for project",
            );
            return None;
        };

        config_url.set_path(&format!("projects/{project_id}/config/otel-collector"));

        Some(vec![format!("--config={config_url}")])
    }
}

#[derive(Clone, Debug, Default)]
pub struct StringValues(Vec<String>);

impl std::ops::Deref for StringValues {
    type Target = Vec<String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for StringValues {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(any(test, feature = "integration-tests"))]
impl<Value, Values> From<Values> for StringValues
where
    Value: Into<String>,
    Values: IntoIterator<Item = Value>,
{
    fn from(values: Values) -> Self {
        Self(values.into_iter().map(Into::into).collect())
    }
}

impl FromStr for StringValues {
    type Err = clap::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(Self(
            value
                .split(" ")
                .flat_map(|section| section.split(","))
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect(),
        ))
    }
}

#[derive(Parser, Clone, Debug)]
pub struct BuilderConfig {
    /// The S3 bucket to put project source archives in, which codebuild reads from
    pub builder_archives_bucket: String,
    /// Image URI for the custom cargo-chef image
    pub builder_cargo_chef_image: String,
    /// Image URI for the configured base runtime image
    pub builder_runtime_base_image: String,
    /// Static user Codebuild project name
    pub builder_codebuild_project_name: String,
    /// Image URI for the configured buildkit image
    pub builder_buildkit_image: String,
}

#[derive(Parser, Clone, Debug)]
pub struct ApiConfig {
    /// Optional override for CORS host suffix.
    /// If omitted or set to an empty string, it will fall back to a hardcoded
    /// list of known console hostnames (defined in the router's cors layer).
    pub cors_suffix_override: Option<String>,

    /// The port the service should listen on
    pub port: u16,

    /// The port the service should listen on
    pub metrics_port: u16,
}

#[derive(Parser, Clone, Debug)]
pub struct EmailConfig {
    /// URL for the SQS mailer queue, used by the control layer
    pub internal_service_mailer_queue_name: String,
}

#[derive(Parser, Clone)]
pub struct GithubConfig {
    pub github_app_id: u64,
    /// The URL version of the app name that is part of the installation link
    pub github_app_url_name: String,
    /// for creating JWTs to authenticate github client
    pub github_app_private_key: String,
    pub github_app_webhook_secret: String,
    pub github_deployer_project_id: String,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for GithubConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GithubConfig [REDACTED]")
    }
}

#[derive(Parser, Clone)]
pub struct SecretArgs {
    /// Auth0 Client credentials ID, used to interact with User details stored in Auth0
    pub auth0_creds_id: String,

    /// Auth0 Client credentials secret, used to interact with User details stored in Auth0
    pub auth0_creds_secret: String,

    /// Auth0 Client domain, used to interact with User details stored in Auth0, must contain a
    /// trailing slash
    pub auth0_domain: String,

    /// Auth0 Client audience, used to interact with User details stored in Auth0, must contain a
    /// trailing slash
    pub auth0_audience: String,

    /// SendGrid API token, used to send emails on the mailer SQS queue
    pub sendgrid_api_token: String,

    pub stripe_secret_key: String,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for SecretArgs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretArgs [REDACTED]")
    }
}

#[derive(Parser, Clone)]
pub struct DbConfig {
    /// Control database host
    pub host: String,

    /// Control database connection port
    pub port: u16,

    /// Control database username
    pub user: String,

    /// Control database password
    pub password: String,

    /// Control database name
    pub name: String,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for DbConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DbConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"[REDACTED]")
            .field("name", &self.name)
            .finish()
    }
}

/// The configuration required to connect to the shared Postgres RDS instance.
#[derive(Parser, Clone)]
pub struct SharedPgConfig {
    /// Shared postgres host, the DNS address of the RDS instance.
    pub host: String,

    /// Shared postgres connection port
    pub port: u16,

    /// Shared postgres username
    pub user: String,

    /// Shared postgres password
    pub password: String,

    /// Shared postgres name
    pub name: String,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for SharedPgConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedPgConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"[REDACTED]")
            .field("name", &self.name)
            .finish()
    }
}

/// The configuration required to provision AWS RDS instances for users who request it.
#[derive(Parser, Clone, Debug)]
pub struct RdsResourceConfig {
    /// The security group we will assign to the RDS instances we provision for users.
    pub rds_security_group: String,
    /// The subnet group we will provision user's RDS instances in.
    pub rds_subnet_group: String,
}

#[derive(Parser, Clone)]
pub struct AcmeConfig {
    /// Port on which to answer ACME challenge.
    pub http_port: u16,

    /// Serialized value for the acme_json file content.
    /// Required in production. Locally, new ones will be generated if not otherwise provided.
    pub creds_json: Option<String>,

    /// The URL to the local ACME server
    #[cfg(feature = "local")]
    pub directory_api_url: url::Url,
}

#[derive(Parser, Clone, Debug)]
pub struct PosthogConfig {
    /// Public api key for posthog events. Setting it enables posthog metrics.
    pub posthog_api_key: Option<String>,
    pub posthog_api_url: String,
    pub posthog_api_timeout_ms: u64,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for AcmeConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut formatter = formatter.debug_struct("AcmeConfig");

        let repr = formatter.field("acme_http_port", &self.http_port);

        #[cfg(feature = "local")]
        let repr = repr.field("directory_api_url", &self.directory_api_url);

        repr.field("creds_json", &"[REDACTED]").finish()
    }
}

#[derive(Parser, Clone, Debug)]
pub struct AppConfigOptions {
    /// AppConfig Application ID of the control service
    #[arg(env)]
    pub appconfig_application_id: String,

    /// AppConfig Environment ID for the appconfig application
    #[arg(env)]
    pub appconfig_environment_id: String,

    /// AppConfig configuration profile ID for the hosted appconfig
    /// application configuration layer
    #[arg(env)]
    pub appconfig_config_configuration_profile_id: String,

    /// AppConfig configuration profile ID for the main secretsmanager
    /// configuration layer
    #[arg(env)]
    pub appconfig_secret_configuration_profile_id: String,

    /// AppConfig configuration profile ID for the shared postgres
    /// secretsmanager configuration layer
    #[arg(env)]
    pub appconfig_shared_pg_secret_configuration_profile_id: String,

    /// AppConfig configuration profile ID for the main RDS postgres
    /// secretsmanager configuration layer
    #[arg(env)]
    pub appconfig_rds_secret_configuration_profile_id: String,
}

#[derive(Clone, Debug)]
pub struct ServiceConfig {
    pub orchestrator: OrchestratorConfig,
    pub builder: BuilderConfig,
    pub api: ApiConfig,
    pub database: DbConfig,
    pub secrets: SecretArgs,
    pub shared_pg: SharedPgConfig,
    pub aws_rds: RdsResourceConfig,
    pub acme: AcmeConfig,
    pub posthog: PosthogConfig,
    pub email: EmailConfig,
    pub github: GithubConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub struct ConfigAppConfig {
    pub shuttle_env: String,
    pub aws_region: String,
    pub ecs_container_metrics_bucket: String,
    pub vpc_id: String,
    pub user_projects_public_fqdn: String,
    pub builder_archives_bucket: String,
    pub builder_codebuild_project_name: String,
    pub builder_buildkit_image: String,
    pub user_projects_task_role_arn: String,
    pub postgres_host: String,
    pub postgres_port: u16,
    pub postgres_db: String,
    pub builder_cargo_chef_image: String,
    pub builder_runtime_base_image: String,
    pub user_projects_cluster_arn: String,
    pub user_projects_task_exec_role_arn: String,
    pub user_projects_subnets: String,
    pub user_projects_security_groups: String,
    pub user_projects_namespace_ids: String,
    pub cloudmap_instances_per_namespace: i32,
    pub otel_collector_sidecar_image: String,
    pub user_projects_rust_log: String,
    pub control_api_port: u16,
    pub control_metrics_port: u16,
    pub sidecar_health_port: u16,
    pub ecs_events_queue: String,
    pub build_events_queue: String,
    pub shuttlings_concurrent_deployment_limit: u32,
    pub shared_services_account: String,
    pub control_uri: String,
    pub shared_pg_host: String,
    pub shared_pg_port: u16,
    pub shared_pg_db: String,
    pub cors_suffix: String,
    pub user_rds_subnet_group: String,
    pub user_rds_security_group: String,
    pub acme_http_port: u16,
    pub internal_service_mailer_queue_name: String,
    pub auth0_domain: String,
    pub auth0_audience: String,
    pub posthog_api_url: String,
    pub posthog_api_timeout_ms: u64,
    pub s3_materialized_analytics: String,
    pub github_app_id: u64,
    pub github_app_url_name: String,
    pub github_deployer_project_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub struct SecretAppConfig {
    stripe_secret_key: String,
    proxy_acme_json: AcmeJsonAppConfig,
    posthog_api_key: PostHogKeyAppConfig,
    auth0_control_creds: Auth0CredsAppConfig,
    sendgrid_api_token: String,
    github_app_private_key: String,
    github_app_webhook_secret: String,
}

// Manually implement debug to prevent logging sensitive values
impl std::fmt::Debug for SecretAppConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretAppConfig [REDACTED]")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcmeJsonAppConfig {
    directory: String,
    id: String,
    key_pkcs8: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PostHogKeyAppConfig {
    api_key: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Auth0CredsAppConfig {
    id: String,
    secret: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PostgresAppConfig {
    username: String,
    password: String,
}

impl ServiceConfig {
    async fn get_appconfig_for_profile<T: DeserializeOwned>(
        client: &aws_sdk_appconfigdata::Client,
        application_id: &str,
        environment_id: &str,
        configuration_profile_id: &str,
    ) -> Result<T, AppConfigBootstrapError> {
        tracing::debug!("Fetching appconfigdata start-configuration-session for application-id '{application_id}', environment-id '{environment_id}' and configuration-profile-id '{configuration_profile_id}'");
        let session = client
            .start_configuration_session()
            .application_identifier(application_id)
            .environment_identifier(environment_id)
            .configuration_profile_identifier(configuration_profile_id)
            .send()
            .await
            .map_err(AppConfigBootstrapError::from_appconfigdata)?;

        if let Some(token) = session.initial_configuration_token() {
            let get_conf = client
                .get_latest_configuration()
                .configuration_token(token)
                .send()
                .await
                .map_err(AppConfigBootstrapError::from_appconfigdata)?;

            if let Some(bytes) = get_conf.configuration() {
                Ok(serde_json::from_slice(bytes.as_ref())?)
            } else {
                Err(AppConfigBootstrapError::AppConfigMissingConfiguration(
                    String::from(token),
                ))
            }
        } else {
            Err(AppConfigBootstrapError::AppConfigMissingToken {
                application_id: String::from(application_id),
                environment_id: String::from(environment_id),
                configuration_profile_id: String::from(configuration_profile_id),
            })
        }
    }

    pub async fn from_appconfig(
        client: &aws_sdk_appconfigdata::Client,
        appconfig_bootstrap: &AppConfigOptions,
    ) -> Result<Self, AppConfigBootstrapError> {
        let res = tokio::try_join!(
            Self::get_appconfig_for_profile::<ConfigAppConfig>(
                client,
                &appconfig_bootstrap.appconfig_application_id,
                &appconfig_bootstrap.appconfig_environment_id,
                &appconfig_bootstrap.appconfig_config_configuration_profile_id,
            ),
            Self::get_appconfig_for_profile::<SecretAppConfig>(
                client,
                &appconfig_bootstrap.appconfig_application_id,
                &appconfig_bootstrap.appconfig_environment_id,
                &appconfig_bootstrap.appconfig_secret_configuration_profile_id,
            ),
            Self::get_appconfig_for_profile::<PostgresAppConfig>(
                client,
                &appconfig_bootstrap.appconfig_application_id,
                &appconfig_bootstrap.appconfig_environment_id,
                &appconfig_bootstrap.appconfig_shared_pg_secret_configuration_profile_id,
            ),
            Self::get_appconfig_for_profile::<PostgresAppConfig>(
                client,
                &appconfig_bootstrap.appconfig_application_id,
                &appconfig_bootstrap.appconfig_environment_id,
                &appconfig_bootstrap.appconfig_rds_secret_configuration_profile_id,
            )
        );

        match res {
            Err(e) => Err(e),
            Ok((config, secret, shared_pg, rds)) => {
                let orchestrator_config = OrchestratorConfig {
                    user_projects_cluster_arn: config.user_projects_cluster_arn,
                    user_projects_task_exec_role_arn: config.user_projects_task_exec_role_arn,
                    user_projects_task_role_arn: config.user_projects_task_role_arn,
                    user_projects_public_fqdn: config.user_projects_public_fqdn,
                    control_uri: Url::parse(&config.control_uri)?,
                    vpc_id: config.vpc_id,
                    aws_region: config.aws_region,
                    ecs_container_metrics_bucket: config.ecs_container_metrics_bucket,
                    shuttle_env: ShuttleEnv::from_str(&config.shuttle_env)?,
                    user_projects_security_groups: StringValues::from_str(
                        &config.user_projects_security_groups,
                    )?,
                    user_projects_subnets: StringValues::from_str(&config.user_projects_subnets)?,
                    user_projects_namespace_ids: StringValues::from_str(
                        &config.user_projects_namespace_ids,
                    )?,
                    cloudmap_instances_per_namespace: config.cloudmap_instances_per_namespace,
                    otel_collector_sidecar_image: Some(config.otel_collector_sidecar_image)
                        .filter(|x| !x.is_empty()),
                    auth_sidecar_image: None,
                    user_projects_rust_log: config.user_projects_rust_log,
                    proxy_port: 8000, // to be deprecated
                    control_api_port: config.control_api_port,
                    sidecar_health_port: config.sidecar_health_port,
                    ecs_events_queue: config.ecs_events_queue,
                    build_events_queue: config.build_events_queue,
                    shuttlings_concurrent_deployments_limit: config
                        .shuttlings_concurrent_deployment_limit,
                    shared_services_account: config.shared_services_account,
                    s3_materialized_analytics: config.s3_materialized_analytics,
                };

                let builder_config = BuilderConfig {
                    builder_archives_bucket: config.builder_archives_bucket,
                    builder_cargo_chef_image: config.builder_cargo_chef_image,
                    builder_runtime_base_image: config.builder_runtime_base_image,
                    builder_codebuild_project_name: config.builder_codebuild_project_name,
                    builder_buildkit_image: config.builder_buildkit_image,
                };

                let api_config = ApiConfig {
                    cors_suffix_override: Some(config.cors_suffix).filter(|x| !x.is_empty()),
                    port: config.control_api_port,
                    metrics_port: config.control_metrics_port,
                };

                let db_config = DbConfig {
                    host: config.postgres_host,
                    port: config.postgres_port,
                    user: rds.username,
                    password: rds.password,
                    name: config.postgres_db,
                };

                let secret_args = SecretArgs {
                    auth0_creds_id: secret.auth0_control_creds.id,
                    auth0_creds_secret: secret.auth0_control_creds.secret,
                    auth0_domain: config.auth0_domain,
                    auth0_audience: config.auth0_audience,
                    sendgrid_api_token: secret.sendgrid_api_token,
                    stripe_secret_key: secret.stripe_secret_key,
                };

                let shared_pg_config = SharedPgConfig {
                    host: config.shared_pg_host,
                    port: config.shared_pg_port,
                    user: shared_pg.username,
                    password: shared_pg.password,
                    name: config.shared_pg_db,
                };

                let rds_resource_config = RdsResourceConfig {
                    rds_security_group: config.user_rds_security_group,
                    rds_subnet_group: config.user_rds_subnet_group,
                };

                let acme_config = AcmeConfig {
                    http_port: config.acme_http_port,
                    creds_json: Some(serde_json::to_string(&secret.proxy_acme_json)?),
                    #[cfg(feature = "local")]
                    directory_api_url: url::Url::parse(
                        "https://ca.local.shuttle.dev:14000/acme/acme/directory",
                    )?,
                };

                let posthog_config = PosthogConfig {
                    posthog_api_key: Some(secret.posthog_api_key.api_key).filter(|x| !x.is_empty()),
                    posthog_api_url: config.posthog_api_url,
                    posthog_api_timeout_ms: config.posthog_api_timeout_ms,
                };

                let email_config = EmailConfig {
                    internal_service_mailer_queue_name: config.internal_service_mailer_queue_name,
                };

                let github_config = GithubConfig {
                    github_app_id: config.github_app_id,
                    github_app_url_name: config.github_app_url_name,
                    github_app_private_key: secret.github_app_private_key,
                    github_app_webhook_secret: secret.github_app_webhook_secret,
                    github_deployer_project_id: config.github_deployer_project_id,
                };

                Ok(ServiceConfig {
                    orchestrator: orchestrator_config,
                    builder: builder_config,
                    api: api_config,
                    database: db_config,
                    secrets: secret_args,
                    shared_pg: shared_pg_config,
                    aws_rds: rds_resource_config,
                    acme: acme_config,
                    posthog: posthog_config,
                    email: email_config,
                    github: github_config,
                })
            }
        }
    }

    // Separate `Parser` derives are used instead of #[command(flatten)] to avoid var name conflicts between the structs
    pub fn parse() -> Self {
        Self {
            orchestrator: OrchestratorConfig::parse_from::<_, OsString>([]),
            builder: BuilderConfig::parse_from::<_, OsString>([]),
            api: ApiConfig::parse_from::<_, OsString>([]),
            database: DbConfig::parse_from::<_, OsString>([]),
            secrets: SecretArgs::parse_from::<_, OsString>([]),
            shared_pg: SharedPgConfig::parse_from::<_, OsString>([]),
            aws_rds: RdsResourceConfig::parse_from::<_, OsString>([]),
            acme: AcmeConfig::parse_from::<_, OsString>([]),
            posthog: PosthogConfig::parse_from::<_, OsString>([]),
            email: EmailConfig::parse_from::<_, OsString>([]),
            github: GithubConfig::parse_from::<_, OsString>([]),
        }
    }

    /// Create a `ServiceConfig` instance suitable for
    /// use in tests by ensuring the required environment
    /// variables have suitable values set, setting any
    /// user-supplied values, then calling [`Self::parse`]
    /// before setting the environment back to its original
    /// state
    #[cfg(any(test, feature = "integration-tests"))]
    pub fn for_tests(database: DbConfig) -> Self {
        Self {
            database,
            api: ApiConfig {
                port: 8000,
                metrics_port: 9090,
                cors_suffix_override: None,
            },
            acme: AcmeConfig {
                http_port: 3000,
                creds_json: Some(String::from(
                    r#"{"id":"shuttle","urls":null,"directory":null,"key_pkcs8":"yummy-yummy-bytes"}"#,
                )),
                #[cfg(feature = "local")]
                directory_api_url: url::Url::parse(instant_acme::LetsEncrypt::Staging.url()).unwrap(),
            },
            secrets: SecretArgs {
                stripe_secret_key: String::from("sk_test_000000000000000000000000"),
                auth0_creds_id: Default::default(),
                auth0_creds_secret: Default::default(),
                auth0_domain: String::from(
                    "https://tenant.eu.auth0.com/"
                ),
                auth0_audience: String::from(
                    "https://tenant.eu.auth0.com/api/v2/"
                ),
                sendgrid_api_token: Default::default(),
            },
            builder: BuilderConfig {
                builder_archives_bucket: String::from("local-builder-archives"),
                builder_cargo_chef_image: String::from(
                    "docker.io/lukemathwalker/cargo-chef:latest-rust-alpine",
                ),
                builder_runtime_base_image: String::from("docker.io/library/alpine:latest"),
                builder_buildkit_image: String::from("docker.io/moby/buildkit:buildx-stable-1"),
                builder_codebuild_project_name: String::from("codebuild-user-instance-x86")
            },
            orchestrator: OrchestratorConfig {
                proxy_port: 8000,
                control_api_port: 8000,
                sidecar_health_port: 8000,
                shuttle_env: ShuttleEnv::Testing,
                cloudmap_instances_per_namespace: 2000,
                ecs_events_queue: String::from("ecs-events"),
                build_events_queue: String::from("codebuild-events"),
                control_uri: url::Url::parse("https://api.local.shuttle.dev").unwrap(),
                user_projects_rust_log: String::from("info"),
                user_projects_cluster_arn: String::from(
                    "arn:aws:ecs:eu-west-2:000000000000:cluster/local-user-cluster-fargate-1",
                ),
                user_projects_public_fqdn: String::from("local.shuttle.app"),
                auth_sidecar_image: Some(String::from(
                    "000000000000.dkr.ecr.eu-west-2.localhost.localstack.cloud:4566/sidecar:local",
                )),
                user_projects_task_role_arn: String::from(
                    "arn:aws:iam::000000000000:role/user-app-task-role",
                ),
                user_projects_task_exec_role_arn: String::from(
                    "arn:aws:iam::000000000000:role/user-app-task-exec-role",
                ),
                user_projects_subnets: Default::default(),
                user_projects_namespace_ids: Default::default(),
                user_projects_security_groups: Default::default(),
                shuttlings_concurrent_deployments_limit: Default::default(),
                ecs_container_metrics_bucket: Default::default(),
                aws_region: String::from("eu-west-2"),
                otel_collector_sidecar_image: Some(String::from(
                    "000000000000.dkr.ecr.eu-west-2.localhost.localstack.cloud:4566/otel-collector-sidecar:local"
                )),
                shared_services_account: Default::default(),
                vpc_id: Default::default(),
                s3_materialized_analytics: String::from("local-materialized-analytics"),
            },
            shared_pg: SharedPgConfig {
                port: 4516,
                host: String::from("localhost.localstack.cloud"),
                user: String::from("shuttle"),
                password: String::from("shuttle"),
                name: String::from("sharedpg-rds"),
            },
            aws_rds: RdsResourceConfig {
                rds_security_group: String::from("TODO"), // TODO
                rds_subnet_group: String::from("TODO"),   // TODO
            },
            posthog: PosthogConfig {
                posthog_api_key: None,
                posthog_api_url: "not used in tests".to_owned(),
                posthog_api_timeout_ms: 0,
            },
            email: EmailConfig {
                internal_service_mailer_queue_name: String::from(
                    "arn:aws:sqs::000000000000:internal-service-mailer-queue.fifo",
                ),
            },
            github: GithubConfig {
                github_app_id: 1000,
                github_app_url_name: "shuttle-github-app".to_owned(),
                github_app_private_key: "--- BEGIN".to_owned(),
                github_app_webhook_secret: "asdf".to_owned(),
                github_deployer_project_id: "proj_00000000000000000000000000".to_owned(),
            }
        }
    }
}
