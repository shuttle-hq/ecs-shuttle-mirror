use std::{fmt::Debug, io::Read, ops::Deref, path::Path, str::FromStr};

use aws_config::{Region, SdkConfig};
use rand::distr::{Alphanumeric, SampleString};
use serde_json::Value;
use shuttle_common::models::user::AccountTier;
use shuttle_control::{
    config::{aws_config_defaults, DbConfig, OrchestratorConfig, StringValues},
    pgpool_init,
    state::{
        models::{Project, ProjectConfig, ProjectNonce},
        types::ProjectId,
        users::User,
        Database,
    },
};
use sqlx::PgPool;
use testcontainers::{
    localstack::LocalStackPro,
    postgres::Postgres,
    testcontainers::{
        core::Mount, runners::AsyncRunner, ContainerAsync as TestContainer, ImageExt,
    },
};
use url::Url;

/// A convenience utility for ensuring some piece of code runs when some value created
/// or used by a test is dropped (i.e. when a test panics, or an assertion fails)
#[allow(dead_code)]
pub struct Deferred<Callable: FnOnce()>(Option<Callable>);

impl<T: FnOnce()> Deferred<T> {
    /// Cancel the execution of the deferred callable
    #[inline]
    #[allow(dead_code)]
    pub fn abort(&mut self) {
        self.0.take();
    }
}

impl<T: FnOnce()> Drop for Deferred<T> {
    fn drop(&mut self) {
        if let Some(callable) = self.0.take() {
            callable();
        }
    }
}

/// Defer the execution of the provided function until the created `Deferred` instance is dropped.
///
/// # Examples
/// ```no_run
/// # use tokio::time::Duration;
/// let some_task = tokio::spawn(async move {
///     loop {
///         tokio::time::sleep(Duration::from_secs(1)).await
///     }
/// });
///
/// let mut dead_mans_hand = defer(|| {
///     some_task.abort();
/// });
///
/// // some test code that might panic ...
///
/// dead_mans_hand.abort();
/// ```
#[inline(always)]
#[allow(dead_code)]
pub fn defer<Callable: FnOnce()>(callable: Callable) -> Deferred<Callable> {
    Deferred(Some(callable))
}

/// A [`Database`](Database) instance, pre-configured for use in `control`'s test suite
#[derive(Debug)]
#[allow(dead_code)]
pub struct DbInstance {
    /// The pre-configured [`Database`](Database) instance
    pub db: Database,

    /// A pre-created [`User`](User) record
    pub user: User,

    /// The `Database`'s configuration
    pub config: DbConfig,

    /// The [`TestContainer`](Postgres) the instance is actually running in
    pub container: TestContainer<Postgres>,
}

impl Deref for DbInstance {
    type Target = Database;

    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

#[allow(dead_code)]
impl DbInstance {
    /// Create a new `DbInstance`
    pub async fn new() -> anyhow::Result<Self> {
        Self::builder().build().await
    }

    /// Create a `DbInstance` with  a customized configuration
    pub fn pool(&self) -> &PgPool {
        &self.db.db
    }

    /// Create a `DbInstance` with a customized configuration
    pub fn builder() -> DbInstanceBuilder {
        DbInstanceBuilder::default()
    }

    /// The instance's connection string
    pub fn connection_uri(&self) -> String {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            &self.config.user,
            &self.config.password,
            &self.config.host,
            &self.config.port,
            &self.config.name
        )
    }

    /// Create a new user of the specified tier
    pub async fn create_user<T>(&self, tier: T) -> anyhow::Result<User>
    where
        AccountTier: TryFrom<T>,
        <AccountTier as TryFrom<T>>::Error: 'static + Sync + Send + std::error::Error,
    {
        let tier = AccountTier::try_from(tier)?;
        let name = format!("user-{}", Alphanumeric.sample_string(&mut rand::rng(), 6));

        self.db
            .create_user(&name, tier)
            .await
            .map_err(anyhow::Error::from)
    }

    /// Create a new project with a linked domain
    pub async fn create_project(&self, project_name: &str) -> Project {
        self.db
            .try_create_project_and_domain(
                &self.user.id,
                project_name,
                &ProjectConfig::default_pingora("arn"),
                "local.shuttle.app",
            )
            .await
            .unwrap()
    }

    pub async fn create_project_with_id_without_domain(
        &self,
        project_name: &str,
        project_id: &str,
    ) -> Project {
        let project_id = ProjectId::from_str(project_id).unwrap();

        self.db
            .create_project(
                &project_id,
                &self.user.id,
                project_name,
                &ProjectNonce::default(),
                &ProjectConfig::default_pingora("arn"),
            )
            .await
            .unwrap()
    }
}

