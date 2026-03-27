use std::collections::HashMap;

use shuttle_common::{
    models::{
        error::{ApiError, ErrorContext},
        resource::{ResourceResponse, ResourceState, ResourceType},
        user::SubscriptionType,
    },
    DatabaseInfo, DbInput,
};
use tracing::{instrument, Instrument, Span};
use util::generate_random_string;

use crate::{
    api::error::NotFound,
    constants::flags::FF_RDS,
    orchestrator::BackgroundHandler,
    state::{
        models::{Project, RecordRequest},
        types::{ProjectId, ResourceId},
        users::User,
        Database,
    },
};

mod aws_rds;
mod error;
mod shared_pg;
mod util;

pub use aws_rds::AwsRdsService;
pub use error::Error;
pub use shared_pg::SharedPostgresService;

use crate::state::models::ResourceTypeWrapper;

#[derive(Clone)]
pub struct Provisioner {
    aws_rds_service: AwsRdsService,
    shared_postgres_service: SharedPostgresService,
    db: Database,
    bg: BackgroundHandler,
}

impl Provisioner {
    pub fn new(
        aws_rds_service: AwsRdsService,
        db: Database,
        shared_postgres_service: SharedPostgresService,
        bg: BackgroundHandler,
    ) -> Self {
        Self {
            aws_rds_service,
            shared_postgres_service,
            db,
            bg,
        }
    }

