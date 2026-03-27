pub use shuttle_common::models::error::ApiError;
use sqlx::postgres::PgQueryResult;
use thiserror::Error;

use crate::api::error::NotFound;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl From<Error> for ApiError {
    fn from(err: Error) -> Self {
        match err {
            Error::Db(err) => ApiError::internal_safe("Failed to interact with database", err),
            Error::Api(err) => err,
            Error::Json(err) => ApiError::internal_safe(
                "Failed to interact with database: Failed to encode/decode JSON:",
                err,
            ),
        }
    }
}

pub trait AssertRowsAffected {
    /// Error if 0 rows were affected, otherwise return the number of rows
    fn assert_rows_affected(&self) -> Result<u64>;
}

impl AssertRowsAffected for PgQueryResult {
    fn assert_rows_affected(&self) -> Result<u64> {
        let rows = self.rows_affected();
        if rows == 0 {
            return Err(Error::Api(NotFound::default().into()));
        }
        Ok(rows)
    }
}