/// Builder-utility for creating [`DbInstance`](DbInstance)s with customized configurations
#[derive(Clone, Debug, Default)]
pub struct DbInstanceBuilder {
    /// The image tag the db's container will use
    ///
    /// > Default: `15.8-alpine`
    image_tag: Option<String>,

    /// The name of the Shuttle [`User`](User) that will be created in the db
    ///
    /// > Default: `testing`
    user_name: Option<String>,

    /// The [`tier`](AccountTier) of the created Shuttle user
    ///
    /// > Default: `basic`
    user_tier: Option<AccountTier>,

    /// The db name for the Postgres instance inside the container
    ///
    /// > Default: `shuttle`
    db_name: Option<String>,

    /// The username for the Postgres instance inside the container
    ///
    /// > Default: `shuttle`
    db_username: Option<String>,

    /// The password for the Postgres instance inside the container
    ///
    /// > Default: `shuttle`
    db_password: Option<String>,
}

#[allow(dead_code)]
impl DbInstanceBuilder {
    /// Build the configured `DbInstance`
    pub async fn build(self) -> anyhow::Result<DbInstance> {
        let (image_tag, username, db_name, password) = (
            self.image_tag.unwrap_or(String::from("16.3-alpine")),
            self.db_username.unwrap_or(String::from("shuttle")),
            self.db_name.unwrap_or(String::from("shuttle")),
            self.db_password.unwrap_or(String::from("shuttle")),
        );

        // startup the postgres container
        let container = Postgres::default()
            .with_user(&username)
            .with_password(&password)
            .with_db_name(&db_name)
            .with_tag(&image_tag)
            .start()
            .await?;

        let config = DbConfig {
            password,
            name: db_name,
            user: username,
            host: container.get_host().await?.to_string(),
            port: container.get_host_port_ipv4(5432).await?,
        };

        let db = Database::new(pgpool_init(&config).await?);

        // enable verbose query logging in the db container
        sqlx::query("UPDATE pg_settings SET setting = 'all' WHERE name = 'log_statement'")
            .execute(&db.db)
            .await
            .ok();

        let (user_name, user_tier) = (
            self.user_name.unwrap_or(String::from("testing")),
            self.user_tier.unwrap_or(AccountTier::Basic),
        );

        let user = db.create_user(&user_name, user_tier).await?;

        Ok(DbInstance {
            db,
            user,
            config,
            container,
        })
    }

    /// Set the name of the tag of the Postgres image that will be used to run the database container
    pub fn image_tag<T: AsRef<str>>(mut self, value: T) -> Self {
        self.image_tag.replace(value.as_ref().to_string());

        self
    }

    /// Set the name of the [`User`](User) that will be created in the built database instance
    pub fn user_name<T: AsRef<str>>(mut self, value: T) -> Self {
        self.user_name.replace(value.as_ref().to_string());

        self
    }

    /// Set the [`AccountTier`](AccountTier) of the [`User`](User) that will be created in the built database instance
    pub fn user_tier<T>(mut self, value: T) -> Self
    where
        AccountTier: TryFrom<T>,
    {
        if let Ok(value) = AccountTier::try_from(value) {
            self.user_tier.replace(value);
        }

        self
    }

    /// Set the db name for the Postgres db the instance will connect to
    pub fn db_name<T: AsRef<str>>(mut self, value: T) -> Self {
        self.db_name.replace(value.as_ref().to_string());

        self
    }

    /// Set the username for the Postgres db the instance will connect to
    pub fn db_username<T: AsRef<str>>(mut self, value: T) -> Self {
        self.db_username.replace(value.as_ref().to_string());

        self
    }

    /// Set the password for the Postgres db the instance will connect to
    pub fn db_password<T: AsRef<str>>(mut self, value: T) -> Self {
        self.db_password.replace(value.as_ref().to_string());

        self
    }

    /// Set a randomly generated string as the password for the Postgres instance
    pub fn random_db_pass(mut self, value: bool) -> Self {
        if value {
            self.db_password
                .replace(Alphanumeric.sample_string(&mut rand::rng(), 12));
        }

        self
    }
}

/// Convenience builder for the OrchestratorConfig struct for use with Localstack
pub struct OrchestratorConfigLocalStackBuilder {
    inner: OrchestratorConfig,
}

