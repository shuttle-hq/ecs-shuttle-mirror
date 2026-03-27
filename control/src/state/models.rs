use std::str::FromStr;

use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use shuttle_common::models::{
    deployment::{BuildMeta, DeploymentResponse, DeploymentState},
    error::{ApiError, ErrorContext},
    project::{ComputeTier, ProjectResponse},
    resource::{ResourceResponse, ResourceState, ResourceType},
    team::{TeamInvite as TeamInviteResponse, TeamRole},
};
use sqlx::{
    encode::IsNull,
    postgres::{PgRow, PgTypeInfo},
    types::{
        chrono::{DateTime, Utc},
        Json,
    },
    Database, Decode, Encode, FromRow, Postgres, Row, Type,
};
use utoipa::ToSchema;

pub use crate::orchestrator::events::codebuild::BuildPhaseStatus as BuildStatus;
use crate::{
    constants::{PROJECT_NONCE_LENGTH, SHUTTLINGS_PROJECT_NAME_PREFIX},
    orchestrator::events::ecs::EcsTaskState,
    state::types::{
        BuildId, DeploymentId, DeviceAuthToken, EcsDeploymentId, EventId, InviteId, ProjectId,
        ResourceId, TaskId, UserId,
    },
};

#[derive(Eq, Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeviceAuthSessionChange {
    pub level: String,
    pub operation: String,
    pub record: DeviceAuthRecord,
}

#[derive(Eq, Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeviceAuthRecord {
    pub token: DeviceAuthToken,
    pub user_id: Option<UserId>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// There are 4 ways to uniquely identify projects:
/// 1. name and nonce (subdomain)
/// 2. name and user_id
/// 3. id
/// 4. secret
///
/// The third option is the most stable and should be used to uniquely identify
/// resources associated to a project for most of the cases, but also to ensure
/// data consistency, or for tagging AWS resources.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    pub id: ProjectId,
    /// Project owner (usually the creator)
    pub user_id: UserId,
    /// Unique project name per owner
    pub name: String,
    /// Random nonce that makes a project name unique per platform
    pub nonce: String,
    pub created_at: DateTime<Utc>,
    /// URI to the private ECR repository for this project's runtime images
    pub repo_uri: Option<String>,
    /// Project configuration associated with the type of infrastructure
    pub config: ProjectConfig,
}

#[derive(
    Clone, Debug, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::EnumString,
)]
#[serde(tag = "type")]
pub enum ProjectConfig {
    ALB {
        /// The ECS cluster ARN
        cluster_arn: String,
        /// Compute tier for the project
        compute_tier: ComputeTier,
        /// The number of horizontally scaled instances
        replicas: u8,
        /// The architecture to build this project
        #[serde(default, skip_serializing_if = "Option::is_none")]
        architecture: Option<BuildArchitecture>,
    },
    Pingora {
        /// The ECS cluster ARN
        cluster_arn: String,
        /// Service ID of the project's Cloud Map service
        cloudmap_service_id: Option<String>,
        /// Cloud Map namespace ID for project's Cloud Map service
        cloudmap_namespace_id: Option<String>,
        /// Cloud Map namespace name for project's Cloud Map service
        cloudmap_namespace_name: Option<String>,
        /// Compute tier for the project
        compute_tier: ComputeTier,
        /// The architecture to build this project
        #[serde(default, skip_serializing_if = "Option::is_none")]
        architecture: Option<BuildArchitecture>,
    },
}

impl ProjectConfig {
    pub const DEFAULT_COMPUTE_TIER: ComputeTier = ComputeTier::XS;
    pub const DEFAULT_REPLICAS: u8 = 1;

    pub fn default_alb(cluster_arn: impl Into<String>) -> Self {
        Self::ALB {
            cluster_arn: cluster_arn.into(),
            compute_tier: Self::DEFAULT_COMPUTE_TIER,
            replicas: Self::DEFAULT_REPLICAS,
            architecture: None,
        }
    }
    pub fn default_pingora(cluster_arn: impl Into<String>) -> Self {
        Self::Pingora {
            cluster_arn: cluster_arn.into(),
            cloudmap_service_id: None,
            cloudmap_namespace_id: None,
            cloudmap_namespace_name: None,
            compute_tier: Self::DEFAULT_COMPUTE_TIER,
            architecture: None,
        }
    }

