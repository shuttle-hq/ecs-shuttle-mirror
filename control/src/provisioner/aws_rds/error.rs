use aws_sdk_rds::{
    error::SdkError,
    operation::{
        create_db_instance::CreateDBInstanceError, delete_db_instance::DeleteDBInstanceError,
        describe_db_instances::DescribeDBInstancesError,
    },
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("failed to create RDS instance: {0}")]
    CreateRDSInstance(#[from] SdkError<CreateDBInstanceError>),
    #[error("failed to get description of RDS instance: {0}")]
    DescribeRDSInstance(#[from] SdkError<DescribeDBInstancesError>),
    #[error("failed to delete RDS instance: {0}")]
    DeleteRDSInstance(#[from] SdkError<DeleteDBInstanceError>),
    #[error["unexpected error: {0}"]]
    Unexpected(String),
}
