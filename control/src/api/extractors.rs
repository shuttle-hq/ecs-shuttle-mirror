use std::{collections::HashMap, marker::PhantomData, str::FromStr};

use axum::extract::{FromRef, FromRequestParts, MatchedPath, Path};
use headers::{
    authorization::{Basic, Bearer},
    Authorization, HeaderMapExt,
};
use http::request::Parts;
use shuttle_backends_internal::{headers::XShuttleProjectSecret, key::ApiKey};
use shuttle_common::models::{error::ApiError, user::AccountTier};
use tracing::{error, Span};

use super::{
    error::{InsufficientTier, NotFound, ProjectNotFound},
    ApiState,
};
use crate::{
    constants::users::{
        CONSOLE_SYSTEM_USER_ID, GITHUB_APP_SYSTEM_USER_ID, JANITOR_SYSTEM_USER_ID,
        SYSTEM_USER_ID_PREFIX,
    },
    state::{
        models::{Deployment, Project},
        types::{DeploymentId, ProjectId},
        users::User,
    },
};

/// A flexible wrapper type around both [ApiKey] and platform-issued
/// project secrets that we can implement [FromRequestParts] for.
enum AuthCredential {
    ApiKey(ApiKey),
    ProjectSecret(String),
}

impl AuthCredential {
    /// Extract the [`ApiKey`] from an incoming request, if one was provided
    async fn api_key_from_request_parts<S: Send + Sync>(
        parts: &mut Parts,
        state: &S,
    ) -> Result<ApiKey, ApiError> {
        match Self::from_request_parts(parts, state).await? {
            Self::ApiKey(key) => Ok(key),
            Self::ProjectSecret(_) => Err(ApiError::unauthorized("Expected an API key")),
        }
    }

    /// Extract the project-specific `secret` from an incoming request, if one was provided
    async fn project_secret_from_request_parts<S: Send + Sync>(
        parts: &mut Parts,
        state: &S,
    ) -> Result<String, ApiError> {
        match Self::from_request_parts(parts, state).await? {
            Self::ProjectSecret(secret) => Ok(secret),
            Self::ApiKey(_) => Err(ApiError::unauthorized("Restricted to project secrets")),
        }
    }
}

impl From<ApiKey> for AuthCredential {
    fn from(key: ApiKey) -> Self {
        Self::ApiKey(key)
    }
}

impl From<String> for AuthCredential {
    fn from(secret: String) -> Self {
        ApiKey::parse(&secret)
            .map(Self::ApiKey)
            .unwrap_or_else(|_| Self::ProjectSecret(secret))
    }
}

impl AsRef<str> for AuthCredential {
    fn as_ref(&self) -> &str {
        match self {
            Self::ApiKey(key) => key.as_ref(),
            Self::ProjectSecret(secret) => secret.as_ref(),
        }
    }
}

impl<S> FromRequestParts<S> for AuthCredential
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let s = if let Ok(Some(Authorization(bearer))) =
            parts.headers.typed_try_get::<Authorization<Bearer>>()
        {
            Ok(bearer.token().to_string())
        } else if let Ok(Some(Authorization(value))) =
            parts.headers.typed_try_get::<Authorization<Basic>>()
        {
            Ok(value.password().to_string())
        } else if let Ok(Some(XShuttleProjectSecret(secret))) =
            parts.headers.typed_try_get::<XShuttleProjectSecret>()
        {
            Ok(secret)
        } else {
            #[cfg(feature = "local")]
            tracing::warn!(request = ?parts, "failed to extract auth credential from request");

            Err(ApiError::unauthorized(
                "No authorization credential found in request. Use `shuttle login` to log in.",
            ))
        }?;

        Ok(s.into())
    }
}