    pub fn cluster_arn(&self) -> &str {
        match self {
            ProjectConfig::ALB { cluster_arn, .. } => cluster_arn,
            ProjectConfig::Pingora { cluster_arn, .. } => cluster_arn,
        }
    }
    pub fn compute_tier(&self) -> &ComputeTier {
        match self {
            ProjectConfig::ALB { compute_tier, .. } => compute_tier,
            ProjectConfig::Pingora { compute_tier, .. } => compute_tier,
        }
    }
    pub fn set_compute_tier(&mut self, new_tier: ComputeTier) {
        match self {
            ProjectConfig::ALB { compute_tier, .. } => {
                *compute_tier = new_tier;
            }
            ProjectConfig::Pingora { compute_tier, .. } => {
                *compute_tier = new_tier;
            }
        }
    }
    pub fn is_alb(&self) -> bool {
        match self {
            ProjectConfig::ALB { .. } => true,
            ProjectConfig::Pingora { .. } => false,
        }
    }
    pub fn replicas(&self) -> u8 {
        match self {
            ProjectConfig::ALB { replicas, .. } => *replicas,
            // A Pingora project can not configure replicas, return default.
            ProjectConfig::Pingora { .. } => 1,
        }
    }
    pub fn set_replicas(&mut self, new_count: u8) -> Result<(), ApiError> {
        match self {
            ProjectConfig::ALB { replicas, .. } => {
                *replicas = new_count;
                Ok(())
            }
            // A Pingora project can not configure replicas, return default.
            ProjectConfig::Pingora { .. } => Err(ApiError::bad_request(
                "cannot configure replicas for pingora project",
            )),
        }
    }
    pub fn architecture(&self) -> Option<BuildArchitecture> {
        match self {
            ProjectConfig::ALB {
                architecture: Some(arch),
                ..
            } => Some(*arch),
            ProjectConfig::Pingora {
                architecture: Some(arch),
                ..
            } => Some(*arch),

            _ => None,
        }
    }
    pub fn set_architecture(&mut self, new_arch: BuildArchitecture) {
        match self {
            ProjectConfig::ALB { architecture, .. } => *architecture = Some(new_arch),
            ProjectConfig::Pingora { architecture, .. } => *architecture = Some(new_arch),
        }
    }
    pub fn cloudmap_service_id(&self) -> Option<String> {
        match self {
            ProjectConfig::ALB { .. } => None,
            ProjectConfig::Pingora {
                cloudmap_service_id,
                ..
            } => cloudmap_service_id.clone(),
        }
    }
}

pub struct ComputeConfig {
    /// CPU in mvCPU
    pub cpu: &'static str,
    /// Memory in megabytes
    pub memory: &'static str,
}

impl From<&ComputeTier> for ComputeConfig {
    fn from(tier: &ComputeTier) -> Self {
        match tier {
            ComputeTier::XS => ComputeConfig {
                cpu: "256",
                memory: "512",
            },
            ComputeTier::S => ComputeConfig {
                cpu: "512",
                memory: "1024",
            },
            ComputeTier::M => ComputeConfig {
                cpu: "1024",
                memory: "2048",
            },
            ComputeTier::L => ComputeConfig {
                cpu: "2048",
                memory: "4096",
            },
            ComputeTier::XL => ComputeConfig {
                cpu: "4096",
                memory: "8192",
            },
            ComputeTier::XXL => ComputeConfig {
                cpu: "8192",
                memory: "16384",
            },
        }
    }
}

impl FromRow<'_, PgRow> for Project {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: ProjectId::from_str(row.try_get("id")?)?,
            user_id: UserId::from_str(row.try_get("user_id")?)?,
            name: row.try_get("name")?,
            nonce: row.try_get("nonce")?,
            created_at: row.try_get("created_at")?,
            repo_uri: row.try_get("repo_uri")?,
            config: row.try_get("config")?,
        })
    }
}

impl Project {
    pub fn into_response(
        &self,
        deployment_state: Option<DeploymentState>,
        uris: Vec<String>,
        repo_link: Option<shuttle_common::models::github::GithubRepoLink>,
        // In project listing, we want to populate the team_id field if the project was accessed via a team relationship.
        // Otherwise, it is a personal project (no team id).
        // This is a temporary solution until projects have an actual team field.
        is_owner: bool,
    ) -> ProjectResponse {
        ProjectResponse {
            id: self.id.to_string(),
            user_id: self.user_id.to_string(),
            team_id: (!is_owner).then(|| self.user_id.to_string()),
            name: self.name.clone(),
            created_at: self.created_at,
            compute_tier: Some(self.config.compute_tier().clone()),
            deployment_state,
            uris,
            repo_link,
        }
    }

