use std::str::FromStr;

use rand::distr::{Alphanumeric, SampleString};
use rustrict::{Censor, Type};
use serde::{de::Error as DeError, Deserialize, Deserializer, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

use super::error::Error;
use crate::{api::error::InvalidProjectName, constants::DEVICE_AUTH_TOKEN_LENGTH};

macro_rules! impl_new_default {
    ($t:ty, $prefix:expr) => {
        impl $t {
            pub fn new() -> Self {
                Self(format!("{}{}", $prefix, ::ulid::Ulid::new()))
            }
        }
        impl Default for $t {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

macro_rules! impl_as_ref {
    ($t:ty) => {
        impl AsRef<str> for $t {
            fn as_ref(&self) -> &str {
                self.0.as_str()
            }
        }
    };
}

macro_rules! impl_prefix_check {
    ($t:ty, $prefix:expr) => {
        impl $t {
            pub const PREFIX: &'static str = $prefix;

            pub fn is_prefixed(s: &str) -> bool {
                s.starts_with(Self::PREFIX)
            }
            pub fn strip_prefix(s: &str) -> Option<&str> {
                s.strip_prefix(Self::PREFIX)
            }
        }
    };
}

#[derive(Debug, Error)]
#[cfg_attr(any(test, feature = "integration-tests"), derive(Default))]
#[error("Failed to parse '{0}' as a {1}")]
pub struct InvalidId(String, String);

impl From<InvalidId> for sqlx::Error {
    fn from(e: InvalidId) -> Self {
        sqlx::Error::Decode(Box::new(e))
    }
}

/// Implement from_str that checks:
///
/// - is prefixed
/// - suffix is not empty
/// - suffix is ASCII alphanumeric
macro_rules! impl_from_str_prefixed {
    ($t:ty, $e:expr) => {
        impl std::str::FromStr for $t {
            type Err = InvalidId;
            fn from_str(value: &str) -> Result<$t, Self::Err> {
                let Some(suffix) = <$t>::strip_prefix(value) else {
                    return Err(InvalidId(value.to_string(), stringify!($e).to_string()));
                };
                if suffix.is_empty() || !suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return Err(InvalidId(value.to_string(), stringify!($e).to_string()));
                }

                Ok($e(value.to_string()))
            }
        }
    };
}

macro_rules! impl_display {
    ($t:ty) => {
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

pub const USER_ID_PREFIX: &str = "user_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^user_[A-Z0-9]{26}$")]
pub struct UserId(String);
impl_new_default!(UserId, USER_ID_PREFIX);
impl_prefix_check!(UserId, USER_ID_PREFIX);
impl_as_ref!(UserId);
impl_from_str_prefixed!(UserId, UserId);
impl_display!(UserId);

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(format = "password", pattern = "^[a-zA-Z0-9]{16}$")]
pub struct DeviceAuthToken(String);
impl_as_ref!(DeviceAuthToken);
impl_display!(DeviceAuthToken);

impl DeviceAuthToken {
    pub(crate) fn new() -> Self {
        Self(Alphanumeric.sample_string(&mut rand::rng(), DEVICE_AUTH_TOKEN_LENGTH))
    }
}

impl Default for DeviceAuthToken {
    fn default() -> Self {
        Self::new()
    }
}

impl<Token: Into<String>> From<Token> for DeviceAuthToken {
    fn from(value: Token) -> Self {
        Self(value.into())
    }
}

pub const DEPLOYMENT_ID_PREFIX: &str = "depl_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^depl_[A-Z0-9]{26}$")]
pub struct DeploymentId(String);
impl_new_default!(DeploymentId, DEPLOYMENT_ID_PREFIX);
impl_prefix_check!(DeploymentId, DEPLOYMENT_ID_PREFIX);
impl_as_ref!(DeploymentId);
impl_from_str_prefixed!(DeploymentId, DeploymentId);
impl_display!(DeploymentId);

pub const PROJECT_ID_PREFIX: &str = "proj_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema, Hash)]
#[schema(pattern = "^proj_[A-Z0-9]{26}$")]
pub struct ProjectId(String);
impl_new_default!(ProjectId, PROJECT_ID_PREFIX);
impl_prefix_check!(ProjectId, PROJECT_ID_PREFIX);
impl_as_ref!(ProjectId);
impl_from_str_prefixed!(ProjectId, ProjectId);
impl_display!(ProjectId);

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EcsDeploymentId(String);
impl_as_ref!(EcsDeploymentId);
impl_display!(EcsDeploymentId);
impl_prefix_check!(EcsDeploymentId, "ecs-svc/");

impl FromStr for EcsDeploymentId {
    type Err = Error;
    fn from_str(value: &str) -> Result<EcsDeploymentId, Self::Err> {
        Ok(EcsDeploymentId(value.to_string()))
    }
}

pub const BUILD_ID_PREFIX: &str = "bld_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^bld_[A-Z0-9]{26}$")]
pub struct BuildId(String);
impl_new_default!(BuildId, BUILD_ID_PREFIX);
impl_prefix_check!(BuildId, BUILD_ID_PREFIX);
impl_as_ref!(BuildId);
impl_from_str_prefixed!(BuildId, BuildId);
impl_display!(BuildId);

pub const TASK_ID_PREFIX: &str = "task_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskId(String);
impl_new_default!(TaskId, TASK_ID_PREFIX);
impl_prefix_check!(TaskId, TASK_ID_PREFIX);
impl_as_ref!(TaskId);
impl_from_str_prefixed!(TaskId, TaskId);
impl_display!(TaskId);

