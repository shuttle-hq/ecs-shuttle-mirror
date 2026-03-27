use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use email_address::EmailAddress;
use models::ProjectConfig;
use rand::distr::{Alphanumeric, SampleString};
use sha2::{Digest, Sha256};
use shuttle_backends_internal::{
    key::ApiKey,
    models::{
        certs::ChainAndPrivateKey,
        state::{AcmeChallenge, CustomCertificate},
    },
};
use shuttle_common::models::{
    deployment::{BuildMeta, DeploymentState, GIT_STRINGS_MAX_LENGTH},
    error::ApiError,
    resource::{ResourceState, ResourceType},
    telemetry::{TelemetrySinkConfig, TelemetrySinkConfigDiscriminants},
    user::{AccountTier, SubscriptionType},
};
use sqlx::{
    postgres::{PgListener, PgRow},
    query, query_as, query_scalar, FromRow, PgPool, Pool, Postgres, QueryBuilder, Row as _,
};
use tracing::{instrument, warn, Instrument, Span};

use crate::{
    api::error::Exists,
    constants::{PROJECT_SECRET_LENGTH, SHUTTLINGS_PROJECT_NAME_PREFIX_SQL},
    orchestrator::events::{
        codebuild::{BuildPhase, BuildPhaseStatus},
        ecs::TaskStateChangeDetail,
    },
    state::{
        error::{AssertRowsAffected, Error, Result},
        models::{
            Build, BuildStatus, Deployment, EcsEventRecord, GithubInstallation,
            GithubInstallationRepo, GithubRepoLink, Project, ProjectNonce, RecordRequest, Resource,
            ResourceTypeWrapper, TaskCounts, TaskState, TeamInvite,
        },
        types::{
            BuildId, CertId, DeploymentId, DeviceAuthToken, EcsDeploymentId, EventId, InviteId,
            ProjectId, ResourceId, TaskId, UserId,
        },
        users::{Subscription, User},
    },
};

pub mod error;
pub mod models;
pub mod types;
pub mod users;

/// The cluster id of the control aurora cluster, we add this to the instrumentation of all our
/// control database queries, so we can easily group them in Datadog.
const AURORA_CLUSTER_ID: &str = "control-rds";

#[derive(Debug, thiserror::Error)]
#[error("Out of order ECS event")]
pub struct OutOfOrder;

#[derive(Clone, Debug)]
pub struct Database {
    pub db: Pool<Postgres>,
}