    pub fn subdomain_name(&self) -> String {
        format!("{}-{}", self.name, self.nonce)
    }

    pub fn is_shuttlings_project(&self) -> bool {
        self.name.starts_with(SHUTTLINGS_PROJECT_NAME_PREFIX)
    }
}

impl PartialOrd for Project {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Project {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.id.cmp(&other.id)
    }
}

#[derive(Clone)]
pub struct ProjectNonce(String);

impl Default for ProjectNonce {
    fn default() -> Self {
        Self(
            Alphanumeric
                .sample_string(&mut rand::rng(), PROJECT_NONCE_LENGTH)
                .to_lowercase(),
        )
    }
}

impl AsRef<str> for ProjectNonce {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct UpdateProjectConfig {
    pub compute_tier: Option<ComputeTier>,
    pub replicas: Option<u8>,
    pub architecture: Option<BuildArchitecture>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    utoipa::ToSchema,
    strum::Display,
    strum::EnumString,
)]
#[strum(serialize_all = "lowercase")]
#[allow(non_camel_case_types)]
pub enum BuildArchitecture {
    x86_64,
    arm64,
}

impl BuildArchitecture {
    #[cfg(any(feature = "local", feature = "integration-tests"))]
    pub fn host_arch() -> Self {
        if cfg!(target_arch = "x86_64") {
            BuildArchitecture::x86_64
        } else if cfg!(target_arch = "aarch64") {
            BuildArchitecture::arm64
        } else {
            panic!("unsupported arch")
        }
    }
}

/// Deployments are abstractions around an optional CodeBuild build followed by an ECS deployment.
/// The state is a summary of the build state and the task states of the deployment.
/// A deployment can be created in a few different ways:
/// - A normal call to create_deployment endpoint that creates a pending deployment with a build
/// - A normal call to create_deployment endpoint with an image id that skips the build
/// - A call to create_redeployment endpoint with a deployment reference that skips the build
/// - Retroactively in response to an ECS event being received with no Shuttle deployment linked to it
/// - Symbolically as a result of a GitHub-triggered deployment failing to start.
///   The deployment is then created with a Failed state and the error message as the description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Deployment {
    pub id: DeploymentId,
    pub project_id: ProjectId,
    /// The associated ECS deployment id
    pub ecs_deployment_id: Option<EcsDeploymentId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The ECS cluster arn where the deployment will be running in
    pub cluster_arn: Option<String>,
    /// The docker image being deployed
    pub image_tag: Option<String>,
    /// Build associated with this deployment
    pub build: Option<Build>,
    /// The state the deployment was most recently reported to have been in.
    /// Use getter `state()` to get a state with the build status accounted for.
    state: DeploymentState,
    /// References other deployment if this was created via the redeployment endpoint
    pub redeployment_of: Option<DeploymentId>,
    /// Optional additional information about the deployment, such as a maintenance message or error.
    pub description: Option<String>,
    /// Set to a value if not created via the usual user-facing (re)deployment endpoints
    pub created_via: Option<String>,
}

impl Deployment {
    pub fn state(&self) -> DeploymentState {
        // If the EcsState is Pending, then try to match the build state to get a more precise status
        match (&self.state, self.build.as_ref().map(|b| &b.status)) {
            (DeploymentState::Pending, Some(BuildStatus::InProgress)) => DeploymentState::Building,
            (DeploymentState::Pending, Some(BuildStatus::Failed)) => DeploymentState::Failed,
            (state, _) => state.clone(),
        }
    }