async fn project_from_request_parts<State>(
    parts: &mut Parts,
    state: &State,
) -> Result<Project, ApiError>
where
    State: Send + Sync,
    ApiState: FromRef<State> + Send + Sync,
{
    let Path(path_params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
        .await
        .map_err(ApiError::bad_request)?;

    let param = path_params
        .get("project")
        .ok_or_else(|| ApiError::internal("Expected 'project' path parameter in this endpoint"))?;

    let project_id = param.parse::<ProjectId>()?;

    let project = ApiState::from_ref(state)
        .db
        .project_by_id(&project_id)
        .await?
        .ok_or_else(|| ProjectNotFound(param.into()))?;

    Span::current().record("shuttle.project.id", project.id.as_ref());
    Span::current().record("shuttle.project.name", project.name.as_str());

    Ok(project)
}

async fn project_from_secret_and_state<State>(
    secret: String,
    state: &State,
) -> Result<Project, ApiError>
where
    State: Send + Sync,
    ApiState: FromRef<State> + Send + Sync,
{
    let api_state = ApiState::from_ref(state);

    let Some(project) = api_state.db.project_by_secret(&secret).await? else {
        return Err(ApiError::unauthorized("Is the project secret valid?"));
    };

    let span = Span::current();

    span.record("shuttle.project.id", project.id.as_ref());
    span.record("shuttle.project.name", project.name.as_str());
    span.record("shuttle.user.id", project.user_id.as_ref());

    Ok(project)
}

async fn user_from_api_key_and_request_parts<State>(
    key: ApiKey,
    parts: &mut Parts,
    state: &State,
) -> Result<User, ApiError>
where
    State: Send + Sync,
    ApiState: FromRef<State> + Send + Sync,
{
    let api_state = ApiState::from_ref(state);
    let user = api_state.users.get_user_by_key(key).await?;

    if let Some(suspended_at) = user.suspended_at {
        return Err(ApiError::forbidden(format!(
            "Your account was suspended on {}.\n\
            For more information, contact support at support@shuttle.dev",
            suspended_at
        )));
    }

    let span = Span::current();

    span.record("shuttle.user_source", "api_key");
    span.record("shuttle.user.id", user.id.as_ref());
    span.record("shuttle.user.auth0_id", user.auth0_id.as_deref());
    span.record("shuttle.user.tier", user.account_tier.to_string());

    // emit posthog user action event if configured
    if let Some(posthog) = api_state.posthog {
        let user_id = user.id.to_string();
        let method = parts.method.clone();
        let path = parts.extensions.get::<MatchedPath>().cloned();
        // TODO?: Can be refactored to pass a message in a channel to a central posthog event emitter task.
        // Reduces number of tasks spawned, and allows batching events.
        tokio::spawn(async move {
            // POST /projects/{project}/deployments -> "shuttle_post_projects_project_deployments"
            // DELETE /admin/users/:user_id/subscribe/:subscription_id -> "shuttle_delete_admin_users_user_id_subscribe_subscription_id"
            let action = path
                .map(|path| {
                    path.as_str()
                        .replace(['{', '}', ':', '*'], "")
                        .replace('/', "_")
                })
                .unwrap_or("unknown".to_string());
            let event_name = format!("shuttle_{}{}", method.as_str().to_ascii_lowercase(), action);
            let event = async_posthog::Event::new(&event_name, &user_id);

            if let Err(err) = posthog.capture(event).await {
                error!(
                    error = &err as &dyn std::error::Error,
                    "(non-critical) Failed to send event to posthog",
                );
            };
        });
    }

    Ok(user)
}

/// Extract the project via project secret
pub struct ProjectFromSecret(pub Project);

impl<S> FromRequestParts<S> for ProjectFromSecret
where
    S: Send + Sync,
    ApiState: FromRef<S> + Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let secret = AuthCredential::project_secret_from_request_parts(parts, state).await?;

        project_from_secret_and_state(secret, state).await.map(Self)
    }
}

impl<S> FromRequestParts<S> for User
where
    S: Send + Sync,
    ApiState: FromRef<S> + Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let key = AuthCredential::api_key_from_request_parts(parts, state).await?;

        user_from_api_key_and_request_parts(key, parts, state).await
    }
}

/// Extractor guard ensuring calling user is an admin or a specific type of special user.
///
/// Non-unit generic type means that an alternative FromRequestParts is used for a special type of user.
pub struct AdminUser<OrSystemUser = ()> {
    pub _user: User,
    _system_user: PhantomData<OrSystemUser>,
}

impl<S> FromRequestParts<S> for AdminUser<()>
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.is_admin() {
            Ok(Self {
                _user: user,
                _system_user: PhantomData,
            })
        } else {
            Err(ApiError::unauthorized("Restricted to Admins"))
        }
    }
}

/// Endpoints using this are called by the Console backend
pub struct OrConsoleSystemUser;
impl<S> FromRequestParts<S> for AdminUser<OrConsoleSystemUser>
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.is_admin() || user.id.as_ref() == CONSOLE_SYSTEM_USER_ID {
            Ok(Self {
                _user: user,
                _system_user: PhantomData,
            })
        } else {
            Err(ApiError::unauthorized("Restricted to Admins"))
        }
    }
}

/// Endpoints using this are called by the admin janitor job
pub struct OrJanitorSystemUser;
impl<S> FromRequestParts<S> for AdminUser<OrJanitorSystemUser>
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.is_admin() || user.id.as_ref() == JANITOR_SYSTEM_USER_ID {
            Ok(Self {
                _user: user,
                _system_user: PhantomData,
            })
        } else {
            Err(ApiError::unauthorized("Restricted to Admins"))
        }
    }
}

pub struct OrAnySystemUser;
impl<S> FromRequestParts<S> for AdminUser<OrAnySystemUser>
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.is_admin() || user.id.as_ref().starts_with(SYSTEM_USER_ID_PREFIX) {
            Ok(Self {
                _user: user,
                _system_user: PhantomData,
            })
        } else {
            Err(ApiError::unauthorized("Restricted to Admins"))
        }
    }
}

pub struct EmployeeUser {
    pub _user: User,
}

