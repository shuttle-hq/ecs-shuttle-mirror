use shuttle_common::models::error::ApiError;
use thiserror::Error;
use tracing::{error, warn};

#[derive(Error, Debug)]
pub enum Error {
    #[error(transparent)]
    SharedPostgres(#[from] crate::provisioner::shared_pg::Error),
    #[error(transparent)]
    AwsRds(#[from] Box<crate::provisioner::aws_rds::Error>),
    #[error(transparent)]
    State(#[from] crate::state::error::Error),
    #[error("Bad request {0}")]
    BadRequest(String),
    #[error(transparent)]
    Api(#[from] ApiError),
}

impl From<Error> for ApiError {
    fn from(err: Error) -> Self {
        match err {
            Error::BadRequest(err)
            | Error::SharedPostgres(crate::provisioner::shared_pg::Error::DbTooLarge(err)) => {
                warn!("{}", err);

                ApiError::bad_request(err)
            }
            Error::SharedPostgres(err) => {
                ApiError::internal_safe("Failed to interact with shared database", err)
            }
            // TODO: improve error message
            Error::AwsRds(err) => {
                ApiError::internal_safe("Failed to interact with AWS RDS API", err)
            }
            Error::State(err) => {
                error!(error = &err as &dyn std::error::Error, "state error");

                err.into()
            }
            Error::Api(err) => err,
        }
    }
}
