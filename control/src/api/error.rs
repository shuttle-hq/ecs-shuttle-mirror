use http::StatusCode;
use shuttle_common::models::{error::ApiError, user::AccountTier};
use thiserror::Error;
use tracing::error;

use crate::{
    acme::AcmeClientError,
    state::{types::InvalidId, users::UserMgrError},
};

// Note: The string "Invalid project name" is used by cargo-shuttle to determine what type of error was returned.
// Changing it is breaking.
#[derive(Debug, Clone, PartialEq, Error)]
#[error(
    "\
Invalid project name. Project names must:
  1. only contain lowercase letters, numbers, or dashes `-`,
  2. be between 1 and 32 characters long,
  3. not start or end with a dash,
  4. not contain profanity."
)]
pub struct InvalidProjectName;
impl From<InvalidProjectName> for ApiError {
    fn from(err: InvalidProjectName) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("Invalid project rename. Create a new project with the desired name.")]
pub struct InvalidProjectRename;
impl From<InvalidProjectRename> for ApiError {
    fn from(err: InvalidProjectRename) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("Project '{0}' not found. Make sure you are the owner of this project. Run the `project create` command to create a new project.")]
pub struct ProjectNotFound(pub String);
impl From<ProjectNotFound> for ApiError {
    fn from(err: ProjectNotFound) -> Self {
        Self::not_found(err)
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
#[error("Image requested for deployment not found. Make a new deployment.")]
pub struct ImageNotFound;
impl From<ImageNotFound> for ApiError {
    fn from(err: ImageNotFound) -> Self {
        Self::forbidden(err)
    }
}

#[derive(Debug, Error)]
#[error("Too many deployments in progress.")]
pub struct TooManyActiveDeployments;
impl From<TooManyActiveDeployments> for ApiError {
    fn from(err: TooManyActiveDeployments) -> Self {
        Self::new(err, StatusCode::TOO_MANY_REQUESTS)
    }
}

impl From<UserMgrError> for ApiError {
    fn from(err: UserMgrError) -> Self {
        match err {
            UserMgrError::UserNotFound => Self::not_found(err),
            UserMgrError::UnauthorizedUserNotFound => Self::unauthorized(err),
            UserMgrError::MissingEmailAddress => Self::internal(err.to_string()),
            UserMgrError::State(err) => {
                error!(error = &err as &dyn std::error::Error, "state error");

                err.into()
            }
            UserMgrError::Stripe(_) => {
                ApiError::internal_safe("Failed to interact with Stripe API", err)
            }
            UserMgrError::Auth0(_) => {
                ApiError::internal_safe("Failed to interact with Auth0 API", err)
            }
            UserMgrError::Sendgrid(_) => {
                ApiError::internal_safe("Failed to interact with Sendgrid API", err)
            }
            UserMgrError::Json(_) => ApiError::internal_safe("JSON error", err),
            UserMgrError::Sqs(_) => ApiError::internal_safe("Failed to interact with SQS API", err),
            UserMgrError::Internal(e) => e.into(),
        }
    }
}

impl From<AcmeClientError> for ApiError {
    fn from(err: AcmeClientError) -> Self {
        if err.is_internal() {
            ApiError::internal_safe("Failed to perform ACME action", err)
        } else {
            ApiError::bad_request(err)
        }
    }
}

#[derive(Debug, Error)]
#[error("Outdated version of {what} in {where}. Expected {minimum} or higher, found {actual}.")]
pub struct OutdatedVersion<'a> {
    pub what: &'a str,
    pub r#where: &'a str,
    pub minimum: &'a str,
    pub actual: &'a str,
}
impl From<OutdatedVersion<'_>> for ApiError {
    fn from(err: OutdatedVersion) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("This feature is available on the {0} tier and above: https://www.shuttle.dev/pricing")]
pub struct InsufficientTier(pub AccountTier);
impl From<InsufficientTier> for ApiError {
    fn from(err: InsufficientTier) -> Self {
        Self::unauthorized(err)
    }
}

#[derive(Debug, Error)]
#[error("Insufficient permissions: {0}")]
pub struct PermissionError(pub String);
impl From<PermissionError> for ApiError {
    fn from(err: PermissionError) -> Self {
        Self::unauthorized(err)
    }
}

#[derive(Debug, Error)]
#[error("Expired: {0}")]
pub struct Expired<'a>(pub &'a str);
impl From<Expired<'static>> for ApiError {
    fn from(err: Expired) -> Self {
        Self::unauthorized(err)
    }
}

impl From<InvalidId> for ApiError {
    fn from(err: InvalidId) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("Requested {0} not found")]
pub struct NotFound<'a>(pub &'a str);
impl From<NotFound<'static>> for ApiError {
    fn from(err: NotFound) -> Self {
        Self::not_found(err)
    }
}
impl Default for NotFound<'static> {
    fn default() -> Self {
        Self("resource")
    }
}

#[derive(Debug, Error)]
#[error("Requested {0} already exists")]
pub struct Exists<'a>(pub &'a str);
impl From<Exists<'static>> for ApiError {
    fn from(err: Exists) -> Self {
        Self::bad_request(err)
    }
}
impl Default for Exists<'static> {
    fn default() -> Self {
        Self("resource")
    }
}

#[derive(Debug, Error)]
#[error("Missing required field(s) in request")]
pub struct MissingField;
impl From<MissingField> for ApiError {
    fn from(err: MissingField) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("Invalid {0}")]
pub struct Invalid(pub String);
impl From<Invalid> for ApiError {
    fn from(err: Invalid) -> Self {
        Self::bad_request(err)
    }
}

#[derive(Debug, Error)]
#[error("Internal error: {0}")]
pub struct Internal<'a>(pub &'a str);
impl From<Internal<'static>> for ApiError {
    fn from(err: Internal<'static>) -> Self {
        Self::internal(err.0)
    }
}