    pub fn into_response(&self, uris: Vec<String>) -> DeploymentResponse {
        DeploymentResponse {
            id: self.id.to_string(),
            state: self.state(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            uris,
            build_id: self.build.as_ref().map(|b| b.id.to_string()),
            build_meta: self.build.as_ref().map(|b| b.meta()),
            redeployment_of: self.redeployment_of.as_ref().map(|i| i.to_string()),
            description: self.description.clone(),
        }
    }

    pub const SELECT_DEPL_AND_BUILD_SQL: &str = "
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
            , B.id AS build_id
            , B.project_id AS build_project_id
            , B.code_build_id AS build_code_build_id
            , B.status AS build_status
            , B.created_at AS build_created_at
            , B.git_commit_id AS build_git_commit_id
            , B.git_commit_msg AS build_git_commit_msg
            , B.git_branch_name AS build_git_branch_name
            , B.git_dirty AS build_git_dirty
        FROM deployments AS D
            LEFT JOIN builds AS B
                ON B.id = D.build_id
        ";
}

impl FromRow<'_, PgRow> for Deployment {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: DeploymentId::from_str(row.try_get("id")?)?,
            project_id: ProjectId::from_str(row.try_get("project_id")?)?,
            ecs_deployment_id: row
                .try_get::<Option<&str>, _>("ecs_deployment_id")?
                .and_then(|inner| EcsDeploymentId::from_str(inner).ok()),
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            cluster_arn: row.try_get("cluster_arn")?,
            image_tag: row.try_get("image_tag")?,
            build: None,
            state: DeploymentState::from_str(row.try_get("state")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            redeployment_of: row
                .try_get::<Option<&str>, _>("redeployment_of")?
                .and_then(|inner| DeploymentId::from_str(inner).ok()),
            description: row.try_get("description")?,
            created_via: row.try_get("created_via")?,
        })
    }
}

/// The latest state of a task associated with an ECS deployment.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TaskState {
    /// Internal (not ECS) identifier for each task, `task_ulid`
    pub id: TaskId,
    /// (Functionally), the sequential index of the received event with respect to the task the
    /// event pertains to.
    ///
    /// Per the AWS docs:
    /// > The version field in the detail object of an event
    /// > describes the version of the associated resource.
    /// > Each time a resource changes state, this version
    /// > is incremented.
    pub event_version: u64,

    /// The task's unique identifier
    pub task_arn: String,

    /// The most recent state the task was in in the most recent event
    pub state: EcsTaskState,

    /// The state that ECS has thinks the task *should* be in
    pub desired_state: EcsTaskState,

    /// The ECS-issued identifier for the deployment the task was launched by.
    pub ecs_deployment_id: EcsDeploymentId,

    /// The time the task was started.
    pub started_at: Option<DateTime<Utc>>,

    /// The time the task started stopping.
    pub stopping_at: Option<DateTime<Utc>>,

    /// The time the task was stopped.
    pub stopped_at: Option<DateTime<Utc>>,

    /// The reason the task was stopped.
    pub stopped_reason: Option<String>,

    /// The stop code for the task.
    pub stop_code: Option<String>,

    /// When the record was last updated
    pub updated_at: DateTime<Utc>,

    /// When the record was created
    pub inserted_at: DateTime<Utc>,
}

// To simplify testing, avoid comparing inserted_at, updated_at (both pertain to the db row, not
// the task itself) and the generated id.
#[cfg(any(test, feature = "integration-tests"))]
impl PartialEq for TaskState {
    fn eq(&self, other: &Self) -> bool {
        self.event_version == other.event_version
            && self.task_arn == other.task_arn
            && self.state == other.state
            && self.desired_state == other.desired_state
            && self.ecs_deployment_id == other.ecs_deployment_id
            && self.started_at == other.started_at
            && self.stopping_at == other.stopping_at
            && self.stopped_at == other.stopped_at
            && self.stopped_reason == other.stopped_reason
            && self.stop_code == other.stop_code
    }
}

impl FromRow<'_, PgRow> for TaskState {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: TaskId::from_str(row.try_get("id")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            event_version: row.try_get::<i32, _>("event_version")? as u64,
            task_arn: row.try_get("task_arn")?,
            state: EcsTaskState::from_str(row.try_get("state")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            desired_state: EcsTaskState::from_str(row.try_get("desired_state")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            ecs_deployment_id: EcsDeploymentId::from_str(row.try_get("ecs_deployment_id")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            started_at: row.try_get::<Option<DateTime<Utc>>, _>("started_at")?,
            stopping_at: row.try_get::<Option<DateTime<Utc>>, _>("stopping_at")?,
            stopped_at: row.try_get::<Option<DateTime<Utc>>, _>("stopped_at")?,
            stopped_reason: row.try_get("stopped_reason")?,
            stop_code: row.try_get("stop_code")?,
            updated_at: row.try_get("updated_at")?,
            inserted_at: row.try_get("inserted_at")?,
        })
    }
}