    /// First, check if the calling project has already provisioned the resource, if they have,
    /// and it's ready to use, return the record. If they haven't, start a background task that
    /// requests a new database, then record it as [ResourceState::Ready] if the operation succeeds.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.resource.db_name,
        shuttle.resource.role_name,
        shuttle.resource.r#type = %r#type,
    ))]
    pub async fn request_db(
        &self,
        project: Project,
        config: DbInput,
        r#type: ResourceType,
    ) -> Result<(Option<Vec<u8>>, ResourceState), Error> {
        if let Some(db_record) = self
            .db
            .get_project_resource_by_type(&r#type, &project.id)
            .await?
        {
            tracing::info!(
                shuttle.resource.state = %db_record.state,
                "record already exists"
            );

            match db_record.state {
                ResourceState::Ready => {
                    tracing::info!("db already exists, returning recorded info");

                    Ok((Some(db_record.data), db_record.state))
                }
                ResourceState::Provisioning
                | ResourceState::Deleting
                | ResourceState::Authorizing => {
                    // Resource is already in progress, the runtime will poll the resource again
                    // until it reaches an end-state.
                    Ok((None, db_record.state))
                }
                other => {
                    tracing::info!(
                        shuttle.resource.state = %other,
                        shuttle.resource.r#type = %r#type,
                        "failed to request new database"
                    );
                    // TODO: proper errors relevant to the state.
                    Err(ApiError::internal(format!(
                        "resource is in the {other} state and can't be provisioned currently"
                    ))
                    .into())
                }
            }
        } else {
            // Database doesn't exist, start provisioning it in the background.
            match r#type {
                ResourceType::DatabaseSharedPostgres => self.request_shared_pg(project.id).await?,
                ResourceType::DatabaseAwsRdsMariaDB
                | ResourceType::DatabaseAwsRdsMySql
                | ResourceType::DatabaseAwsRdsPostgres => {
                    self.request_aws_rds(project, r#type, config).await?
                }
                other => {
                    return Err(ApiError::bad_request(format!(
                        "the {other} resource is not supported"
                    ))
                    .into());
                }
            };

            Ok((None, ResourceState::Provisioning))
        }
    }

    /// Request the provisioning of a new shared postgres database, recording the state as
    /// provisioning and starting it in the background before returning. The shared PG provisioning
    /// is very fast, usually around 500ms.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.db_name,
        shuttle.resource.role_name,
        shuttle.resource.r#type = %ResourceType::DatabaseSharedPostgres,
    ))]
    async fn request_shared_pg(&self, project_id: ProjectId) -> Result<(), Error> {
        let r#type = ResourceType::DatabaseSharedPostgres;

        // We only use 12 characters for these identifiers, so there is a very small possibility of
        // name collisions, but if there is the provisioner will respond with an error.
        // then retry with a new random string.
        // We prefix them with db and user, because these identifiers need to start with a letter.
        // TODO: Handle this more gracefully, e.g. return a specific error if db/role already exists
        // and retry with a new name in that case.
        let name = generate_random_string(12);
        let db_name = format!("db_{name}");
        let role_name = format!("user_{name}");

        tracing::info!(
            shuttle.resource.db_name = db_name,
            shuttle.resource.role_name = role_name,
            "shared db does not exist, provisioning new db"
        );

        // We record the resource as provisioning before starting the task, to ensure any
        // subsequent requests while the provisioning is in progress won't start another.
        self.record_resource(
            project_id.clone(),
            r#type.clone(),
            None,
            None,
            ResourceState::Provisioning,
        )
        .await?;

        let provisioner = self.clone();
        let shared_db_fut = async move {
            match provisioner
                .shared_postgres_service
                .request_db(db_name, role_name)
                .await
            {
                Ok(db_output) => {
                    if let Err(err) = provisioner
                        .record_resource(
                            project_id,
                            r#type.clone(),
                            Some(
                                // TODO: unwrap
                                serde_json::to_vec(&db_output)
                                    .context_internal_error("failed to serialize resource data")
                                    .unwrap(),
                            ),
                            None,
                            ResourceState::Ready,
                        )
                        .await
                    {
                        tracing::error!(
                            error = &err as &dyn std::error::Error,
                            shuttle.resource.r#type = %r#type,
                            shuttle.resource.state = %ResourceState::Ready,
                            "failed to record resource"
                        );
                    }
                }
                Err(err) => {
                    tracing::error!(
                        error = &err as &dyn std::error::Error,
                        shuttle.resource.r#type = %r#type,
                        "failed to provision resource"
                    );

                    if let Err(err) = provisioner
                        .record_resource(
                            project_id,
                            r#type.clone(),
                            None,
                            None,
                            ResourceState::Failed,
                        )
                        .await
                    {
                        tracing::error!(
                            error = &err as &dyn std::error::Error,
                            shuttle.resource.r#type = %r#type,
                            "failed to record resource as failed"
                        );
                    }
                }
            }
        }
        .in_current_span();

        if let Err(err) = self.bg.try_start_task(shared_db_fut).await {
            // Shouldn't happen since we shut down the axum server first
            tracing::error!(
                error = %err,
                "couldn't start task"
            );
            return Err(ApiError::internal("failed to start shared pg provisioning").into());
        }

        Ok(())
    }

    /// Request a new AWS RDS instance with the given engine from AWS, if an instance of the given
    /// engine doesn't already exist, in that case return that recorded data.
    /// If a new instance should be created, we first check if the owner of the calling project has
    /// permission to provision a new RDS instance.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.user.id = %project.user_id,
        shuttle.resource.r#type = %r#type,
        shuttle.resource.instance_name,
    ))]
    async fn request_aws_rds(
        &self,
        project: Project,
        r#type: ResourceType,
        config: DbInput,
    ) -> Result<(), Error> {
        let mut owner = self
            .db
            .get_bare_user_by_id(&project.user_id)
            .await?
            .ok_or_else(|| ApiError::internal("failed to fetch project owner"))?;
        // TODO: use user manager impl instead
        owner.subscriptions = Some(self.db.get_user_subscriptions(&owner.id).await?);
        owner.flags = Some(self.db.feature_flags(owner.id.as_ref()).await?);

        if !owner.is_admin() {
            return Err(ApiError::forbidden(
                "Provisioning the RDS resource is restricted. Please contact support.",
            )
            .into());
        };

        if !owner.is_pro() && !owner.has_flag(FF_RDS).map_err(ApiError::from)? {
            return Err(ApiError::forbidden(
                "Provisioning the RDS resource is restricted. Please contact support.",
            )
            .into());
        };

        // We record the resource as authorizing before checking the permissions, to ensure
        // multiple concurrent requests doesn't lead to us authorizing more instances than the
        // calling users' quota allows.
        self.record_resource(
            project.id.clone(),
            r#type.clone(),
            None,
            None,
            ResourceState::Authorizing,
        )
        .await?;

        self.can_provision_rds(owner).await?;

        // We record the resource as provisioning before starting the task, to ensure any
        // subsequent requests while the provisioning is in progress won't start another.
        self.record_resource(
            project.id.clone(),
            r#type.clone(),
            None,
            None,
            ResourceState::Provisioning,
        )
        .await?;

        let instance_name = format!("id-{}", generate_random_string(12));
        tracing::info!(
            shuttle.resource.instance_name = %instance_name,
            "provisioning aws rds instance"
        );
        // Use the database name passed from a user through the resource config, if it exists.
        // If not, use a random string. The name has to start with a letter.
        let db_name = config
            .clone()
            .db_name
            .unwrap_or(format!("db_{}", generate_random_string(12)));

        let provisioner = self.clone();
        let aws_rds_fut = async move {
            match provisioner
                .aws_rds_service
                .provision_aws_rds(&project, r#type.clone(), db_name, instance_name.clone())
                .await
            {
                Ok(db_output) => {
                    if let Err(err) = provisioner
                        .record_resource(
                            project.id,
                            r#type.clone(),
                            Some(
                                serde_json::to_vec(&db_output)
                                    .context_internal_error("failed to serialize resource data")
                                    .unwrap(),
                            ),
                            Some(
                                serde_json::to_vec(&config)
                                    .context_internal_error("failed to serialize resource config")
                                    .unwrap(),
                            ),
                            ResourceState::Ready,
                        )
                        .await
                    {
                        tracing::error!(
                            error = &err as &dyn std::error::Error,
                            shuttle.resource.r#type = %r#type,
                            shuttle.resource.instance_name = %instance_name,
                            "failed to record resource as ready"
                        );
                    }
                }
                Err(err) => {
                    tracing::error!(
                        error = &err as &dyn std::error::Error,
                        shuttle.resource.r#type = %r#type,
                        shuttle.resource.instance_name = %instance_name,
                        "failed to provision resource"
                    );
                }
            }
        }
        .in_current_span();

        if let Err(err) = self.bg.try_start_task(aws_rds_fut).await {
            // Shouldn't happen since we shut down the axum server first
            tracing::error!(
                error = %err,
                "couldn't start task"
            );
            return Err(ApiError::internal("failed to start aws rds provisioning").into());
        }

        Ok(())
    }

    /// Check whether a user has permission to provision new RDS instances.
    /// An RDS instance can be provisioned if the count of currently owned RDS instances is lower
    /// than the user's RDS quota.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user.id,
        shuttle.user.rds_quota,
        shuttle.user.rds_count,
        shuttle.user.tier = %user.account_tier,
    ))]
    async fn can_provision_rds(&self, user: User) -> Result<(), Error> {
        let mut rds_quota: i64 = user
            .subscriptions
            .as_ref()
            .expect("user subscriptions to be populated")
            .iter()
            .filter(|sub| sub.r#type == SubscriptionType::Rds)
            .map(|sub| sub.quantity as i64)
            .sum();

        // If user is pro or above (not pro trial), include two RDS instances by default. The
        // billing needs to be handled manually.
        if user.is_pro() {
            rds_quota += 2;
        }
        // Include an additional 3 by default for growth+ users
        if user.is_growth() {
            rds_quota += 3;
        }

        Span::current().record("shuttle.user.rds_quota", rds_quota);

        if rds_quota == 0 {
            tracing::info!("tried to provision rds without a subscription or quota");
            return Err(
                ApiError::forbidden("No RDS subscription or tier-included quota found").into(),
            );
        }

        let rds_count = self.db.count_user_rds_records(&user.id).await?;

        Span::current().record("shuttle.user.rds_count", rds_count);

        if rds_count > rds_quota {
            tracing::info!("user has already filled their rds quota");
            return Err(ApiError::forbidden("Insufficient RDS quota").into());
        }

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %r#type.as_ref(),
    ))]
    pub async fn dump_resource(
        &self,
        r#type: &ResourceTypeWrapper,
        project_id: &ProjectId,
    ) -> Result<Vec<u8>, Error> {
        let output = match r#type {
            ResourceTypeWrapper::Known(ResourceType::DatabaseSharedPostgres) => {
                self.dump_shared_db(project_id).await?
            }
            _ => {
                return Err(Error::BadRequest(
                    "Dump is only supported for the Shared Postgres DB resource".into(),
                ));
            }
        };

        Ok(output)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %r#type.as_ref(),
    ))]
    pub async fn delete_resource(
        &self,
        r#type: &ResourceTypeWrapper,
        project_id: &ProjectId,
    ) -> Result<(), Error> {
        match r#type {
            ResourceTypeWrapper::Unknown(s) => {
                self.db.delete_project_resource(project_id, s).await?;
            }
            ResourceTypeWrapper::Known(ResourceType::DatabaseSharedPostgres) => {
                // TODO: set state to deleting, spawn deleting future as background task, return to
                // caller and have caller poll the deletion until it completes.
                self.delete_shared_db(project_id).await?;
            }
            ResourceTypeWrapper::Known(
                r#type @ (ResourceType::DatabaseAwsRdsPostgres
                | ResourceType::DatabaseAwsRdsMySql
                | ResourceType::DatabaseAwsRdsMariaDB),
            ) => {
                // TODO: set state to deleting, spawn deleting future as background task, return to
                // caller and have caller poll the deletion until it completes.
                self.delete_aws_rds(project_id, r#type).await?;
            }
            ResourceTypeWrapper::Known(ResourceType::Secrets) => {
                // We don't soft delete secrets since they can contain sensitive user data.
                self.db
                    .permanently_delete_project_secrets(project_id)
                    .await?;
            }
            ResourceTypeWrapper::Known(other) => {
                return Err(Error::BadRequest(format!(
                    "deletion of {other} is not supported"
                )));
            }
        };

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.db_name,
        shuttle.resource.role_name,
        shuttle.resource.r#type = %ResourceType::DatabaseSharedPostgres,
    ))]
    async fn dump_shared_db(&self, project_id: &ProjectId) -> Result<Vec<u8>, Error> {
        let r#type = ResourceType::DatabaseSharedPostgres;

        let shared_db_record = self
            .db
            .get_project_resource_by_type(&r#type, project_id)
            .await?
            .ok_or_else(|| ApiError::from(NotFound("resource")))?;

        let db_info: DatabaseInfo = serde_json::from_slice(&shared_db_record.data)
            .context_internal_error("failed to deserialize shared pg resource record")?;

        tracing::info!(
            shuttle.resource.db_name = db_info.database_name(),
            shuttle.resource.role_name = db_info.role_name(),
            "dumping shared pg database"
        );

        let output = self
            .shared_postgres_service
            .dump_db(db_info.database_name())
            .await?;

        Ok(output)
    }

    /// Fetch a shared pg resource record, and use the data in that in a request to the provisioner
    /// server to delete the shared pg db. Then update the resource record to mark it as deleted.
    // TODO: we should also check that the user has permission to delete a shared db.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.db_name,
        shuttle.resource.role_name,
        shuttle.resource.r#type = %ResourceType::DatabaseSharedPostgres,
    ))]
    async fn delete_shared_db(&self, project_id: &ProjectId) -> Result<(), Error> {
        let r#type = ResourceType::DatabaseSharedPostgres;

        let shared_db_record = self
            .db
            .get_project_resource_by_type(&r#type, project_id)
            .await?
            .ok_or_else(|| ApiError::from(NotFound("resource")))?;

        let db_info: DatabaseInfo = serde_json::from_slice(&shared_db_record.data)
            .context_internal_error("failed to deserialize shared pg resource record")?;

        tracing::info!(
            shuttle.resource.db_name = db_info.database_name(),
            shuttle.resource.role_name = db_info.role_name(),
            "deleting shared pg database"
        );

        self.shared_postgres_service
            .delete_db(db_info.database_name(), db_info.role_name())
            .await?;

        // DB deletion succeeded, delete the resource record.
        // TODO: handle the case where record deletion fails but db deletion succeeded.
        // TODO: move record deletion in shared postgres service call.
        self.db.delete_project_resource(project_id, r#type).await?;

        Ok(())
    }

    /// Delete an AWS RDS instance if we have a record of it, then delete the record.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.instance_name,
        shuttle.resource.r#type = %r#type,
    ))]
    async fn delete_aws_rds(
        &self,
        project_id: &ProjectId,
        r#type: &ResourceType,
    ) -> Result<(), Error> {
        let aws_rds_record = self
            .db
            .get_project_resource_by_type(r#type, project_id)
            .await?
            .ok_or_else(|| ApiError::from(NotFound("resource")))?;

        let db_info: DatabaseInfo = serde_json::from_slice(&aws_rds_record.data)
            .context_internal_error("failed to deserialize aws rds resource record")?;

        let Some(instance_name) = db_info.instance_name() else {
            // We need to check state when receiving delete request, in case it's already in progress.
            tracing::error!("tried to delete RDS instance without a recorded instance name");

            return Err(Error::Api(ApiError::internal(
                "failed to delete aws rds instance",
            )));
        };

        tracing::info!(
            shuttle.resource.instance_name = %instance_name,
            "deleting aws rds instance"
        );

        // TODO: check current state first, if it should be deleted start it in the background, then
        // record it as deleted when it is fully deleted.
        self.aws_rds_service
            .delete_aws_rds(&instance_name)
            .await
            .map_err(Box::new)?;

        // AWS RDS instance deletion succeeded, delete the resource record.
        self.db.delete_project_resource(project_id, r#type).await?;

        Ok(())
    }

    /// Fetch all resources for a given project, and parse the resources to a common resource
    /// response type.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
    ))]
    pub async fn list_resources(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<ResourceResponse>, Error> {
        Ok(self
            .db
            .get_project_resources(project_id, false)
            .await?
            .into_iter()
            .map(ResourceResponse::try_from)
            .filter_map(|resource| {
                // We ignore and trace the errors for resources with corrupted data, returning just the
                // valid resources. This should never happen, but we have an error event here
                // to give us visibility in the event that it does.
                resource
                    .map_err(|err| {
                        tracing::error!(
                            error = &err as &dyn std::error::Error,
                            "failed to parse resource data"
                        );
                    })
                    .ok()
            })
            .collect())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.resource.r#type = %r#type,
        shuttle.resource.state = %state,
    ))]
    async fn record_resource(
        &self,
        project_id: ProjectId,
        r#type: ResourceType,
        data: Option<Vec<u8>>,
        config: Option<Vec<u8>>,
        state: ResourceState,
    ) -> Result<(), Error> {
        let record_request = RecordRequest {
            id: ResourceId::new(),
            r#type,
            data: data.unwrap_or(
                serde_json::to_vec(&serde_json::Value::Null)
                    .expect("converting null to vec shouldn't fail"),
            ),
            config: config.unwrap_or(
                serde_json::to_vec(&serde_json::Value::Null)
                    .expect("converting null to vec shouldn't fail"),
            ),
            state,
        };

        self.db
            .create_or_update_resource(&project_id, record_request)
            .await?;

        Ok(())
    }

    pub async fn update_and_record_secrets(
        &self,
        project_id: ProjectId,
        new_secrets: HashMap<String, String>,
    ) -> Result<(), Error> {
        let Some(old_secrets) = self
            .db
            .get_project_resource_by_type(ResourceType::Secrets, &project_id)
            .await?
        else {
            // No old secrets found, record the new secrets.
            self.record_resource(
                project_id,
                ResourceType::Secrets,
                Some(
                    serde_json::to_vec(&new_secrets)
                        .context_internal_error("failed to serialize resource data")?,
                ),
                None,
                ResourceState::Ready,
            )
            .await?;
            return Ok(());
        };

        // Old secrets found, combine them with the new ones, but insert the old secrets first
        // so that they can be overwritten by new secrets with the same key.
        let old_secrets = serde_json::from_slice::<HashMap<String, String>>(&old_secrets.data)
            .context_internal_error("failed to parse old secrets data")?;

        // Combine old and new, but insert old first so that new ones override.
        let mut combined = old_secrets;
        combined.extend(new_secrets.into_iter());

        // Record the combined secrets.
        self.record_resource(
            project_id,
            ResourceType::Secrets,
            Some(
                serde_json::to_vec(&combined)
                    .context_internal_error("failed to serialize resource data")?,
            ),
            None,
            ResourceState::Ready,
        )
        .await?;

        Ok(())
    }

    pub async fn delete_secret_keys(
        &self,
        project_id: ProjectId,
        keys_to_delete: Vec<String>,
    ) -> Result<(), Error> {
        let Some(secrets) = self
            .db
            .get_project_resource_by_type(ResourceType::Secrets, &project_id)
            .await?
        else {
            // No old secrets found, do nothing.
            return Ok(());
        };

        let mut secrets = serde_json::from_slice::<HashMap<String, String>>(&secrets.data)
            .context_internal_error("failed to parse old secrets data")?;

        secrets.retain(|k, _| !keys_to_delete.contains(k));

        // Record the pruned secrets.
        self.record_resource(
            project_id,
            ResourceType::Secrets,
            Some(
                serde_json::to_vec(&secrets)
                    .context_internal_error("failed to serialize resource data")?,
            ),
            None,
            ResourceState::Ready,
        )
        .await?;

        Ok(())
    }
}
