use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("failed to create role: {0}")]
    CreateRole(String),
    #[error("failed to update role: {0}")]
    UpdateRole(String),
    #[error("failed to drop role: {0}")]
    DeleteRole(String),
    #[error("failed to create DB: {0}")]
    CreateDb(String),
    #[error("failed to drop DB: {0}")]
    DeleteDb(String),
    #[error("failed to dump DB: {0}")]
    DumpDb(String),
    #[error("{0}")]
    DbTooLarge(String),
    #[error("received invalid pg identifier: {0}")]
    InvalidIdentifier(String),
    #[error("unexpected sqlx error: {0}")]
    UnexpectedSqlx(#[from] sqlx::Error),
}