#[derive(Deserialize, Debug, Serialize)]
pub struct EcsEventRecord {
    pub id: EventId,
    /// The event type of the stored record. This needs to be extracted from the raw_event when
    /// querying the events table.
    pub event_type: Option<String>,
    pub raw_event: sqlx::types::Json<serde_json::Value>,
    pub inserted_at: DateTime<Utc>,
}

impl FromRow<'_, PgRow> for EcsEventRecord {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: EventId::from_str(row.try_get("id")?)?,
            event_type: row.try_get("event_type")?,
            raw_event: row.try_get::<sqlx::types::Json<serde_json::Value>, _>("raw_event")?,
            inserted_at: row.try_get("inserted_at")?,
        })
    }
}

#[derive(Clone, Deserialize, Debug, Serialize, PartialEq, Eq, Default)]
pub struct TaskCounts {
    pub launched_tasks: i64,
    pub running_tasks: i64,
    pub in_progress_tasks: i64,
    pub pending_tasks: i64,
    pub stopping_tasks: i64,
    pub stopped_tasks: i64,
}

impl From<&[TaskState]> for TaskCounts {
    fn from(value: &[TaskState]) -> Self {
        let mut counts = Self::default();

        for task in value {
            match task.state {
                EcsTaskState::Pending => counts.pending_tasks += 1,
                EcsTaskState::Running => counts.running_tasks += 1,
                EcsTaskState::Stopped => counts.stopped_tasks += 1,
                EcsTaskState::Deactivating
                | EcsTaskState::Deprovisioning
                | EcsTaskState::Stopping => counts.stopping_tasks += 1,
                EcsTaskState::Provisioning | EcsTaskState::Activating => {
                    counts.in_progress_tasks += 1
                }
            }
        }

        counts
    }
}

impl From<&TaskCounts> for DeploymentState {
    fn from(counts: &TaskCounts) -> Self {
        if counts.pending_tasks > 0 || counts.in_progress_tasks > 0 {
            DeploymentState::InProgress
        // TODO: should stopping be checked before running?
        } else if counts.running_tasks > 0 {
            DeploymentState::Running
        } else if counts.stopping_tasks > 0 {
            DeploymentState::Stopping
        } else {
            DeploymentState::Stopped
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resource {
    pub id: ResourceId,
    pub project_id: ProjectId,
    pub r#type: ResourceTypeWrapper,
    /// The resource output as bytes. For example, for shared postgres this will be
    /// [DatabaseInfo][shuttle_common::DatabaseInfo].
    pub data: Vec<u8>,
    /// Additional config passed in by the user in their resource attributes, for example a custom
    /// database name for the AWS RDS resource.
    pub config: Vec<u8>,
    pub state: ResourceState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TryFrom<Resource> for ResourceResponse {
    type Error = ApiError;

    fn try_from(resource: Resource) -> Result<Self, Self::Error> {
        let ResourceTypeWrapper::Known(r#type) = resource.r#type else {
            return Err(Self::Error::internal("unknown resource type"));
        };

        let response = Self {
            r#type: r#type.clone(),
            state: resource.state,
            config: serde_json::from_slice(&resource.config).with_context_internal_error(|| {
                format!("{type} resource config should be valid JSON")
            })?,
            output: serde_json::from_slice(&resource.data).with_context_internal_error(|| {
                format!("{type} resource data should be valid JSON")
            })?,
        };

        Ok(response)
    }
}

pub struct RecordRequest {
    pub id: ResourceId,
    pub r#type: ResourceType,
    pub data: Vec<u8>,
    pub config: Vec<u8>,
    pub state: ResourceState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourceTypeWrapper {
    Known(ResourceType),
    Unknown(String),
}

impl AsRef<str> for ResourceTypeWrapper {
    fn as_ref(&self) -> &str {
        match self {
            Self::Known(r#type) => r#type.as_ref(),
            Self::Unknown(s) => s.as_ref(),
        }
    }
}
impl FromStr for ResourceTypeWrapper {
    type Err = std::convert::Infallible;

    fn from_str(string: &str) -> Result<Self, Self::Err> {
        match ResourceType::from_str(string).map(Self::Known) {
            Ok(value) => Ok(value),
            Err(_) => Ok(Self::Unknown(string.to_string())),
        }
    }
}

impl FromRow<'_, PgRow> for Resource {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: ResourceId::from_str(row.try_get("id")?)?,
            project_id: ProjectId::from_str(row.try_get("project_id")?)?,
            r#type: ResourceTypeWrapper::from_str(row.try_get("type")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            data: row.try_get("data")?,
            config: row.try_get("config")?,
            state: ResourceState::from_str(row.try_get("state")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Build {
    pub id: BuildId,
    pub project_id: Option<ProjectId>,
    pub code_build_id: Option<String>,
    pub status: BuildStatus,
    pub created_at: DateTime<Utc>,
    pub git_commit_id: Option<String>,
    pub git_commit_msg: Option<String>,
    pub git_branch_name: Option<String>,
    pub git_dirty: Option<bool>,
}

impl FromRow<'_, PgRow> for Build {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: BuildId::from_str(row.try_get("id")?)?,
            project_id: row
                .try_get::<Option<&str>, _>("project_id")?
                .and_then(|s| ProjectId::from_str(s).ok()),
            code_build_id: row.try_get("code_build_id")?,
            status: BuildStatus::from_str(row.try_get("status")?)
                .map_err(|err| sqlx::Error::Decode(Box::new(err)))?,
            created_at: row.try_get("created_at")?,
            git_commit_id: row.try_get("git_commit_id")?,
            git_commit_msg: row.try_get("git_commit_msg")?,
            git_branch_name: row.try_get("git_branch_name")?,
            git_dirty: row.try_get("git_dirty")?,
        })
    }
}

impl Build {
    pub(crate) fn from_row_prefixed(row: &PgRow, prefix: &str) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: BuildId::from_str(row.try_get(format!("{prefix}_id").as_str())?)?,
            project_id: row
                .try_get::<Option<&str>, _>(format!("{prefix}_project_id").as_str())?
                .and_then(|s| ProjectId::from_str(s).ok()),
            code_build_id: row.try_get(format!("{prefix}_code_build_id").as_str())?,
            status: row
                .try_get(format!("{prefix}_status").as_str())
                .and_then(|status| {
                    BuildStatus::from_str(status).map_err(|err| sqlx::Error::Decode(Box::new(err)))
                })?,
            created_at: row.try_get(format!("{prefix}_created_at").as_str())?,
            git_commit_id: row.try_get(format!("{prefix}_git_commit_id").as_str())?,
            git_commit_msg: row.try_get(format!("{prefix}_git_commit_msg").as_str())?,
            git_branch_name: row.try_get(format!("{prefix}_git_branch_name").as_str())?,
            git_dirty: row.try_get(format!("{prefix}_git_dirty").as_str())?,
        })
    }
    fn meta(&self) -> BuildMeta {
        BuildMeta {
            git_commit_id: self.git_commit_id.clone(),
            git_commit_msg: self.git_commit_msg.clone(),
            git_branch: self.git_branch_name.clone(),
            git_dirty: self.git_dirty,
        }
    }
}