pub const TEAM_ID_PREFIX: &str = "team_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^team_[A-Z0-9]{26}$")]
pub struct TeamId(String);
impl_new_default!(TeamId, TEAM_ID_PREFIX);
impl_prefix_check!(TeamId, TEAM_ID_PREFIX);
impl_as_ref!(TeamId);
impl_from_str_prefixed!(TeamId, TeamId);
impl_display!(TeamId);

pub const CERT_ID_PREFIX: &str = "cert_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^cert_[A-Z0-9]{26}$")]
pub struct CertId(String);
impl_new_default!(CertId, CERT_ID_PREFIX);
impl_prefix_check!(CertId, CERT_ID_PREFIX);
impl_as_ref!(CertId);
impl_from_str_prefixed!(CertId, CertId);
impl_display!(CertId);

pub const RESOURCE_ID_PREFIX: &str = "res_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^res_[A-Z0-9]{26}$")]
pub struct ResourceId(String);
impl_new_default!(ResourceId, RESOURCE_ID_PREFIX);
impl_prefix_check!(ResourceId, RESOURCE_ID_PREFIX);
impl_as_ref!(ResourceId);
impl_from_str_prefixed!(ResourceId, ResourceId);
impl_display!(ResourceId);

pub const EVENT_ID_PREFIX: &str = "event_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EventId(String);
impl_new_default!(EventId, EVENT_ID_PREFIX);
impl_prefix_check!(EventId, EVENT_ID_PREFIX);
impl_as_ref!(EventId);
impl_from_str_prefixed!(EventId, EventId);
impl_display!(EventId);

pub const INVITE_ID_PREFIX: &str = "inv_";
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[schema(pattern = "^inv_[A-Z0-9]{26}$")]
pub struct InviteId(String);
impl_new_default!(InviteId, INVITE_ID_PREFIX);
impl_prefix_check!(InviteId, INVITE_ID_PREFIX);
impl_as_ref!(InviteId);
impl_from_str_prefixed!(InviteId, InviteId);
impl_display!(InviteId);

/// Project names must be lowercase, numbers or hyphens,
/// not start or end with hyphens, and max 32 chars so that
/// they are valid subdomains and can be prefixed & suffixed.
///
/// The project nonce adds a suffix of length 5, which means
/// there are (63 - 32 - 5 = 26) char left for other conventions.
#[derive(Clone, Debug)]
pub struct ProjectName(String);
impl_as_ref!(ProjectName);
impl_display!(ProjectName);

impl ProjectName {
    pub fn new(name: &str) -> Result<Self, InvalidProjectName> {
        if Self::is_valid(name) {
            Ok(Self(name.to_owned()))
        } else {
            Err(InvalidProjectName)
        }
    }

    pub fn is_valid(name: &str) -> bool {
        fn is_valid_char(byte: u8) -> bool {
            matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')
        }

        fn is_profanity_free(name: &str) -> bool {
            let (_censored, analysis) = Censor::from_str(name).censor_and_analyze();
            !analysis.is(Type::MODERATE_OR_HIGHER)
        }

        !name.is_empty()
            && name.len() <= 32
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name.bytes().all(is_valid_char)
            && is_profanity_free(name)
    }
}

impl<'de> Deserialize<'de> for ProjectName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(DeError::custom)
    }
}

impl FromStr for ProjectName {
    type Err = InvalidProjectName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ProjectName::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_labels() {
        for name in [
            "50-name",
            "123",
            "kebab-case",
            "lowercase",
            "myassets",
            "dachterrasse",
            "another-valid-project-name",
            "x",
            "12345678901234567890123456789012",
        ] {
            assert!(ProjectName::is_valid(name), "'{name}' should be valid");
        }
    }

    #[test]
    fn invalid_labels() {
        for name in [
            "UPPERCASE",
            "CamelCase",
            "pascalCase",
            "InVaLid",
            "-invalid-name",
            "also-invalid-",
            "asdf@fasd",
            "@asdfl",
            "asd f@",
            ".invalid",
            "invalid.name",
            "invalid.name.",
            "__dunder_like__",
            "__invalid",
            "invalid__",
            "test-condom-condom",
            "s________e",
            "snake_case",
            "123456789012345678901234567890123",
            "",
        ] {
            assert!(!ProjectName::is_valid(name), "'{name}' should be invalid");
        }
    }

    #[test]
    fn ids_from_str() {
        assert!(ProjectId::from_str(ProjectId::new().as_ref()).is_ok());
        assert!(ProjectId::from_str("").is_err());
        assert!(ProjectId::from_str("proj_").is_err());
        assert!(ProjectId::from_str("proj_ööö").is_err());
        assert_eq!(
            ProjectId::from_str("proj_asdf").unwrap(),
            ProjectId("proj_asdf".to_string()),
        );
        assert_eq!(
            ProjectId::from_str("proj_01J9V0YZQ0APB5N9Z8PEFC7VTT").unwrap(),
            ProjectId("proj_01J9V0YZQ0APB5N9Z8PEFC7VTT".to_string()),
        );
        assert_eq!(
            ProjectId::from_str("proj_01j9v0yzq0apb5n9z8pefc7vtt").unwrap(),
            ProjectId("proj_01j9v0yzq0apb5n9z8pefc7vtt".to_string()),
        );
    }
}