impl Default for OrchestratorConfigLocalStackBuilder {
    fn default() -> Self {
        Self {
            inner: OrchestratorConfig {
                user_projects_cluster_arn: String::from(
                    "arn:aws:ecs:eu-west-2:000000000000:cluster/local-user-cluster-fargate-1",
                ),
                user_projects_task_exec_role_arn: String::from(
                    "arn:aws:iam::000000000000:role/user-app-task-exec-role",
                ),
                user_projects_task_role_arn: String::from(
                    "arn:aws:iam::000000000000:role/user-app-task-role",
                ),
                user_projects_public_fqdn: String::from("local.shuttle.app"),
                control_uri: Url::from_str("https://api.local.shuttle.dev").unwrap(),
                aws_region: String::from("eu-west-2"),
                ecs_container_metrics_bucket: String::from("otel-data"),
                shuttle_env: shuttle_control::config::ShuttleEnv::Testing,
                user_projects_security_groups: StringValues::from_str("").unwrap(),
                user_projects_subnets: StringValues::from_str("").unwrap(),
                user_projects_namespace_ids: StringValues::from_str("").unwrap(),
                otel_collector_sidecar_image: Some(String::from("hello-world:linux")),
                auth_sidecar_image: Some(String::from("hello-world:linux")),
                shared_services_account: String::from("000000000000"),
                cloudmap_instances_per_namespace: 200,
                user_projects_rust_log: String::from("${USER_PROJECTS_RUST_LOG:-info}"),
                proxy_port: 8000,
                control_api_port: 8001,
                sidecar_health_port: 8000,
                ecs_events_queue: String::from("ecs-events"),
                build_events_queue: String::from("codebuild-events"),
                shuttlings_concurrent_deployments_limit: 100,
                vpc_id: Default::default(),
                s3_materialized_analytics: String::from("shuttle-materialized-analytics"),
            },
        }
    }
}

impl OrchestratorConfigLocalStackBuilder {
    pub fn with_cluster_name(mut self, cluster_name: &str) -> Self {
        self.inner.user_projects_cluster_arn =
            format!("arn:aws:ecs:eu-west-2:000000000000:cluster/{cluster_name}");
        self
    }
    pub fn build(self) -> OrchestratorConfig {
        self.inner
    }
}

/// Convenience struct to create a LocalStackPro container
pub struct LocalStackProContainer {
    pub localstack: TestContainer<LocalStackPro>,
    pub aws_config: SdkConfig,
}

impl LocalStackProContainer {
    /// Create a localstack-pro container and AWS configuration that communicates
    /// with localstack
    ///
    /// Note: ensure you keep the localstack reference on the stack,
    /// as 'Drop' will bring the container down
    pub async fn new() -> anyhow::Result<Self> {
        // load .env file in case the localstack token is there
        dotenvy::dotenv().ok();

        let localstack = LocalStackPro::default()
            .with_mount(Mount::bind_mount(
                "/var/run/docker.sock",
                "/var/run/docker.sock",
            ))
            .with_tag("4.2.0")
            .with_env_var("DEBUG", "1")
            .start()
            .await?;

        let endpoint = format!(
            "http://{}:{}",
            localstack.get_host().await?,
            localstack.get_host_port_ipv4(4566).await?
        );

        let aws_config = aws_config_defaults()
            .await
            .into_builder()
            .region(Some(Region::from_static("eu-west-2")))
            .endpoint_url(endpoint)
            .build();

        Ok(Self {
            localstack,
            aws_config,
        })
    }
}

pub fn read_test_events<P: AsRef<Path>>(dir: P) -> std::io::Result<Vec<Value>> {
    let mut json_values = Vec::new();

    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok()) // Ignore errors
        .collect();

    // Sort entries by filename
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();

        // Only process files with a .json extension
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            let mut file = std::fs::File::open(&path)?;
            let mut contents = String::new();
            file.read_to_string(&mut contents)?;

            match serde_json::from_str::<Value>(&contents) {
                Ok(json) => json_values.push(json),
                Err(e) => eprintln!("Failed to parse JSON in {}: {}", path.display(), e),
            }
        }
    }

    Ok(json_values)
}

/// Create a self-signed CA cert and use it to sign an end-entity certificate with a given subject,
/// returning the end-entity certificate and private key pair.
pub fn generate_test_cert_and_pk(
    subject: String,
) -> anyhow::Result<(rcgen::Certificate, rcgen::KeyPair)> {
    // We need a non-expired certificate for each test, so we create one here. First we need to
    // set up a CA cert and key.
    let ca_key = rcgen::KeyPair::generate()?;
    let mut distinguished_name = rcgen::DistinguishedName::new();
    distinguished_name.push(rcgen::DnType::CommonName, "Pebble CA".to_owned());

    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.distinguished_name = distinguished_name;
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);

    let ca_cert = ca_params.self_signed(&ca_key)?;

    // Next, create an end-entity certificate and pk for use in the test, signed with the CA
    // key.
    let ee_key = rcgen::KeyPair::generate()?;

    let mut ee_params = rcgen::CertificateParams::new(vec![])?;
    let mut distinguished_name = rcgen::DistinguishedName::new();
    distinguished_name.push(rcgen::DnType::CommonName, subject);
    ee_params.distinguished_name = distinguished_name;

    let ee_cert = ee_params.signed_by(&ee_key, &ca_cert, &ca_key)?;

    Ok((ee_cert, ee_key))
}