impl Database {
    pub fn new(pool: PgPool) -> Self {
        Self { db: pool }
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
        shuttle.channel.name = %channel,
    ))]
    pub async fn create_listener(&self, channel: &str) -> Result<PgListener> {
        let mut listener = PgListener::connect_with(&self.db).await?;
        listener.listen(channel).await?;

        Ok(listener)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_projects_user_can_access(&self, user_id: &UserId) -> Result<Vec<Project>> {
        // order by: personal projects first, then in groups per other owner (team), then oldest first
        Ok(query_as(
            "
            SELECT
                id, user_id, name, nonce, p.created_at, repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
            WHERE
                user_id = $1
                OR user_id IN (
                    SELECT team_user_id FROM team_memberships WHERE user_id = $1
                )
            ORDER BY user_id = $1 DESC, user_id, p.created_at
            ",
        )
        .bind(user_id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_projects_user_owns(&self, user_id: &UserId) -> Result<Vec<Project>> {
        Ok(query_as(
            "
            SELECT
                id, user_id, name, nonce, p.created_at, repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
            WHERE
                user_id = $1
            ORDER BY p.created_at
            ",
        )
        .bind(user_id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn count_projects_user_owns(&self, user_id: &UserId) -> Result<i64> {
        Ok(
            query_scalar("SELECT count(*) FROM active_projects WHERE user_id = $1")
                .bind(user_id.as_ref())
                .fetch_one(&self.db)
                .await?,
        )
    }

    /// Return the project IDs of all projects the given user owns that are in an active state.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn active_projects_user_owns(&self, user_id: &UserId) -> Result<Vec<ProjectId>> {
        Ok(query(
            "
            SELECT
                distinct D.project_id
            FROM deployments D
                JOIN active_projects P
                    ON D.project_id = P.id
            WHERE
                P.user_id = $1
                AND D.state IN ($2, $3, $4, $5)
            ",
        )
        .bind(user_id.as_ref())
        .bind(DeploymentState::Running.to_string())
        .bind(DeploymentState::InProgress.to_string())
        .bind(DeploymentState::Pending.to_string())
        .bind(DeploymentState::Building.to_string())
        .try_map(|row| Ok(ProjectId::from_str(row.try_get("project_id")?)?))
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn project_by_id(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        Ok(query_as(
            "
            SELECT
                id, user_id, name, nonce, p.created_at,  repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
            WHERE id = $1
            ",
        )
        .bind(project_id.as_ref())
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.project.name = name,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn project_by_user_and_name(
        &self,
        user_id: &UserId,
        name: &str,
    ) -> Result<Option<Project>> {
        Ok(query_as(
            "
            SELECT
                id, user_id, name, nonce, p.created_at, repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
            WHERE name = $1 AND user_id = $2
            ",
        )
        .bind(name)
        .bind(user_id.as_ref())
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn project_by_secret(&self, project_secret: &str) -> Result<Option<Project>> {
        Ok(query_as(
            "
            SELECT
                id, user_id, name, nonce, p.created_at, repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
            WHERE secret = $1
            ",
        )
        .bind(project_secret)
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn new_projects(&self, days: i64) -> Result<Vec<String>> {
        Ok(
            query_scalar("SELECT id FROM active_projects WHERE created_at >= $1")
                .bind(Utc::now() - TimeDelta::days(days))
                .fetch_all(&self.db)
                .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn project_secret(&self, project_id: &ProjectId) -> Result<String> {
        Ok(
            query_scalar("SELECT secret FROM active_projects WHERE id = $1")
                .bind(project_id.as_ref())
                .fetch_one(&self.db)
                .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_free_tier_projects_for_gc(&self, days: i64) -> Result<Vec<Project>> {
        Ok(query_as(
            "
            SELECT
                p.id, p.user_id, p.name, p.nonce, p.created_at, p.repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
                JOIN (SELECT project_id, MAX(created_at) AS last_deployment FROM deployments WHERE state = $1 GROUP BY project_id) d
                    ON p.id = d.project_id
                JOIN active_users u
                    ON p.user_id = u.user_id
            WHERE
                u.account_tier = $2
                AND d.last_deployment < $3
            ",
        )
        .bind(DeploymentState::Running.to_string())
        .bind(AccountTier::Basic.to_string())
        .bind(Utc::now() - TimeDelta::days(days))
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_shuttlings_projects_for_gc(&self, minutes: i64) -> Result<Vec<Project>> {
        // TODO: check deployment state in the new way here.
        Ok(query_as(
            "
            SELECT
                p.id, p.user_id, p.name, p.nonce, p.created_at, p.repo_uri, c.raw_json AS config
            FROM active_projects p
                JOIN project_config c
                    ON p.id = c.project_id
                JOIN (SELECT project_id, MAX(created_at) AS last_deployment FROM deployments WHERE state = $1 GROUP BY project_id) d
                    ON p.id = d.project_id
            WHERE
                p.name LIKE $2
                AND d.last_deployment < $3
            "
        )
        .bind(DeploymentState::Running.to_string())
        .bind(SHUTTLINGS_PROJECT_NAME_PREFIX_SQL)
        .bind(Utc::now() - TimeDelta::minutes(minutes))
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id,
        shuttle.user.id = %user_id,
        shuttle.project.cluster.arn = config.cluster_arn(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn try_create_project_and_domain(
        &self,
        user_id: &UserId,
        name: &str,
        config: &ProjectConfig,
        wildcard_fqdn: &str,
    ) -> Result<Project> {
        let project_id = ProjectId::new();
        Span::current().record("shuttle.project.id", project_id.as_ref());

        // Since the nonce is short, the chance of a (name, nonce) collision is non-negligible, so we retry
        // the project creation until there is no unique constraint violation, or until max attempts have
        // been reached.
        // TODO?: query (name,nonce) instead of trying the entire insert?
        let max_attempts = 5;
        let mut failed_attempts = 0;
        let project = loop {
            let nonce = ProjectNonce::default();

            match self
                .create_project(&project_id, user_id, name, &nonce, config)
                .await
            {
                Ok(project) => break project,
                Err(Error::Db(err)) => {
                    // This error could also be due to:
                    // - a project ID (ulid) collision, but that is very rare, and a retry would be
                    // useful.
                    // - if a user tries to create the same project several times concurrently, we
                    // could get a (project, user_id) unique constraint violation, because the same
                    // project name was used, and several calls proceeded to the creation stage before
                    // any were persisted in the database. However, in the vast majority of cases, if a
                    // project with a given name exists for a project, it will be returned before trying
                    // to create a new one.
                    if err
                        .as_database_error()
                        .is_some_and(|db_err| db_err.is_unique_violation())
                    {
                        failed_attempts += 1;
                        tracing::warn!(
                            failed_attempts,
                            "project creation failed due to (name,nonce) collision"
                        );
                    } else {
                        return Err(ApiError::internal_safe("failed to create project", err).into());
                    }
                }
                Err(err) => {
                    return Err(ApiError::internal_safe("failed to create project", err).into())
                }
            }

            if failed_attempts >= max_attempts {
                tracing::error!(
                    failed_attempts,
                    "failed to create project due to (name,nonce) collisions"
                );
                return Err(ApiError::internal("failed to create project").into());
            }
        };

        self.create_domain(
            &format!("{}.{}", project.subdomain_name(), wildcard_fqdn),
            &project.id,
            None,
            false,
        )
        .await?;

        Ok(project)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        shuttle.project.cluster.arn = config.cluster_arn(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_project(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        name: &str,
        nonce: &ProjectNonce,
        config: &ProjectConfig,
    ) -> Result<Project> {
        // TODO: extract this from db layer, create a newtype to generate it correctly.
        let secret = Alphanumeric.sample_string(&mut rand::rng(), PROJECT_SECRET_LENGTH);

        let project = query_as(
            "
            WITH
                p AS (
                    INSERT INTO projects (id, name, user_id, nonce, secret) VALUES ($1, $2, $3, $4, $5)
                    RETURNING id, user_id, name, nonce, created_at, repo_uri
                ),
                c AS (
                    INSERT INTO project_config (project_id, raw_json) VALUES ($1, $6)
                    RETURNING raw_json
                )
            SELECT
                id, name, user_id, nonce, created_at, repo_uri, raw_json AS config
            FROM
                p, c
            ",
        )
        .bind(project_id.as_ref())
        .bind(name)
        .bind(user_id.as_ref())
        .bind(nonce.as_ref())
        .bind(&secret)
        .bind(config)
        .fetch_one(&self.db)
        .await?;

        Ok(project)
    }

    // helper function, no instrumentation needed
    pub async fn mark_project_and_related_resources_deleted(
        &self,
        project_id: &ProjectId,
    ) -> Result<()> {
        self.unset_feature_flags(project_id.as_ref()).await?;
        for (fqdn, _cert_id) in self.get_all_project_domains(project_id).await? {
            self.delete_domain_and_related_cert(&fqdn).await?;
        }
        self.delete_project_gh_repo(project_id, false).await?;
        self.mark_project_deleted(project_id).await
    }

    // helper function, no instrumentation needed
    pub async fn delete_domain_and_related_cert(&self, fqdn: &str) -> Result<Option<CertId>> {
        let cert_id = self.delete_domain(fqdn).await?;
        if let Some(ref cert_id) = cert_id {
            self.mark_cert_deleted(cert_id).await?;
        }
        Ok(cert_id)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    async fn mark_project_deleted(&self, project_id: &ProjectId) -> Result<()> {
        query(
            "
            UPDATE projects
            SET deleted_at = $1
            WHERE id = $2 AND deleted_at IS NULL
            ",
        )
        .bind(Utc::now())
        .bind(project_id.as_ref())
        .execute(&self.db)
        .await?
        .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_name(&self, project_id: &ProjectId, name: &str) -> Result<()> {
        query("UPDATE projects SET name = $1 WHERE id = $2 AND deleted_at IS NULL")
            .bind(name)
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    /// Check whether a project name already exists for a given account.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn check_project_name_exists(&self, user_id: &UserId, name: &str) -> Result<bool> {
        Ok(
            query("SELECT 1 FROM active_projects WHERE user_id = $1 AND name = $2")
                .bind(user_id.as_ref())
                .bind(name)
                .fetch_optional(&self.db)
                .await?
                .is_some(),
        )
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_owner(&self, project_id: &ProjectId, user_id: &UserId) -> Result<()> {
        query("UPDATE projects SET user_id = $1 WHERE id = $2 AND deleted_at IS NULL")
            .bind(user_id.as_ref())
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_config(
        &self,
        project_id: &ProjectId,
        config: &ProjectConfig,
    ) -> Result<()> {
        query("UPDATE project_config SET raw_json = to_jsonb($1) WHERE project_id = $2")
            .bind(config)
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_repo_uri(&self, project_id: &ProjectId, repo_uri: &str) -> Result<()> {
        query("UPDATE projects SET repo_uri = $1 WHERE id = $2 AND deleted_at IS NULL")
            .bind(repo_uri)
            .bind(project_id.to_string())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_cloudmap_ids(
        &self,
        project_id: &ProjectId,
        cloudmap_service_id: &str,
        cloudmap_namespace_id: &str,
        cloudmap_namespace_name: &str,
    ) -> Result<()> {
        query(
            "
            UPDATE project_config SET raw_json = raw_json || (
                jsonb_build_object(
                    'cloudmap_service_id', to_jsonb($1::TEXT),
                    'cloudmap_namespace_id', to_jsonb($2::TEXT),
                    'cloudmap_namespace_name', to_jsonb($3::TEXT)
                )
            )
            WHERE project_id = $4
            ",
        )
        .bind(cloudmap_service_id)
        .bind(cloudmap_namespace_id)
        .bind(cloudmap_namespace_name)
        .bind(project_id.to_string())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.deployment.id = deployment_id.as_ref(),
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn check_deployment_project(
        &self,
        deployment_id: &DeploymentId,
        project_id: &ProjectId,
    ) -> Result<bool> {
        Ok(
            query("SELECT 1 FROM deployments WHERE id = $1 AND project_id = $2")
                .bind(deployment_id.as_ref())
                .bind(project_id.as_ref())
                .fetch_optional(&self.db)
                .await?
                .is_some(),
        )
    }

    /// Deployment without looking up a linked build
    #[instrument(skip_all, fields(
        shuttle.deployment.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn deployment_bare(&self, id: &DeploymentId) -> Result<Option<Deployment>> {
        Ok(query_as(
            "
            SELECT
                  D.id AS id
                , D.project_id AS project_id
                , D.ecs_deployment_id AS ecs_deployment_id
                , D.updated_at AS updated_at
                , D.created_at AS created_at
                , D.cluster_arn AS cluster_arn
                , D.image_tag AS image_tag
                , D.state AS state
                , D.redeployment_of AS redeployment_of
                , D.description AS description
                , D.created_via AS created_via
            FROM deployments AS D
            WHERE id = $1
            ",
        )
        .bind(id.as_ref())
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        aws.ecs.deployment_id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn deployment_by_ecs_depl_id_with_optional_build(
        &self,
        id: &EcsDeploymentId,
    ) -> Result<Option<Deployment>> {
        Ok(query(&format!(
            "{}
            WHERE D.ecs_deployment_id = $1
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(id.as_ref())
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_optional(&self.db)
        .await?)
    }

    /// Deployment with its linked build, if there is a (correctly parsed) build
    #[instrument(skip_all, fields(
        shuttle.deployment.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn deployment_with_optional_build(
        &self,
        id: &DeploymentId,
    ) -> Result<Option<Deployment>> {
        Ok(query(&format!(
            "{}
            WHERE D.id = $1
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(id.as_ref())
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_optional(&self.db)
        .await?)
    }

    /// Get the count of in progress builds for a given project.
    #[instrument(skip_all, fields(
        shuttle.project.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
    ))]
    pub async fn project_in_progress_build_count(&self, id: &ProjectId) -> Result<i64> {
        Ok(
            query_scalar("SELECT count(*) FROM builds WHERE project_id = $1 AND status = $2")
                .bind(id.as_ref())
                .bind(BuildStatus::InProgress.as_ref())
                .fetch_one(&self.db)
                .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn total_running_shuttlings_projects_count(&self) -> Result<i64> {
        Ok(query_scalar(
            "
            SELECT
                count(distinct D.project_id)
            FROM deployments D
                JOIN projects P
                    ON D.project_id = P.id
            WHERE
                P.name LIKE $1
                AND D.state = $2
            ",
        )
        .bind(SHUTTLINGS_PROJECT_NAME_PREFIX_SQL)
        .bind(DeploymentState::Running.to_string())
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        offset,
        limit,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn deployments_with_optional_builds(
        &self,
        project_id: &ProjectId,
        offset: i32,
        limit: i32,
    ) -> Result<Vec<Deployment>> {
        Ok(query(&format!(
            "{}
            WHERE D.project_id = $1
            ORDER BY D.created_at DESC
            OFFSET $2
            LIMIT $3
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(project_id.as_ref())
        .bind(offset)
        .bind(limit)
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.project.cluster.arn = cluster_arn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_deployment_with_build(
        &self,
        project_id: &ProjectId,
        cluster_arn: &str,
        repo_uri: &str,
        build_meta: &BuildMeta,
        created_via: Option<&str>,
    ) -> Result<Deployment> {
        let build_id = self.create_build(project_id.as_ref(), build_meta).await?;

        let id = DeploymentId::new();
        let image_tag = if cfg!(feature = "local") {
            // local stack assumes the image is always tagged "local"
            format!("{repo_uri}:local")
        } else {
            format!("{repo_uri}:{build_id}")
        };
        query(
            "
            INSERT INTO deployments (id, project_id, cluster_arn, image_tag, build_id, state, created_via)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ",
        )
        .bind(id.as_ref())
        .bind(project_id.as_ref())
        .bind(cluster_arn)
        .bind(image_tag)
        .bind(build_id.as_ref())
        .bind(DeploymentState::Pending.to_string())
        .bind(created_via)
        .execute(&self.db)
        .await?;

        // Fetch it with the build attached
        let deployment = self
            .deployment_with_optional_build(&id)
            .await?
            .ok_or_else(|| ApiError::internal("failed to fetch deployment after creating it"))?;

        Ok(deployment)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.project.cluster.arn = cluster_arn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_deployment_with_image(
        &self,
        project_id: &ProjectId,
        cluster_arn: &str,
        image_tag: Option<String>,
        redeployment_of: Option<&DeploymentId>,
    ) -> Result<Deployment> {
        let id = DeploymentId::new();
        query(
            "
            INSERT INTO deployments (id, project_id, cluster_arn, image_tag, state, redeployment_of)
            VALUES ($1, $2, $3, $4, $5, $6)
            ",
        )
        .bind(id.as_ref())
        .bind(project_id.as_ref())
        .bind(cluster_arn)
        .bind(image_tag)
        .bind(DeploymentState::Pending.to_string())
        .bind(redeployment_of.map(|id| id.as_ref()))
        .execute(&self.db)
        .await?;

        // Fetch it without a build attached
        let deployment = self
            .deployment_bare(&id)
            .await?
            .ok_or_else(|| ApiError::internal("failed to fetch deployment after creating it"))?;

        Ok(deployment)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_deployment_symbolic(
        &self,
        project_id: &ProjectId,
        state: DeploymentState,
        description: Option<&str>,
        created_via: Option<&str>,
    ) -> Result<Deployment> {
        let id = DeploymentId::new();
        query(
            "
            INSERT INTO deployments (id, project_id, state, description, created_via)
            VALUES ($1, $2, $3, $4, $5)
            ",
        )
        .bind(id.as_ref())
        .bind(project_id.as_ref())
        .bind(state.to_string())
        .bind(description)
        .bind(created_via)
        .execute(&self.db)
        .await?;

        // Fetch it without a build attached
        let deployment = self
            .deployment_bare(&id)
            .await?
            .ok_or_else(|| ApiError::internal("failed to fetch deployment after creating it"))?;

        Ok(deployment)
    }

    #[instrument(skip_all, fields(
        shuttle.deployment.id = id.as_ref(),
        aws.ecs.deployment_id = ecs_deployment_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_ecs_deployment_id(
        &self,
        id: &DeploymentId,
        ecs_deployment_id: &EcsDeploymentId,
    ) -> Result<()> {
        query("UPDATE deployments SET ecs_deployment_id = $1 WHERE id = $2")
            .bind(ecs_deployment_id.as_ref())
            .bind(id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn project_pending_deployments(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<Deployment>> {
        let v = query(&format!(
            "{}
            WHERE D.project_id = $1 AND D.state = $2
            ORDER BY D.created_at DESC
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(project_id.as_ref())
        .bind(DeploymentState::Pending.to_string())
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_all(&self.db)
        .await?;

        Ok(v)
    }

    /// Updates the deployment state. This is normally done by processing ECS events, but in some
    /// cases we need to override it, for example for internal errors during ecs deployment
    /// creation.
    /// TODO: set a description column here about why the state was overridden?
    #[instrument(skip_all, fields(
        shuttle.deployment.id = id.as_ref(),
        shuttle.deployment.state = %state,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_deployment_state_internal(
        &self,
        id: &DeploymentId,
        state: &DeploymentState,
    ) -> Result<()> {
        query("UPDATE deployments SET state = $1 WHERE id = $2")
            .bind(state.to_string())
            .bind(id.as_ref())
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Insert a resource record, or update the data and the config fields if a resource of the
    /// given type already exists for a project with the given project id.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %resource.r#type,
        shuttle.resource.state = %resource.state,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_or_update_resource(
        &self,
        project_id: &ProjectId,
        resource: RecordRequest,
    ) -> Result<()> {
        query(
            "
            INSERT INTO resources (id, project_id, type, config, data, state)
            VALUES($1, $2, $3, $4, $5, $6)
            ON CONFLICT (type, project_id)
            WHERE resources.deleted_at IS NULL
            DO UPDATE SET config = $4, data = $5, state = $6
            ",
        )
        .bind(resource.id.as_ref())
        .bind(project_id.as_ref())
        .bind(resource.r#type.to_string())
        .bind(resource.config)
        .bind(resource.data)
        .bind(resource.state.to_string())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    /// Get a resource based on the type and the Project ID, if the resource has not been marked
    /// as deleted. We should only have one resource of each type per project.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %r#type.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_resource_by_type(
        &self,
        r#type: impl AsRef<str>,
        project_id: &ProjectId,
    ) -> Result<Option<Resource>> {
        Ok(
            query_as("SELECT * FROM active_resources WHERE project_id = $1 AND type = $2")
                .bind(project_id.as_ref())
                .bind(r#type.as_ref())
                .fetch_optional(&self.db)
                .await?,
        )
    }

    /// Fetch all resources belonging to a project that have not been marked as deleted.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_resources(
        &self,
        project_id: &ProjectId,
        include_unknown: bool,
    ) -> Result<Vec<Resource>> {
        Ok(
            query_as::<_, Resource>("SELECT * FROM active_resources WHERE project_id = $1")
                .bind(project_id.as_ref())
                .fetch_all(&self.db)
                .await?
                .into_iter()
                .filter(|record| {
                    include_unknown || matches!(record.r#type, ResourceTypeWrapper::Known(_))
                })
                .collect(),
        )
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn count_user_rds_records(&self, user_id: &UserId) -> Result<i64> {
        let result = query_scalar(
            "
            WITH user_projects AS (
                SELECT id
                FROM active_projects
                WHERE user_id = $1
            )
            SELECT COUNT(r.id) AS rds_count
            FROM user_projects p
                JOIN active_resources r
                    ON r.project_id = p.id
            WHERE r.type IN ($2, $3, $4);
        ",
        )
        .bind(user_id.as_ref())
        .bind(ResourceType::DatabaseAwsRdsPostgres.to_string())
        .bind(ResourceType::DatabaseAwsRdsMySql.to_string())
        .bind(ResourceType::DatabaseAwsRdsMariaDB.to_string())
        .fetch_one(&self.db)
        .await?;

        Ok(result)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn most_recent_deployment_with_optional_build(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<Deployment>> {
        Ok(query(&format!(
            "{}
            WHERE D.project_id = $1
            ORDER BY D.created_at DESC
            LIMIT 1
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(project_id.as_ref())
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_optional(&self.db)
        .await?)
    }

    // In practice, getting multiple running deployments means there is an ongoing rolling deployment
    // which hasn't stopped the previous deployment. If we want to get the latest running deployment,
    // we can choose the one that was updated the latest. The returned deployments are ordered descending
    // based on the `created_at` column.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn running_deployments_with_optional_builds(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<Deployment>> {
        Ok(query(&format!(
            "{}
            WHERE D.project_id = $1 AND D.state = $2
            ORDER BY D.created_at DESC
            ",
            Deployment::SELECT_DEPL_AND_BUILD_SQL
        ))
        .bind(project_id.as_ref())
        .bind(DeploymentState::Running.to_string())
        .try_map(|row| {
            let mut deployment = Deployment::from_row(&row)?;
            deployment.build = Build::from_row_prefixed(&row, "build").ok();
            Ok(deployment)
        })
        .fetch_all(&self.db)
        .await?)
    }

    /// Returns the most recently created running deployment,
    /// or the most recently created deployment if none are running.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn current_deployment_with_optional_build(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<Deployment>> {
        // No need to sort it here, the DB query should order the result by `created_at` field.
        match self
            .running_deployments_with_optional_builds(project_id)
            .await?
            .first()
        {
            Some(running) => Ok(Some(running.to_owned())),
            None => {
                self.most_recent_deployment_with_optional_build(project_id)
                    .await
            }
        }
    }

    /// Mark a resource record as deleted, by setting its deleted_at column to the current time.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %r#type.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_project_resource(
        &self,
        project_id: &ProjectId,
        r#type: impl AsRef<str>,
    ) -> Result<()> {
        query(
            "
            UPDATE resources
            SET deleted_at = $1, state = $2
            WHERE project_id = $3 AND type = $4 AND deleted_at IS NULL
            ",
        )
        .bind(Utc::now())
        .bind(ResourceState::Deleted.to_string())
        .bind(project_id.as_ref())
        .bind(r#type.as_ref())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    /// Secrets can have PII and other sensitive user data that we should not retain indefinitely,
    /// therefore we permanently delete them, rather than marking them as deleted.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn permanently_delete_project_secrets(&self, project_id: &ProjectId) -> Result<()> {
        query("DELETE FROM resources WHERE project_id = $1 AND type = $2")
            .bind(project_id.as_ref())
            .bind(ResourceType::Secrets.to_string())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.build.id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_build(&self, project_id: &str, build_meta: &BuildMeta) -> Result<BuildId> {
        let id = BuildId::new();
        Span::current().record("shuttle.build.id", id.as_ref());
        query("
            INSERT INTO builds (id, project_id, status, git_commit_id, git_commit_msg, git_branch_name, git_dirty)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
        ")
        .bind(id.as_ref())
        .bind(project_id)
        .bind(BuildStatus::Pending.as_ref())
        .bind(build_meta.git_commit_id.as_ref().map(|s| s.chars().take(GIT_STRINGS_MAX_LENGTH).collect::<String>()))
        .bind(build_meta.git_commit_msg.as_ref().map(|s| s.chars().take(GIT_STRINGS_MAX_LENGTH).collect::<String>()))
        .bind(build_meta.git_branch.as_ref().map(|s| s.chars().take(GIT_STRINGS_MAX_LENGTH).collect::<String>()))
        .bind(build_meta.git_dirty.as_ref())
        .execute(&self.db)
        .await?;

        Ok(id)
    }

    #[instrument(skip_all, fields(
        otel.kind = "Server",
        shuttle.build.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_build(&self, id: &BuildId) -> Result<Build> {
        Ok(query_as(
            "
            SELECT
                id, project_id, status, code_build_id, created_at, git_commit_id, git_commit_msg, git_branch_name, git_dirty
            FROM builds WHERE id = $1
            "
        )
        .bind(id.as_ref())
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.build.id = build_id.as_ref(),
        shuttle.build.code_build_id = code_build_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_code_build_id(
        &self,
        build_id: &BuildId,
        code_build_id: &str,
    ) -> Result<()> {
        query("UPDATE builds SET code_build_id = $1 WHERE id = $2")
            .bind(code_build_id)
            .bind(build_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.build.id = build_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_build_status(&self, build_id: &BuildId, status: BuildStatus) -> Result<()> {
        query("UPDATE builds SET status = $1 WHERE id = $2")
            .bind(status.as_ref())
            .bind(build_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.build.code_build_id = code_build_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_build_phase_from_codebuild_event(
        &self,
        code_build_id: &str,
        phase: &BuildPhase,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        query("UPDATE builds SET phase = $1, started_at = $2 WHERE code_build_id = $3")
            .bind(phase)
            .bind(started_at)
            .bind(code_build_id)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.build.code_build_id = code_build_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_build_status_from_codebuild_event(
        &self,
        code_build_id: &str,
        status: &BuildPhaseStatus,
        done_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        query("UPDATE builds SET status = $1, done_at = $2 WHERE code_build_id = $3")
            .bind(status.as_ref())
            .bind(done_at)
            .bind(code_build_id)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.build.id = build_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_build_failure(&self, build_id: &BuildId, reason: &str) -> Result<()> {
        query("UPDATE builds SET status = $1, failure_reason = $2 WHERE id = $3")
            .bind(BuildStatus::Failed.as_ref())
            .bind(reason)
            .bind(build_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn unfinished_build_count(&self) -> Result<i64> {
        query_scalar(
            "
            SELECT
                COUNT(id)
            FROM builds
            WHERE
                status NOT IN ($1, $2)
            ",
        )
        .bind(BuildStatus::Failed.as_ref())
        .bind(BuildStatus::Succeeded.as_ref())
        .fetch_one(&self.db)
        .await
        .map_err(Error::from)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_cloudmap_details(
        &self,
        project_id: &ProjectId,
    ) -> Result<(String, String, String)> {
        Ok(query(
            "
            SELECT
                raw_json->>'cloudmap_service_id'::TEXT AS cloudmap_service_id,
                raw_json->>'cloudmap_namespace_id'::TEXT AS cloudmap_namespace_id,
                raw_json->>'cloudmap_namespace_name'::TEXT AS cloudmap_namespace_name
            FROM project_config
            WHERE project_id = $1
            ",
        )
        .bind(project_id.as_ref())
        .try_map(|r: PgRow| {
            Ok((
                r.try_get("cloudmap_service_id")?,
                r.try_get("cloudmap_namespace_id")?,
                r.try_get("cloudmap_namespace_name")?,
            ))
        })
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_filled_cloudmap_namespaces(
        &self,
        namespace_instance_limit: i32,
    ) -> Result<Vec<String>> {
        // Since we want to re-use namespace slots after projects are deleted,
        // and the fact that the cloudmap service deletion happens a short while after project deletion,
        // we only fill this up to N - 50 services for the extra swingroom of up to 50 services awaiting deletion.
        const NAMESPACE_HEADROOM: i32 = 50;
        let limit = namespace_instance_limit - NAMESPACE_HEADROOM;

        Ok(query(
            "
            SELECT pc.raw_json->>'cloudmap_namespace_id' AS cloudmap_namespace_id
            FROM project_config pc
                JOIN projects p
                    ON pc.project_id = p.id
            WHERE
                p.deleted_at IS NULL
                AND pc.raw_json->>'cloudmap_namespace_id' IS NOT NULL
                AND pc.raw_json->>'cloudmap_service_id' IS NOT NULL
            GROUP BY cloudmap_namespace_id
            HAVING COUNT(pc.raw_json->>'cloudmap_namespace_id') >= $1
            ",
        )
        .bind(limit)
        .try_map(|r: PgRow| r.try_get("cloudmap_namespace_id"))
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.auth0_id = %auth0_id,
        shuttle.user.tier = %tier,
        shuttle.user.id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_user(&self, auth0_id: &str, tier: AccountTier) -> Result<User> {
        let id = UserId::new();
        Span::current().record("shuttle.user.id", id.as_ref());

        // Deprecated field, will be removed. Kept for data pipeline support
        let account_name = auth0_id
            .replace("github|", "github-")
            .replace("google-oauth2|", "google-oauth2-")
            .replace("auth0|", "auth0-");

        let user = query_as(
            "INSERT INTO users
            (account_name, key, account_tier, user_id, auth0_id, created_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING *",
        )
        .bind(account_name)
        .bind(ApiKey::generate().as_ref())
        .bind(tier.to_string())
        .bind(id.as_ref())
        .bind(auth0_id)
        .bind(Utc::now())
        .fetch_one(&self.db)
        .await?;

        Ok(user)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.user.tier = %tier,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_user_tier(&self, user_id: &UserId, tier: &AccountTier) -> Result<()> {
        query("UPDATE users SET account_tier = $1 WHERE user_id = $2 AND deleted_at IS NULL")
            .bind(tier.to_string())
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    /// Set or unset the suspended_at column, which can be used to block their access to the API.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_user_suspended_at(&self, user_id: &UserId, suspend: bool) -> Result<()> {
        query("UPDATE users SET suspended_at = $1 WHERE user_id = $2 AND deleted_at IS NULL")
            .bind(if suspend { Some(Utc::now()) } else { None })
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    /// Does not populate subs or flags
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_bare_user_by_id(&self, user_id: &UserId) -> Result<Option<User>> {
        let user: Option<User> = query_as("SELECT * FROM active_users WHERE user_id = $1")
            .bind(user_id.as_ref())
            .fetch_optional(&self.db)
            .await?;

        Ok(user)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_user_subscriptions(&self, user_id: &UserId) -> Result<Vec<Subscription>> {
        Ok(query_as(
            "SELECT
                subscription_id, type, quantity, created_at, updated_at, user_id
            FROM subscriptions
            WHERE user_id = $1",
        )
        .bind(user_id.as_ref().to_string())
        .fetch_all(&self.db)
        .await?)
    }

    /// Does not populate subs or flags
    #[instrument(skip_all, fields(
        shuttle.user.auth0_id = auth0_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_bare_user_by_auth0_id(&self, auth0_id: &str) -> Result<Option<User>> {
        Ok(
            query_as("SELECT * FROM active_users WHERE account_name = $1 OR auth0_id = $1")
                .bind(auth0_id)
                .fetch_optional(&self.db)
                .await?,
        )
    }

    /// Does not populate subs or flags
    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_bare_user_by_key(&self, key: ApiKey) -> Result<Option<User>> {
        Ok(query_as("SELECT * FROM active_users WHERE key = $1")
            .bind(key.as_ref())
            .fetch_optional(&self.db)
            .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_user_key(&self, user_id: &UserId, key: ApiKey) -> Result<()> {
        query("UPDATE users SET key = $1 WHERE user_id = $2 AND deleted_at IS NULL")
            .bind(key.as_ref())
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn users_for_protrial_downgrade(&self) -> Result<Vec<String>> {
        Ok(query_scalar(
            "SELECT user_id FROM active_users WHERE account_tier = $1 AND created_at <= $2",
        )
        .bind(AccountTier::ProTrial.to_string())
        .bind(Utc::now().checked_sub_signed(TimeDelta::days(14)).unwrap())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn mark_user_deleted(&self, user_id: &UserId) -> Result<()> {
        // account_name is not nullable, but the column will soon be removed
        query(
            "
            UPDATE users
            SET deleted_at = $1, key = NULL, auth0_id = NULL, account_name = ''
            WHERE user_id = $2 AND deleted_at IS NULL",
        )
        .bind(Utc::now())
        .bind(user_id.as_ref())
        .execute(&self.db)
        .await?
        .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.user.subscription.id = %subscription_id,
        shuttle.user.subscription.r#type = %subscription_type,
        shuttle.user.subscription.quantity = %subscription_quantity,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn insert_subscription(
        &self,
        user_id: &UserId,
        subscription_id: &str,
        subscription_type: &SubscriptionType,
        subscription_quantity: i32,
    ) -> Result<()> {
        let mut transaction = self.db.begin().await?;

        if *subscription_type == SubscriptionType::Pro {
            query("UPDATE users SET account_tier = $1 WHERE user_id = $2 AND deleted_at IS NULL")
                .bind(AccountTier::Pro.to_string())
                .bind(user_id.as_ref())
                .execute(&mut *transaction)
                .await?
                .assert_rows_affected()?;
        }

        // Insert a new subscription. If the same type of subscription already exists, update the
        // subscription id and quantity.
        query(
            "
            INSERT INTO subscriptions (subscription_id, user_id, type, quantity)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (user_id, type)
            DO UPDATE SET subscription_id = EXCLUDED.subscription_id, quantity = EXCLUDED.quantity
            ",
        )
        .bind(subscription_id)
        .bind(user_id.as_ref())
        .bind(subscription_type.to_string())
        .bind(subscription_quantity)
        .execute(&mut *transaction)
        .await?
        // In case no rows were updated, this means the account doesn't exist.
        .assert_rows_affected()?;

        transaction.commit().await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.subscription.id = %subscription_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_subscription(&self, subscription_id: &str) -> Result<Option<Subscription>> {
        Ok(query_as(
            "
            SELECT
                subscription_id, type, quantity, created_at, updated_at, user_id
            FROM subscriptions
            WHERE subscription_id = $1
            ",
        )
        .bind(subscription_id)
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.subscription.id = %subscription_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_subscription(&self, subscription_id: &str) -> Result<()> {
        query("DELETE FROM subscriptions WHERE subscription_id = $1")
            .bind(subscription_id)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_feature_flag(&self, entity: &str, flag: &str) -> Result<()> {
        query("INSERT INTO feature_flags (entity, flag) VALUES ($1, $2)")
            .bind(entity)
            .bind(flag)
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }
    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn unset_feature_flag(&self, entity: &str, flag: &str) -> Result<()> {
        query("DELETE FROM feature_flags WHERE entity = $1 AND flag = $2")
            .bind(entity)
            .bind(flag)
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }
    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn unset_feature_flags(&self, entity: &str) -> Result<()> {
        query("DELETE FROM feature_flags WHERE entity = $1")
            .bind(entity)
            .execute(&self.db)
            .await?;

        Ok(())
    }
    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn feature_flags(&self, entity: &str) -> Result<Vec<String>> {
        Ok(query("SELECT flag FROM feature_flags WHERE entity = $1")
            .bind(entity)
            .try_map(|r: PgRow| r.try_get("flag"))
            .fetch_all(&self.db)
            .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.domain.fqdn = fqdn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_domain(
        &self,
        fqdn: &str,
        project_id: &ProjectId,
        cert_id: Option<&CertId>,
        has_alb: bool,
    ) -> Result<()> {
        query(
            "
            INSERT INTO domains
            (fqdn, project_id, custom_certificate_id, has_alb)
            VALUES ($1, $2, $3, $4)
            ",
        )
        .bind(fqdn)
        .bind(project_id.as_ref())
        .bind(cert_id.map(|c| c.as_ref()))
        .bind(has_alb)
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.domain.fqdn = fqdn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    async fn delete_domain(&self, fqdn: &str) -> Result<Option<CertId>> {
        Ok(query(
            "
            DELETE FROM domains WHERE fqdn = $1
            RETURNING custom_certificate_id
            ",
        )
        .bind(fqdn)
        .try_map(|r: PgRow| {
            Ok(r.try_get::<Option<&str>, _>("custom_certificate_id")?
                .map(CertId::from_str)
                .transpose()?)
        })
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.certificate.id = cert_id.as_ref(),
        shuttle.certificate.subject = %cpk.subject(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_or_update_cert(
        &self,
        cert_id: &CertId,
        cpk: &ChainAndPrivateKey,
    ) -> Result<()> {
        query(
            "
            INSERT INTO custom_certificates
            (id, subject, full_chain, private_key, not_after)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (id)
                WHERE custom_certificates.deleted_at IS NULL
            DO UPDATE SET
                subject = $2, full_chain = $3, private_key = $4, not_after = $5
            ",
        )
        .bind(cert_id.as_ref())
        .bind(cpk.subject())
        .bind(&cpk.full_chain)
        .bind(&cpk.private_key)
        .bind(cpk.not_after())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.certificate.id = cert_id.as_ref(),
        shuttle.certificate.subject = subject,
        acm.cert.arn = acm_cert_arn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_or_update_acm_cert(
        &self,
        cert_id: &CertId,
        subject: &str,
        not_after: &DateTime<Utc>,
        acm_cert_arn: &str,
    ) -> Result<()> {
        query(
            "
            INSERT INTO custom_certificates
            (id, subject, full_chain, private_key, not_after, acm_cert_arn)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (id)
                WHERE custom_certificates.deleted_at IS NULL
            DO UPDATE SET
                subject = $2, full_chain = $3, private_key = $4, not_after = $5
            ",
        )
        .bind(cert_id.as_ref())
        .bind(subject)
        // ACM certs are stored in ACM, as a temporary solution (famous last words) to simplify the
        // implementation of ALB feature custom domains, we just insert empty strings for these
        // certs.
        .bind("")
        .bind("")
        .bind(not_after)
        .bind(acm_cert_arn)
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.certificate.id = cert_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn mark_cert_deleted(&self, cert_id: &CertId) -> Result<()> {
        // blank out the private key when deleting
        query(
            "
            UPDATE custom_certificates
            SET private_key = '', deleted_at = $1
            WHERE id = $2 AND deleted_at IS NULL
            ",
        )
        .bind(Utc::now())
        .bind(cert_id.as_ref())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_old_certificates(&self) -> Result<Vec<(CertId, String, Option<String>)>> {
        Ok(query(
            "
            SELECT id, subject, acm_cert_arn
            FROM custom_certificates
            WHERE deleted_at IS NULL
            AND not_after < CURRENT_TIMESTAMP + INTERVAL '60 days'
            ",
        )
        .try_map(|r: PgRow| {
            Ok((
                CertId::from_str(r.try_get("id")?)?,
                r.try_get("subject")?,
                r.try_get("acm_cert_arn")?,
            ))
        })
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_acme_challenge(
        &self,
        well_known_value: &str,
        key_auth: &str,
    ) -> Result<()> {
        query("INSERT INTO acme_challenges (well_known_value, key_auth) VALUES ($1, $2)")
            .bind(well_known_value)
            .bind(key_auth)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_acme_challenge(
        &self,
        well_known_value: &str,
    ) -> Result<Option<AcmeChallenge>> {
        Ok(query_as(
            "SELECT well_known_value, key_auth FROM acme_challenges WHERE well_known_value = $1",
        )
        .bind(well_known_value)
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_acme_challenge(&self, well_known_value: &str) -> Result<()> {
        query("DELETE FROM acme_challenges WHERE well_known_value = $1")
            .bind(well_known_value)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_domains(
        &self,
        project_id: &ProjectId,
        has_alb: bool,
    ) -> Result<Vec<(String, Option<CertId>)>> {
        Ok(query(
            "
            SELECT fqdn, custom_certificate_id
            FROM domains
            WHERE project_id = $1
            AND has_alb = $2
            ",
        )
        .bind(project_id.as_ref())
        .bind(has_alb)
        .try_map(|r: PgRow| {
            Ok((
                r.try_get("fqdn")?,
                r.try_get::<Option<&str>, _>("custom_certificate_id")?
                    .map(CertId::from_str)
                    .transpose()?,
            ))
        })
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_all_project_domains(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<(String, Option<CertId>)>> {
        Ok(query(
            "
            SELECT fqdn, custom_certificate_id
            FROM domains
            WHERE project_id = $1
            ",
        )
        .bind(project_id.as_ref())
        .try_map(|r: PgRow| {
            Ok((
                r.try_get("fqdn")?,
                r.try_get::<Option<&str>, _>("custom_certificate_id")?
                    .map(CertId::from_str)
                    .transpose()?,
            ))
        })
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_domain_by_fqdn(
        &self,
        fqdn: &str,
    ) -> Result<Option<(String, Option<CertId>, ProjectId)>> {
        Ok(query(
            "
            SELECT fqdn, custom_certificate_id, project_id
            FROM domains
            WHERE fqdn = $1
            ",
        )
        .bind(fqdn)
        .try_map(|r: PgRow| {
            Ok((
                r.try_get("fqdn")?,
                r.try_get::<Option<&str>, _>("custom_certificate_id")?
                    .map(CertId::from_str)
                    .transpose()?,
                ProjectId::from_str(r.try_get("project_id")?)?,
            ))
        })
        .fetch_optional(&self.db)
        .await?)
    }

    // helper function, no instrumentation needed
    pub async fn get_project_http_uris(
        &self,
        project_id: &ProjectId,
        has_alb: bool,
    ) -> Result<Vec<String>> {
        Ok(self
            .get_project_domains(project_id, has_alb)
            .await?
            .into_iter()
            .map(|(fqdn, _)| format!("https://{fqdn}"))
            .collect::<Vec<_>>())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_certs(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<CustomCertificate>> {
        Ok(query_as(
            "
            SELECT
                C.id, C.subject, C.full_chain, C.private_key, C.not_after, C.acm_cert_arn
            FROM
                custom_certificates AS C
                JOIN domains AS D
                    ON D.custom_certificate_id = C.id
            WHERE D.project_id = $1
            ",
        )
        .bind(project_id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn count_user_domains_with_custom_cert(&self, user_id: &UserId) -> Result<i64> {
        Ok(query_scalar(
            "
            SELECT
                count(D.custom_certificate_id)
            FROM
                domains AS D
                JOIN active_projects P
                    ON D.project_id = P.id
            WHERE
                D.custom_certificate_id IS NOT NULL
                AND P.user_id = $1
            ",
        )
        .bind(user_id.as_ref())
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn count_project_domains_with_custom_cert(
        &self,
        project_id: &ProjectId,
    ) -> Result<i64> {
        Ok(query_scalar(
            "
            SELECT
                count(D.custom_certificate_id)
            FROM domains AS D
                JOIN active_projects P
                    ON D.project_id = P.id
            WHERE
                D.custom_certificate_id IS NOT NULL
                AND P.id = $1
            ",
        )
        .bind(project_id.as_ref())
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.certificate.id = cert_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_cert_by_id(&self, cert_id: &CertId) -> Result<CustomCertificate> {
        Ok(query_as(
            "
            SELECT id, subject, full_chain, private_key, not_after, acm_cert_arn
            FROM custom_certificates
            WHERE id = $1 AND deleted_at IS NULL
            ",
        )
        .bind(cert_id.as_ref())
        .fetch_one(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.device_auth.token,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_device_auth_token(&self) -> Result<DeviceAuthToken> {
        let token = DeviceAuthToken::new();
        Span::current().record("shuttle.device_auth.token", token.as_ref());
        query("INSERT INTO device_auth_sessions (token) VALUES ($1);")
            .bind(token.as_ref())
            .execute(&self.db)
            .await?;

        Ok(token)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.device_auth.token = %token,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn finalize_device_auth_token(
        &self,
        token: &DeviceAuthToken,
        user_id: &UserId,
    ) -> Result<()> {
        query(
            "UPDATE device_auth_sessions SET user_id = $1 WHERE token = $2 AND completed_at IS NULL;",
        )
        .bind(user_id.as_ref())
        .bind(token.as_ref())
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[allow(unused_variables)]
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_telemetry_configs(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<TelemetrySinkConfig>> {
        let vec = sqlx::query_scalar::<_, Vec<u8>>(
            "
            SELECT data FROM resources
            WHERE
              project_id = $1
              AND state = $2
              AND type LIKE $3
              AND deleted_at IS NULL;
            ",
        )
        .bind(project_id.as_ref())
        .bind("ready")
        .bind("project::telemetry::%::config")
        .fetch_all(&self.db)
        .await
        .map_err(Error::from)
        .and_then(|v| {
            v.into_iter()
                .map(|data| Ok(serde_json::from_slice(&data)?))
                .collect::<Result<Vec<_>>>()
        })?;

        Ok(vec)
    }

    #[allow(unused_variables)]
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn update_project_telemetry_config(
        &self,
        project_id: &ProjectId,
        config: TelemetrySinkConfig,
    ) -> Result<()> {
        sqlx::query(
            "
            INSERT INTO resources (id, project_id, type, data, config, state)
                VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (type, project_id) WHERE deleted_at IS NULL
            DO UPDATE
            SET data = EXCLUDED.data,
                config = EXCLUDED.config,
                state = EXCLUDED.state
            WHERE resources.type = EXCLUDED.type",
        )
        .bind(ResourceId::new().as_ref())
        .bind(project_id.as_ref())
        .bind(config.as_db_type())
        .bind(serde_json::to_vec(&config)?)
        .bind(b"{}")
        .bind("ready")
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[allow(unused_variables)]
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_project_telemetry_config(
        &self,
        project_id: &ProjectId,
        sink: TelemetrySinkConfigDiscriminants,
    ) -> Result<()> {
        query("DELETE FROM resources WHERE project_id = $1 AND type = $2")
            .bind(project_id.as_ref())
            .bind(sink.as_db_type())
            .execute(&self.db)
            .await
            .inspect(|result| {
                tracing::debug!(
                    sink_name = sink.as_ref(),
                    "removed {} configuration records",
                    result.rows_affected()
                );
            })?
            .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn persist_ecs_event(&self, event: &serde_json::Value) -> Result<()> {
        let id = EventId::new();
        query(
            "
            INSERT INTO events (id, raw_event)
            VALUES ($1, $2)
            ",
        )
        .bind(id.as_ref())
        .bind(sqlx::types::Json(event))
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_events(&self) -> Result<Vec<EcsEventRecord>> {
        let records = query_as(
            "
            SELECT
            id,
            raw_event,
            inserted_at,
            raw_event ->> 'detail-type' as event_type
            FROM events
            ",
        )
        .fetch_all(&self.db)
        .await?;

        Ok(records)
    }

    // TODO: record some tracing fields from the event detail?
    #[instrument(skip_all, fields(
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn upsert_task_state_and_update_deployment_state(
        &self,
        event_detail: &TaskStateChangeDetail,
    ) -> Result<(Option<OutOfOrder>, Option<DeploymentState>)> {
        let mut trx = self.db.begin().await?;

        let existing_deployment: Option<i32> = query_scalar(
            "
            SELECT 1
            FROM deployments
            WHERE ecs_deployment_id = $1
            ",
            // TODO: add FOR UPDATE and select id/state, then only update state at the end if it
            // changes?
        )
        .bind(event_detail.deployment_id.as_ref())
        .fetch_optional(&self.db)
        .instrument(tracing::info_span!(
            "check_deployment_exists",
            shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
        ))
        .await?;

        match existing_deployment {
            // For local development a race condition will be triggered where the first task event
            // for a deployment arrives after the ECS SDK service creation was started, but before
            // a response was received and the deployment ID was set. If we created a new deployment
            // here and set a deployment ID, the initial call would try to set the same deployment
            // id when it eventually receives a response, leading to a unique constraint violation.
            //
            // While unlikely, it is possible to hit this race condition in prod, if there is some
            // delay in receiving the create service response. However, this is so rare in a
            // non-local environment that we've opted to simply skip the event for local runs. That
            // also means that a deployment made outside of the Shuttle API would mean the
            // deployment would not be recorded in the deployments table, and its events would land
            // in the DLQ.
            #[cfg(feature = "local")]
            None => {
                warn!(
                    error = &OutOfOrder as &dyn std::error::Error,
                    %event_detail.project_id,
                    %event_detail.deployment_id,
                    "Received ECS event for deployment that may still be being created"
                );
                return Ok((Some(OutOfOrder), None));
            }
            #[cfg(not(feature = "local"))]
            None => {
                warn!("received task event for deployment that isn't recorded internally");

                let project_id = &event_detail.project_id;

                let deployment = self
                    .create_deployment_with_image(
                        project_id,
                        &event_detail.cluster_arn,
                        event_detail.image_tag.clone(),
                        None,
                    )
                    .await?;

                self.set_ecs_deployment_id(&deployment.id, &event_detail.deployment_id)
                    .await?;
            }
            Some(_) => {}
        }

        let previous_event_version: Option<i32> = query_scalar(
            "
            SELECT event_version
            FROM tasks
            WHERE task_arn = $1
            FOR UPDATE
            ",
        )
        .bind(&event_detail.task_arn)
        .fetch_optional(&mut *trx)
        .instrument(tracing::info_span!(
            "fetch_previous_task_version",
            shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
        ))
        .await?;

        if let Some(previous_version) = previous_event_version {
            match (previous_version as i64).cmp(&(event_detail.version as i64)) {
                // If the event version hasn't changed, we've received a duplicate event, we can
                // skip the upsert.
                std::cmp::Ordering::Equal => {
                    warn!(%previous_version, "received duplicate ECS event");
                    return Ok((None, None));
                }
                // If the event version is less than the previously received event, we've received
                // an event out of order, so it should be put back in the SQS queue.
                std::cmp::Ordering::Greater => {
                    warn!(
                        error = &OutOfOrder as &dyn std::error::Error,
                        %event_detail.version,
                        %previous_version,
                        "Received out-of-order ECS task state change event"
                    );
                    return Ok((Some(OutOfOrder), None));
                }
                std::cmp::Ordering::Less => {}
            }
        }

        let id = TaskId::new();
        query(
            "
            INSERT INTO tasks (
                id, ecs_deployment_id, task_arn, state, desired_state, event_version,
                started_at, stopping_at, stopped_at, stopped_reason, stop_code
            ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11
            )
            ON CONFLICT (task_arn)
            DO UPDATE
            SET
                state = EXCLUDED.state,
                desired_state = EXCLUDED.desired_state,
                event_version = EXCLUDED.event_version,
                updated_at = NOW(),
                started_at = COALESCE(EXCLUDED.started_at, tasks.started_at),
                stopping_at = COALESCE(EXCLUDED.stopping_at, tasks.stopping_at),
                stopped_at = COALESCE(EXCLUDED.stopped_at, tasks.stopped_at),
                stopped_reason = COALESCE(EXCLUDED.stopped_reason, tasks.stopped_reason),
                stop_code = COALESCE(EXCLUDED.stop_code, tasks.stop_code)
            ",
        )
        .bind(id.as_ref())
        .bind(event_detail.deployment_id.as_ref())
        .bind(&event_detail.task_arn)
        .bind(event_detail.last_status.to_string())
        .bind(event_detail.desired_status.to_string())
        .bind(event_detail.version as i32)
        .bind(event_detail.started_at)
        .bind(event_detail.stopping_at)
        .bind(event_detail.stopped_at)
        .bind(&event_detail.stopped_reason)
        .bind(&event_detail.stop_code)
        .execute(&mut *trx)
        .instrument(tracing::info_span!(
            "upsert_task",
            shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
        ))
        .await?;

        let tasks: Vec<TaskState> = query_as(
            "
            SELECT
                id,
                ecs_deployment_id,
                task_arn,
                state,
                desired_state,
                event_version,
                inserted_at,
                updated_at,
                started_at,
                stopping_at,
                stopped_at,
                stopped_reason,
                stop_code
            FROM tasks
            WHERE ecs_deployment_id = $1
            ORDER BY started_at, inserted_at DESC
            ",
        )
        .bind(event_detail.deployment_id.as_ref())
        .fetch_all(&mut *trx)
        .instrument(tracing::info_span!(
            "fetch_tasks",
            shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
        ))
        .await?;

        let task_counts = TaskCounts::from(tasks.as_ref());

        let state = DeploymentState::from(&task_counts);

        query("UPDATE deployments SET state = $1 WHERE ecs_deployment_id = $2")
            .bind(state.to_string())
            .bind(event_detail.deployment_id.as_ref())
            .execute(&mut *trx)
            .instrument(tracing::info_span!(
                "update_deployment_state",
                shuttle.aurora.cluster.id = AURORA_CLUSTER_ID
            ))
            .await?;
        trx.commit().await?;

        Ok((None, Some(state)))
    }

    #[instrument(skip_all, fields(
        aws.ecs.deployment_id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn deployment_tasks(&self, id: &EcsDeploymentId) -> Result<Vec<TaskState>> {
        Ok(query_as(
            "
            SELECT
                id,
                ecs_deployment_id,
                task_arn,
                state,
                desired_state,
                event_version,
                inserted_at,
                updated_at,
                started_at,
                stopping_at,
                stopped_at,
                stopped_reason,
                stop_code
            FROM tasks
            WHERE ecs_deployment_id = $1
            ORDER BY started_at, inserted_at DESC
            ",
        )
        .bind(id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn add_team_member(&self, team_user_id: &UserId, user_id: &UserId) -> Result<()> {
        query("INSERT INTO team_memberships (team_user_id, user_id) VALUES ($1, $2)")
            .bind(team_user_id.as_ref())
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn remove_team_member(&self, team_user_id: &UserId, user_id: &UserId) -> Result<()> {
        query("DELETE FROM team_memberships WHERE team_user_id = $1 AND user_id = $2")
            .bind(team_user_id.as_ref())
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    /// When a user is deleted, all their team memberships should be deleted too
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    async fn delete_all_team_memberships(&self, user_id: &UserId) -> Result<()> {
        query("DELETE FROM team_memberships WHERE user_id = $1")
            .bind(user_id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn is_team_member(&self, team_user_id: &UserId, user_id: &UserId) -> Result<bool> {
        // owner is member of his own team
        if team_user_id == user_id {
            return Ok(true);
        }

        Ok(query_scalar(
            "SELECT true FROM team_memberships WHERE team_user_id = $1 AND user_id = $2",
        )
        .bind(team_user_id.as_ref())
        .bind(user_id.as_ref())
        .fetch_optional(&self.db)
        .await?
        .unwrap_or_default())
    }

    /// Count of non-owner members
    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn team_member_count(&self, team_user_id: &UserId) -> Result<i64> {
        Ok(
            query_scalar("SELECT count(user_id) FROM team_memberships WHERE team_user_id = $1")
                .bind(team_user_id.as_ref())
                .fetch_one(&self.db)
                .await?,
        )
    }

    /// Only returns non-owner members
    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn list_team_members(&self, team_user_id: &UserId) -> Result<Vec<UserId>> {
        Ok(
            query("SELECT user_id FROM team_memberships WHERE team_user_id = $1")
                .bind(team_user_id.as_ref())
                .try_map(|r: PgRow| Ok(UserId::from_str(r.try_get("user_id")?)?))
                .fetch_all(&self.db)
                .await?,
        )
    }

    /// Returns teams that this user is member of, not including his own (because there is no membership to oneself's team yet)
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn list_team_memberships(&self, user_id: &UserId) -> Result<Vec<UserId>> {
        Ok(
            query("SELECT team_user_id FROM team_memberships WHERE user_id = $1")
                .bind(user_id.as_ref())
                .try_map(|r: PgRow| Ok(UserId::from_str(r.try_get("team_user_id")?)?))
                .fetch_all(&self.db)
                .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.team_invite.id,
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_team_invite(
        &self,
        team_user_id: &UserId,
        email: &EmailAddress,
    ) -> Result<InviteId> {
        // delete expired invites for this team so that the (team_id, email_hash)
        // unique index does not collide if an email is invited again
        query("DELETE FROM team_invites WHERE team_id = $1 AND expires_at <= $2")
            .bind(team_user_id.as_ref())
            .bind(Utc::now())
            .execute(&self.db)
            .await?;

        let email_hash = Sha256::digest(email.email().as_bytes());
        let exists: Option<bool> =
            query_scalar("SELECT true FROM team_invites WHERE team_id = $1 AND email_hash = $2")
                .bind(team_user_id.as_ref())
                .bind(email_hash.as_slice())
                .fetch_optional(&self.db)
                .await?;
        if exists.is_some() {
            return Err(ApiError::from(Exists("invite")).into());
        }

        let id = InviteId::new();
        Span::current().record("shuttle.team_invite.id", id.as_ref());

        // Note: if we should go back to storing invitee's email anonymized, use this
        // let email_anon = anonymize_email(email);
        let email_anon = email.email();

        query(
            "
            INSERT INTO team_invites (id, team_id, email_anon, email_hash, expires_at)
            VALUES ($1, $2, $3, $4, $5)
            ",
        )
        .bind(id.as_ref())
        .bind(team_user_id.as_ref())
        .bind(email_anon)
        .bind(email_hash.as_slice())
        .bind(Utc::now().checked_add_signed(TimeDelta::days(3)).unwrap())
        .execute(&self.db)
        .await?;

        Ok(id)
    }

    #[instrument(skip_all, fields(
        shuttle.team_invite.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_team_invite(&self, id: &InviteId) -> Result<Option<TeamInvite>> {
        Ok(
            query_as("SELECT id, team_id, email_anon, email_hash, expires_at FROM team_invites WHERE id = $1")
                .bind(id.as_ref())
                .fetch_optional(&self.db)
                .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.team_invite.id = id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_team_invite(&self, id: &InviteId, team_user_id: &UserId) -> Result<()> {
        query("DELETE FROM team_invites WHERE id = $1 AND team_id = $2")
            .bind(id.as_ref())
            .bind(team_user_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;
        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_team_invites(&self, team_user_id: &UserId) -> Result<Vec<TeamInvite>> {
        Ok(query_as(
            "
            SELECT id, team_id, email_anon, email_hash, expires_at
            FROM team_invites
            WHERE team_id = $1 AND expires_at > $2
            ",
        )
        .bind(team_user_id.as_ref())
        .bind(Utc::now())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.team.id = team_user_id.as_ref(),
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn team_invite_count(&self, team_user_id: &UserId) -> Result<i64> {
        Ok(
            query_scalar(
                "SELECT count(*) FROM team_invites WHERE team_id = $1 AND expires_at > $2",
            )
            .bind(team_user_id.as_ref())
            .bind(Utc::now())
            .fetch_one(&self.db)
            .await?,
        )
    }

    #[instrument(skip_all, fields(
        shuttle.team_invite.id = id.as_ref(),
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn resolve_team_invite(
        &self,
        id: &InviteId,
        team_user_id: &UserId,
        user_id: &UserId,
    ) -> Result<()> {
        // TODO: norrland transaction
        self.add_team_member(team_user_id, user_id).await?;
        query("DELETE FROM team_invites WHERE id = $1")
            .bind(id.as_ref())
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.gh_connection.token_id = %token_id,
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_gh_connection(
        &self,
        token_id: &str,
        user_id: &UserId,
        from_url: Option<&str>,
    ) -> Result<()> {
        query(
            "
            INSERT INTO gh_connections (token_id, user_id, from_url)
            VALUES ($1, $2, $3)
            ",
        )
        .bind(token_id)
        .bind(user_id.as_ref())
        .bind(from_url)
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.gh_connection.token_id = %token_id,
        shuttle.gh_installation.id = installation_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn connect_gh_connection(
        &self,
        token_id: &str,
        installation_id: i64,
    ) -> Result<Option<String>> {
        let from_url = query(
            "
            UPDATE gh_connections SET installation_id = $1
            WHERE token_id = $2
            RETURNING from_url
            ",
        )
        .bind(installation_id)
        .bind(token_id)
        .try_map(|r| r.try_get("from_url"))
        .fetch_one(&self.db)
        .await?;

        Ok(from_url)
    }

    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = id,
        shuttle.gh_installation.account_id = account_id,
        shuttle.gh_installation.account_name = %account_name,
        shuttle.gh_installation.account_type = %account_type,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn create_gh_installation(
        &self,
        id: i64,
        account_id: i64,
        account_name: &str,
        account_type: &str,
    ) -> Result<()> {
        query(
            "
            INSERT INTO gh_installations (id, gh_account_id, gh_account_name, gh_account_type)
            VALUES ($1, $2, $3, $4)
            ",
        )
        .bind(id)
        .bind(account_id)
        .bind(account_name)
        .bind(account_type)
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_gh_installation(&self, id: i64) -> Result<()> {
        // idempotent delete
        query("DELETE FROM gh_installations WHERE id = $1")
            .bind(id)
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn check_user_gh_installation(
        &self,
        user_id: &UserId,
        installation_id: i64,
    ) -> Result<bool> {
        Ok(query(
            "
            SELECT 1
            FROM gh_connections c
                JOIN gh_installations i ON c.installation_id = i.id
            WHERE c.user_id = $1 AND i.id = $2
            ",
        )
        .bind(user_id.as_ref())
        .bind(installation_id)
        .fetch_optional(&self.db)
        .await?
        .is_some())
    }

    /// Errors if called with an empty iterator
    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = installation_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn add_gh_installation_repos(
        &self,
        installation_id: i64,
        repos: impl IntoIterator<Item = (i64, &str, &str)>,
    ) -> Result<()> {
        // upsert
        QueryBuilder::new(
            "INSERT INTO gh_installation_repos (installation_id, repo_id, owner, name) ",
        )
        .push_values(repos, |mut b, r| {
            b.push_bind(installation_id)
                .push_bind(r.0)
                .push_bind(r.1)
                .push_bind(r.2);
        })
        .push(
            " ON CONFLICT (installation_id, repo_id) DO UPDATE SET owner = EXCLUDED.owner, name = EXCLUDED.name",
        )
        .build()
        .execute(&self.db)
        .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = installation_id,
        shuttle.gh_installation_repo.id = repo_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn rename_gh_installation_repo(
        &self,
        installation_id: i64,
        repo_id: i64,
        new_name: &str,
    ) -> Result<()> {
        query(
            "UPDATE gh_installation_repos SET name = $1 WHERE installation_id = $2 AND repo_id = $3"
        )
        .bind(new_name)
        .bind(installation_id)
        .bind(repo_id)
        .execute(&self.db)
        .await?
        .assert_rows_affected()?;

        Ok(())
    }

    /// Errors if called with an empty iterator
    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = installation_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_gh_installation_repos(
        &self,
        installation_id: i64,
        repos: impl IntoIterator<Item = i64>,
    ) -> Result<()> {
        // idempotent delete
        QueryBuilder::new("DELETE FROM gh_installation_repos WHERE (installation_id, repo_id) IN ")
            .push_tuples(repos, |mut b, r| {
                b.push_bind(installation_id).push_bind(r);
            })
            .build()
            .execute(&self.db)
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn gh_installation_accounts(
        &self,
        user_id: &UserId,
    ) -> Result<Vec<GithubInstallation>> {
        Ok(query_as(
            "
            SELECT c.installation_id, i.gh_account_id, i.gh_account_name, i.gh_account_type
            FROM gh_connections c
                JOIN gh_installations i ON c.installation_id = i.id
            WHERE c.user_id = $1
            ",
        )
        .bind(user_id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn gh_installation_repos(
        &self,
        user_id: &UserId,
    ) -> Result<Vec<GithubInstallationRepo>> {
        Ok(query_as(
            "
            SELECT c.installation_id, r.repo_id, r.owner, r.name
            FROM gh_connections c
                JOIN gh_installations i ON c.installation_id = i.id
                JOIN gh_installation_repos r ON r.installation_id = i.id
            WHERE c.user_id = $1
            ",
        )
        .bind(user_id.as_ref())
        .fetch_all(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn get_project_gh_repo(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<(GithubInstallationRepo, GithubRepoLink)>> {
        Ok(query("
            SELECT r.installation_id, r.repo_id, r.owner, r.name, rl.project_id, rl.branch
            FROM gh_connections c
                JOIN gh_installations i ON c.installation_id = i.id
                JOIN gh_installation_repos r ON r.installation_id = i.id
                JOIN gh_repo_links rl ON rl.installation_id = r.installation_id AND rl.repo_id = r.repo_id
            WHERE rl.project_id = $1
        ")
        .bind(project_id.as_ref())
        .try_map(|r| Ok(
            (GithubInstallationRepo::from_row(&r)?, GithubRepoLink::from_row(&r)?)
        ))
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.gh_installation.id = installation_id,
        shuttle.gh_installation_repo.id = repo_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn find_project_gh_repo_by_ids(
        &self,
        installation_id: i64,
        repo_id: i64,
    ) -> Result<Option<(GithubInstallationRepo, GithubRepoLink)>> {
        Ok(query("
            SELECT r.installation_id, r.repo_id, r.owner, r.name, rl.project_id, rl.branch
            FROM gh_connections c
                JOIN gh_installations i ON c.installation_id = i.id
                JOIN gh_installation_repos r ON r.installation_id = i.id
                JOIN gh_repo_links rl ON rl.installation_id = r.installation_id AND rl.repo_id = r.repo_id
            WHERE r.installation_id = $1 AND r.repo_id = $2
        ")
        .bind(installation_id)
        .bind(repo_id)
        .try_map(|r| Ok(
            (GithubInstallationRepo::from_row(&r)?, GithubRepoLink::from_row(&r)?)
        ))
        .fetch_optional(&self.db)
        .await?)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.gh_installation.id = installation_id,
        shuttle.gh_installation_repo.id = repo_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_gh_repo(
        &self,
        installation_id: i64,
        repo_id: i64,
        project_id: &ProjectId,
    ) -> Result<()> {
        query(
            "
            INSERT INTO gh_repo_links (installation_id, repo_id, project_id)
            VALUES ($1, $2, $3)
            ",
        )
        .bind(installation_id)
        .bind(repo_id)
        .bind(project_id.as_ref())
        .execute(&self.db)
        .await?
        .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_project_gh_repo(
        &self,
        project_id: &ProjectId,
        assert_rows_affected: bool,
    ) -> Result<()> {
        let q = query("DELETE FROM gh_repo_links WHERE project_id = $1")
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?;
        if assert_rows_affected {
            q.assert_rows_affected()?;
        }

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn set_project_gh_repo_branch(
        &self,
        project_id: &ProjectId,
        branch: &str,
    ) -> Result<()> {
        query("UPDATE gh_repo_links SET branch = $1 WHERE project_id = $2")
            .bind(branch)
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    pub async fn delete_project_gh_repo_branch(&self, project_id: &ProjectId) -> Result<()> {
        query("UPDATE gh_repo_links SET branch = NULL WHERE project_id = $1")
            .bind(project_id.as_ref())
            .execute(&self.db)
            .await?
            .assert_rows_affected()?;

        Ok(())
    }
}