impl<S> FromRequestParts<S> for EmployeeUser
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.is_employee() {
            Ok(Self { _user: user })
        } else {
            Err(ApiError::unauthorized("Restricted to Employees"))
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CredentialType {
    ApiKey,
    ProjectSecret,
}

/// Extractor for a User and Project which also checks that the user has access to it.
/// NOTE: If a project secret is calling, the user is set to the project owner.
#[derive(Clone)]
pub struct UserAndProject {
    /// The calling user, might not be the owner
    pub user: User,
    pub project: Project,
    /// Indicates what type of credential the calling user was resolved by
    pub credential: CredentialType,
    /// The user's relation to the project, used for restricting some actions
    pub is_owner: bool,
    /// The owner of the called project
    pub owner: User,
}

impl<S> FromRequestParts<S> for UserAndProject
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match AuthCredential::from_request_parts(parts, state).await? {
            // If a project secret was supplied, resolve the project's owner
            AuthCredential::ProjectSecret(secret) => {
                let project = project_from_secret_and_state(secret, state).await?;

                let span = Span::current();

                span.record("shuttle.project.id", project.id.as_ref());
                span.record("shuttle.project.name", project.name.as_str());
                span.record("shuttle.user_source", "project_secret");

                let owner = ApiState::from_ref(state)
                    .users
                    .get_user_by_id(&project.user_id)
                    .await?;
                // when a project was found via secret, the user is set to the project owner
                let user = owner.clone();

                span.record("shuttle.user.id", user.id.as_ref());
                span.record("shuttle.user.auth0_id", user.auth0_id.as_deref());
                span.record("shuttle.user.tier", user.account_tier.to_string());

                Ok(Self {
                    user,
                    project,
                    credential: CredentialType::ProjectSecret,
                    // Since the project secret extracts the owner, we count it as the owner here.
                    // The credential type can be checked if this matters.
                    is_owner: true,
                    owner,
                })
            }
            // If an API key was supplied, resolve its associated user, and then determine
            // target project from path parameters
            AuthCredential::ApiKey(key) => {
                let project = project_from_request_parts(parts, state).await?;
                let user = user_from_api_key_and_request_parts(key, parts, state).await?;

                let owner_user_id = &project.user_id;
                let is_owner = *owner_user_id == user.id;
                // This gives the GitHub App user access to all normal UserAndProject endpoints but not AdminUser endpoints,
                // which means it can be a 'basic' user instead of an 'admin'.
                let is_github_deployer = user.id.as_ref() == GITHUB_APP_SYSTEM_USER_ID;

                if user.is_admin()
                    || is_github_deployer
                    || is_owner
                    || ApiState::from_ref(state)
                        .db
                        .is_team_member(owner_user_id, &user.id)
                        .await?
                {
                    let owner = if is_owner {
                        user.clone()
                    } else {
                        ApiState::from_ref(state)
                            .users
                            .get_user_by_id(owner_user_id)
                            .await?
                    };
                    Ok(Self {
                        user,
                        project,
                        credential: CredentialType::ApiKey,
                        is_owner,
                        owner,
                    })
                } else {
                    Err(ApiError::unauthorized(
                        "You do not have permission to access this project",
                    ))
                }
            }
        }
    }
}

pub fn user_is_pro(user: &User) -> Result<(), ApiError> {
    if !user.is_pro() {
        return Err(InsufficientTier(AccountTier::Pro).into());
    }
    Ok(())
}
pub fn user_is_growth(user: &User) -> Result<(), ApiError> {
    if !user.is_growth() {
        return Err(InsufficientTier(AccountTier::Growth).into());
    }
    Ok(())
}

/// Deployment extractor that extends UserAndProject
#[derive(Clone)]
pub struct DeploymentExt {
    pub deployment: Deployment,
    pub user_and_project: UserAndProject,
}

impl<S> FromRequestParts<S> for DeploymentExt
where
    S: Send + Sync,
    ApiState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // extract user and project to ensure permissions for this project
        let user_and_project = UserAndProject::from_request_parts(parts, state).await?;

        // get deployment id from path param
        let Path(path_params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .expect("path params hashmap");
        let param = path_params.get("deployment_id").ok_or_else(|| {
            ApiError::internal("Expected 'deployment_id' path parameter in this endpoint")
        })?;
        let id = DeploymentId::from_str(param)?;

        let api_state: ApiState = ApiState::from_ref(state);

        // get the deployment
        let deployment = api_state
            .db
            .deployment_with_optional_build(&id)
            .await?
            .ok_or(NotFound("deployment"))?;

        // check that this deployment belongs to this project, admins can bypass
        if !user_and_project.user.is_admin()
            && !api_state
                .db
                .check_deployment_project(&id, &user_and_project.project.id)
                .await?
        {
            return Err(ApiError::unauthorized(
                "You do not have permission to access this deployment",
            ));
        }

        Ok(Self {
            deployment,
            user_and_project,
        })
    }
}