pub struct TeamInvite {
    pub id: InviteId,
    pub team_id: UserId,
    pub email_anon: String,
    pub email_hash: Vec<u8>,
    pub expires_at: DateTime<Utc>,
}

impl FromRow<'_, PgRow> for TeamInvite {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: InviteId::from_str(row.try_get("id")?)?,
            team_id: UserId::from_str(row.try_get("team_id")?)?,
            email_anon: row.try_get("email_anon")?,
            email_hash: row.try_get("email_hash")?,
            expires_at: row.try_get("expires_at")?,
        })
    }
}

impl TeamInvite {
    pub fn into_response(&self) -> TeamInviteResponse {
        TeamInviteResponse {
            id: self.id.to_string(),
            email: self.email_anon.clone(),
            role: TeamRole::Admin,
            expires_at: self.expires_at,
        }
    }
}

impl<'r> Decode<'r, Postgres> for ProjectConfig {
    fn decode(
        value: <Postgres as Database>::ValueRef<'r>,
    ) -> Result<Self, Box<dyn std::error::Error + 'static + Send + Sync>> {
        let json: Json<ProjectConfig> = Decode::<Postgres>::decode(value)?;
        Ok(json.0)
    }
}

impl Type<Postgres> for ProjectConfig {
    fn type_info() -> PgTypeInfo {
        <Json<Self> as Type<Postgres>>::type_info()
    }
}

impl<'q> Encode<'q, Postgres> for ProjectConfig {
    fn encode_by_ref(
        &self,
        buf: &mut <Postgres as Database>::ArgumentBuffer<'q>,
    ) -> Result<IsNull, Box<dyn std::error::Error + 'static + Send + Sync>> {
        let json = Json(self.clone());
        <Json<ProjectConfig> as Encode<Postgres>>::encode_by_ref(&json, buf)
    }
}

