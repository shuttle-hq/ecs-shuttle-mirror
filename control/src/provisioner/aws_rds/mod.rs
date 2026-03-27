use std::time::Duration;

use aws_config::{timeout, BehaviorVersion};
use aws_sdk_rds::{
    types::{DbInstance, Tag},
    Client,
};
use shuttle_common::{models::resource::ResourceType, DatabaseInfo};
use tracing::instrument;

use crate::{
    config::RdsResourceConfig, constants::tags, provisioner::util::generate_random_string,
    state::models::Project,
};

mod error;
pub use self::error::Error;

const AWS_RDS_CLASS: &str = "db.t4g.micro";
const MASTER_USERNAME: &str = "master";

/// A service used to provision and manage AWS RDS instances for users.
#[derive(Clone)]
pub struct AwsRdsService {
    rds_client: aws_sdk_rds::Client,
    rds_subnet_group: String,
    rds_security_group: String,
}

impl AwsRdsService {
    pub async fn new(config: RdsResourceConfig) -> Result<Self, Error> {
        // Default timeout is too long so lowering it
        let timeout_config = timeout::TimeoutConfig::builder()
            .operation_timeout(Duration::from_secs(120))
            .operation_attempt_timeout(Duration::from_secs(120))
            .build();

        let aws_config = aws_config::defaults(BehaviorVersion::v2025_08_07())
            .timeout_config(timeout_config)
            .load()
            .await;

        let rds_client = aws_sdk_rds::Client::new(&aws_config);

        Ok(Self {
            rds_client,
            rds_subnet_group: config.rds_subnet_group,
            rds_security_group: config.rds_security_group,
        })
    }

    /// Request a new AWS RDS instance with default settings set by us, where only the name is
    /// configurable by the user. Return the connection information when the resource is ready.
    /// Note: the AWS API call will take around 3 minutes to complete.
    #[instrument(skip_all, fields(
        shuttle.project.id = project.id.as_ref(),
        shuttle.resource.db_name,
        shuttle.resource.db_engine = %engine,
        shuttle.resource.instance_name,
    ))]
    pub async fn provision_aws_rds(
        &self,
        project: &Project,
        engine: ResourceType,
        db_name: String,
        instance_name: String,
    ) -> Result<DatabaseInfo, Error> {
        let client = &self.rds_client;

        let password = generate_random_string(32);

        tracing::info!(
            shuttle.resource.instance_name = %instance_name,
            shuttle.resource.db_name = %db_name,
            "creating new AWS RDS instance"
        );

        let tags = [
            (tags::USER_PROJECT_RESOURCE, "True"),
            (tags::USER_PROJECT, project.id.as_ref()),
            (tags::OWNER, project.user_id.as_ref()),
        ]
        .into_iter()
        .map(|(k, v)| Tag::builder().key(k).value(v).build())
        .collect();

        client
            .create_db_instance()
            .db_instance_identifier(&instance_name)
            .master_username(MASTER_USERNAME)
            .master_user_password(&password)
            .engine(engine_name(&engine))
            .db_instance_class(AWS_RDS_CLASS)
            .allocated_storage(20)
            .backup_retention_period(0) // Disable backups
            .publicly_accessible(true)
            .db_name(db_name)
            .set_vpc_security_group_ids(Some(vec![self.rds_security_group.clone()]))
            .set_db_subnet_group_name(Some(self.rds_subnet_group.clone()))
            .set_tags(Some(tags))
            .send()
            .await?
            .db_instance
            .expect("to be able to create instance");

        wait_for_instance(client, &instance_name, "creating").await?;

        // Wait for up
        let instance = wait_for_instance(client, &instance_name, "available").await?;

        // If the instance is public, the address can be used to connect to the instance from
        // outside the VPC. Even if it's public, if the instance is called from within the VPC,
        // the address will resolve to a private IP.
        // Note: we currently only support public instances, but we intend to make this
        // configurable.
        let address = instance
            .endpoint
            .expect("instance to have an endpoint")
            .address
            .expect("endpoint to have an address");

        Ok(DatabaseInfo::new(
            engine_name(&engine),
            instance
                .master_username
                .expect("instance to have a username"),
            password,
            instance
                .db_name
                .expect("instance to have a default database"),
            engine_to_port(&engine),
            address,
            Some(instance_name),
        ))
    }

    /// Try to delete the db instance, without saving a snapshot first.
    #[instrument(skip_all, fields(shuttle.resource.instance_name = instance_name))]
    pub async fn delete_aws_rds(&self, instance_name: &str) -> Result<(), Error> {
        let client = &self.rds_client;

        client
            .delete_db_instance()
            .skip_final_snapshot(true)
            .db_instance_identifier(instance_name)
            .send()
            .await?;

        Ok(())
    }
}

/// Poll the instances we create until they reach the desired state.
async fn wait_for_instance(
    client: &Client,
    name: &str,
    desired_state: &str,
) -> Result<DbInstance, Error> {
    tracing::debug!("waiting for {name} to enter {desired_state} state");
    loop {
        // TODO: handle these errors?
        let instance = client
            .describe_db_instances()
            .db_instance_identifier(name)
            .send()
            .await?
            .db_instances
            .expect("aws to return instances")
            .first()
            .expect("to find the instance just created or modified")
            .clone();

        let status = instance
            .db_instance_status
            .as_ref()
            .expect("instance to have a status")
            .clone();

        if status == desired_state {
            return Ok(instance);
        }

        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn engine_to_port(engine: &ResourceType) -> String {
    match engine {
        ResourceType::DatabaseAwsRdsPostgres => "5432",
        ResourceType::DatabaseAwsRdsMySql | ResourceType::DatabaseAwsRdsMariaDB => "3306",
        _ => unreachable!(),
    }
    .to_string()
}
fn engine_name(engine: &ResourceType) -> String {
    match engine {
        ResourceType::DatabaseAwsRdsPostgres => "postgres",
        ResourceType::DatabaseAwsRdsMySql => "mysql",
        ResourceType::DatabaseAwsRdsMariaDB => "mariadb",
        _ => unreachable!(),
    }
    .to_string()
}
