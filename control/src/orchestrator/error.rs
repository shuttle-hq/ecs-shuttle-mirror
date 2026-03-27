use shuttle_common::models::error::ApiError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[cfg(feature = "local")]
    #[error(transparent)]
    Ec2(#[from] aws_sdk_ec2::Error),

    #[error(transparent)]
    Ecs(#[from] aws_sdk_ecs::Error),

    #[error(transparent)]
    Elb(#[from] aws_sdk_elasticloadbalancingv2::Error),

    #[error(transparent)]
    Acm(#[from] aws_sdk_acm::Error),

    #[error(transparent)]
    ServiceDiscovery(#[from] aws_sdk_servicediscovery::Error),

    #[error(transparent)]
    SSM(#[from] aws_sdk_ssm::Error),

    #[error(transparent)]
    Sqs(#[from] aws_sdk_sqs::Error),

    #[error(transparent)]
    Codebuild(#[from] aws_sdk_codebuild::error::BuildError),

    #[error("State error: {0}")]
    State(#[from] crate::state::error::Error),

    #[error(transparent)]
    Api(#[from] ApiError),

    #[error("Missing service discovery set up")]
    MissingServiceDiscovery,

    #[error("Orchestrator error: {0}")]
    Internal(String),

    #[error("Missing SSM parameter: {0:?}")]
    MissingSSMParameter(Vec<(Option<String>, Option<String>)>),
}

// Can't use From type, because we would need to define From<E> where E should be both
// Into<aws_sdk_ecs::Error> and Into<aws_sdk_servicediscovery::Error>, and this isn't possible.
impl Error {
    #[cfg(feature = "local")]
    pub fn from_ec2(err: impl Into<aws_sdk_ec2::Error>) -> Self {
        Self::Ec2(err.into())
    }
    pub fn from_ecs(err: impl Into<aws_sdk_ecs::Error>) -> Self {
        Self::Ecs(err.into())
    }
    pub fn from_elb(err: impl Into<aws_sdk_elasticloadbalancingv2::Error>) -> Self {
        Self::Elb(err.into())
    }
    pub fn from_acm(err: impl Into<aws_sdk_acm::Error>) -> Self {
        Self::Acm(err.into())
    }
    pub fn from_service_discovery(err: impl Into<aws_sdk_servicediscovery::Error>) -> Self {
        Self::ServiceDiscovery(err.into())
    }
    pub fn from_sqs(err: impl Into<aws_sdk_sqs::Error>) -> Self {
        Self::Sqs(err.into())
    }
    pub fn from_ssm(err: impl Into<aws_sdk_ssm::Error>) -> Self {
        Self::SSM(err.into())
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            #[cfg(feature = "local")]
            Error::Ec2(error) => {
                ApiError::internal_safe("Failed to interact with ec2 for your project.", error)
            }
            Error::Ecs(error) => ApiError::internal_safe(
                "Failed to interact with the service for your project.",
                error,
            ),
            Error::Elb(error) => ApiError::internal_safe(
                "Failed to interact with the load balancer for your project.",
                error,
            ),
            Error::Acm(error) => ApiError::internal_safe(
                "Failed to interact with the certificate manager for your project.",
                error,
            ),
            Error::ServiceDiscovery(error) => ApiError::internal_safe(
                "Failed to interact with service discovery for your project",
                error,
            ),
            Error::SSM(error) => ApiError::internal_safe(
                "Failed to interact with the AWS Parameter store for your project",
                error,
            ),
            Error::Codebuild(error) => ApiError::internal_safe(
                "Failed to interact with AWS Codebuild for your project",
                error,
            ),
            Error::Sqs(error) => ApiError::internal_safe(
                "Failed to interact with an AWS SQS queue for your project",
                error,
            ),
            Error::State(error) => {
                ApiError::internal_safe("Failed to interact with database", error)
            }
            Error::Api(err) => err,
            error @ Error::MissingServiceDiscovery => ApiError::internal_safe(
                "Failed to find service discovery setup for your project.",
                error,
            ),
            error @ Error::MissingSSMParameter(_) => ApiError::internal_safe(
                "Failed to find AWS Parameter store setup for your project.",
                error,
            ),
            Error::Internal(error) => ApiError::internal(&error),
        }
    }
}