#[derive(sqlx::FromRow)]
pub struct GithubInstallation {
    installation_id: i64,
    gh_account_id: i64,
    gh_account_name: String,
    gh_account_type: String,
}

impl GithubInstallation {
    pub fn into_response(self) -> shuttle_common::models::github::GithubInstallation {
        shuttle_common::models::github::GithubInstallation {
            installation_id: self.installation_id as u32,
            gh_account_id: self.gh_account_id as u32,
            gh_account_name: self.gh_account_name,
            gh_account_type: self.gh_account_type,
        }
    }
}

#[derive(sqlx::FromRow)]
pub struct GithubInstallationRepo {
    pub installation_id: i64,
    pub repo_id: i64,
    pub owner: String,
    pub name: String,
}

impl GithubInstallationRepo {
    pub fn into_response(self) -> shuttle_common::models::github::GithubInstallationRepo {
        shuttle_common::models::github::GithubInstallationRepo {
            installation_id: self.installation_id as u32,
            repo_id: self.repo_id as u32,
            owner: self.owner,
            name: self.name,
        }
    }
}

pub struct GithubRepoLink {
    // installation_id: i64,
    // repo_id: i64,
    pub project_id: ProjectId,
    pub branch: Option<String>,
}

impl FromRow<'_, PgRow> for GithubRepoLink {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            // installation_id: row.try_get("installation_id")?,
            // repo_id: row.try_get("repo_id")?,
            project_id: ProjectId::from_str(row.try_get("project_id")?)?,
            branch: row.try_get("branch")?,
        })
    }
}

impl GithubRepoLink {
    pub fn into_response(
        self,
        repo: GithubInstallationRepo,
    ) -> shuttle_common::models::github::GithubRepoLink {
        shuttle_common::models::github::GithubRepoLink {
            project_id: self.project_id.to_string(),
            repo: repo.into_response(),
            branch: self.branch,
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use shuttle_common::models::deployment::DeploymentState;

    use crate::state::models::TaskCounts;

    #[rstest]
    #[case::completed_depl_running_and_stopped_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 1,
            in_progress_tasks: 0,
            pending_tasks: 0,
            stopping_tasks: 0,
            stopped_tasks: 1

        }, DeploymentState::Running
    )]
    #[case::completed_depl_stopped_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 0,
            in_progress_tasks: 0,
            pending_tasks: 0,
            stopping_tasks: 0,
            stopped_tasks: 2

        }, DeploymentState::Stopped
    )]
    #[case::in_progress_depl_running_and_in_progress_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 1,
            in_progress_tasks: 1,
            pending_tasks: 0,
            stopping_tasks: 0,
            stopped_tasks: 0

        }, DeploymentState::InProgress
    )]
    #[case::in_progress_depl_running_and_pending_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 1,
            in_progress_tasks: 0,
            pending_tasks: 1,
            stopping_tasks: 0,
            stopped_tasks: 0

        }, DeploymentState::InProgress
    )]
    #[case::completed_depl_running_and_pending_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 1,
            in_progress_tasks: 0,
            pending_tasks: 1,
            stopping_tasks: 0,
            stopped_tasks: 0

        }, DeploymentState::InProgress
    )]
    // This would happen for ECS maintenance, no new deployment but a task is replaced. Or if a task
    // fails due to e.g. OOM and is restarted.
    #[case::completed_depl_running_and_stopping_tasks(
        TaskCounts{
            launched_tasks: 2,
            running_tasks: 1,
            in_progress_tasks: 0,
            pending_tasks: 0,
            stopping_tasks: 1,
            stopped_tasks: 0
        },
        DeploymentState::Running
    )]
    // This would happen for a `shuttle deployment stop`.
    #[case::completed_depl_stopping_tasks(
        TaskCounts{
            launched_tasks: 1,
            running_tasks: 0,
            in_progress_tasks: 0,
            pending_tasks: 0,
            stopping_tasks: 1,
            stopped_tasks: 0
        },
        DeploymentState::Stopping
    )]
    fn determine_deployment_state_from_tasks(
        #[case] task_counts: TaskCounts,
        #[case] expected: DeploymentState,
    ) {
        let state = DeploymentState::from(&task_counts);
        assert_eq!(state, expected);
    }
}
