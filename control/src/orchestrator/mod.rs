pub mod analytics;
pub mod cloudmap;
pub mod deployment;
pub mod error;
pub mod events;
pub mod workers;

#[cfg(not(feature = "local"))]
use aws_sdk_ecs::types::ContainerDependency;
use aws_sdk_ecs::{
    operation::register_task_definition::RegisterTaskDefinitionOutput,
    types::{
        builders::CapacityProviderStrategyItemBuilder, AwsVpcConfiguration, ContainerDefinition,
        DeploymentCircuitBreaker, DeploymentConfiguration, HealthCheck, KeyValuePair,
        LogConfiguration, NetworkConfiguration, PortMapping, PropagateTags, RuntimePlatform,
        Service, ServiceRegistry, Tag as EcsTag,
    },
};
use aws_sdk_elasticloadbalancingv2::{
    operation::describe_target_groups::DescribeTargetGroupsError,
    types::{
        builders::{HostHeaderConditionConfigBuilder, PathPatternConditionConfigBuilder},
        ActionTypeEnum, FixedResponseActionConfig, ForwardActionConfig, ProtocolEnum, Rule,
        RuleCondition, TargetGroupStickinessConfig, TargetGroupTuple, TargetTypeEnum,
    },
};
use aws_sdk_s3::primitives::Blob;
use aws_sdk_servicediscovery::{operation::get_service::GetServiceOutput, types::Tag as SdTag};
use chrono::{TimeDelta, Utc};
use shuttle_backends_internal::models::certs::ChainAndPrivateKey;
use shuttle_common::models::error::ApiError;
use std::{ops::Deref, sync::Arc, time::Duration};
use tracing::{error, info, info_span, instrument, Instrument, Span};

pub use self::workers::background::BackgroundHandler;
use crate::{
    config::{aws_config_defaults, AwsConfig, OrchestratorConfig},
    constants::tags,
    orchestrator::error::{Error, Result},
    state::{
        models::{BuildArchitecture, ComputeConfig, Project, ProjectConfig},
        types::{ProjectId, UserId},
        users::User,
        Database,
    },
};

pub(crate) const DEFAULT_USER_APP_PORT: i32 = 3000;
pub(crate) const DEFAULT_RUNTIME_HEALTHZ_PORT: i32 = 8001;

#[derive(Clone)]
pub struct Orchestrator {
    db: Database,
    ecs: aws_sdk_ecs::Client,
    elb: aws_sdk_elasticloadbalancingv2::Client,
    acm: aws_sdk_acm::Client,
    s3: aws_sdk_s3::Client,
    servicediscovery: aws_sdk_servicediscovery::Client,
    config: Arc<OrchestratorConfig>,
    bg: BackgroundHandler,
}

impl Orchestrator {
    pub async fn new(
        config: OrchestratorConfig,
        db: Database,
        bg: BackgroundHandler,
        aws_config: Option<&AwsConfig>,
    ) -> Result<Self> {
        let aws_config = if let Some(aws_config) = aws_config {
            aws_config
        } else {
            &aws_config_defaults().await
        };
        let servicediscovery = aws_sdk_servicediscovery::Client::new(aws_config);

        #[cfg(not(feature = "local"))]
        let config = Self::populate_config_from_ssmstore(config, aws_config).await?;

        #[cfg(feature = "local")]
        let config =
            Self::populate_config_from_localstack(config, aws_config, &servicediscovery).await?;

        let s3_client = if cfg!(feature = "local") {
            let s3_config_builder = aws_sdk_s3::config::Builder::from(aws_config);
            let s3_config = s3_config_builder.force_path_style(true).build();
            aws_sdk_s3::Client::from_conf(s3_config)
        } else {
            aws_sdk_s3::Client::new(aws_config)
        };

        Ok(Self {
            bg,
            db,
            servicediscovery,
            config: Arc::new(config),
            acm: aws_sdk_acm::Client::new(aws_config),
            ecs: aws_sdk_ecs::Client::new(aws_config),
            elb: aws_sdk_elasticloadbalancingv2::Client::new(aws_config),
            s3: s3_client,
        })
    }

    /// Returns the Orchestrator's configuration
    pub fn get_orchestrator_config(&self) -> Arc<OrchestratorConfig> {
        Arc::clone(&self.config)
    }

    /// Fetch SSM parameters to populate the Orchestrator's configuration
    #[cfg(not(feature = "local"))]
    async fn populate_config_from_ssmstore(
        mut config: OrchestratorConfig,
        aws_config: &AwsConfig,
    ) -> Result<OrchestratorConfig> {
        let ssm_store = aws_sdk_ssm::Client::new(aws_config);
        let auth_sidecar_key = format!(
            "arn:aws:ssm:{}:{}:parameter/{}/AUTH_SIDECAR_IMAGE",
            config.aws_region,
            config.shared_services_account,
            config.shuttle_env.to_terraform_str()
        );
        let otel_collector_key = format!(
            "arn:aws:ssm:{}:{}:parameter/{}/OTEL_COLLECTOR_SIDECAR_IMAGE",
            config.aws_region,
            config.shared_services_account,
            config.shuttle_env.to_terraform_str()
        );
        let get_parameters_output = ssm_store
            .get_parameters()
            .names(&auth_sidecar_key)
            .names(&otel_collector_key)
            .send()
            .await
            .map_err(Error::from_ssm)?;
        let mut parameters = get_parameters_output
            .parameters()
            .iter()
            .map(|parameter| {
                (
                    parameter.name().map(|name| {
                        // Account for two forward slashes in the parameter name
                        name.split_at(config.shuttle_env.to_terraform_str().len() + 2)
                            .1
                    }),
                    parameter.value(),
                )
            })
            .collect::<Vec<_>>();

        // The docs assure alphabetic sorting, but Localstack seems to emit random sorting
        parameters.sort_by(|a, b| a.0.cmp(&b.0));

        match *parameters.as_slice() {
            [(Some("AUTH_SIDECAR_IMAGE"), Some(auth_sidecar_image)), (Some("OTEL_COLLECTOR_SIDECAR_IMAGE"), Some(otel_collector_image))] =>
            {
                config.otel_collector_sidecar_image = Some(otel_collector_image.to_owned());
                config.auth_sidecar_image = Some(auth_sidecar_image.to_owned());
                Ok(config)
            }
            [..] => Err(crate::orchestrator::Error::MissingSSMParameter(
                parameters
                    .into_iter()
                    .map(|(key, value)| (key.map(ToOwned::to_owned), value.map(ToOwned::to_owned)))
                    .collect(),
            )),
        }
    }

    /// If running locally, pull the configuration values from LocalStack that
    /// can't be created predictably or are otherwise too tricky to figure out
    /// in advance and therefore hard code in `control`'s docker compose file
    #[cfg(feature = "local")]
    async fn populate_config_from_localstack(
        mut config: OrchestratorConfig,
        aws_config: &AwsConfig,
        client: &aws_sdk_servicediscovery::Client,
    ) -> Result<OrchestratorConfig> {
        use aws_sdk_servicediscovery::types::{OperationTargetType, Tag};

        // AWS (for some reason), only has endpoints to retrieve subnets and security groups
        // via EC2, even though `control` uses both values in ECS-related code
        let ec2 = aws_sdk_ec2::Client::new(aws_config);

        let Some(subnets) = ec2
            .describe_subnets()
            .send()
            .await
            .map_err(Error::from_ec2)?
            .subnets
        else {
            return Err(Error::Internal(String::from(
                "no subnets could be retrieved from Localstack",
            )));
        };

        // Extract the first VPC ID found
        let Some(vpc_id) = subnets.iter().find_map(|subnet| subnet.vpc_id.clone()) else {
            return Err(Error::Internal(String::from(
                "no VPC id could be retrieved from Localstack",
            )));
        };

        config.vpc_id = vpc_id.clone();

        // Collect all subnets that belong to the first found VPC, there could be several.
        config.user_projects_subnets.extend(
            subnets
                .iter()
                .filter(|subnet| subnet.vpc_id.as_deref() == Some(&vpc_id))
                .flat_map(|subnet| subnet.subnet_id.as_deref())
                .map(str::to_string),
        );

        // Same as with subnets, we don't really care which security groups are for what
        // when running locally, we'll just use whatever LocalStack creates by default
        config.user_projects_security_groups.extend(
            ec2.describe_security_groups()
                .send()
                .await
                .map_err(Error::from_ec2)?
                .security_groups()
                .iter()
                .filter(|group| group.vpc_id.as_deref() == Some(&vpc_id))
                .flat_map(|group| group.group_id.as_deref())
                .map(str::to_string),
        );

        // If LocalStack (somehow) didn't return *any* security groups, throw an error
        // TODO(the-wondersmith): create valid security group(s) if none are returned
        if config.user_projects_security_groups.is_empty() {
            return Err(Error::Internal(String::from(
                "no user project security groups could be retrieved from AWS",
            )));
        }

        // In a slight deviation from subnets and security groups, we'll be a little bit more
        // discerning with CloudMap namespaces and only take the ones that match the same naming
        // convention we use in production: `app.{env}.shuttle.internal`
        let prefix = format!("app.{}.shuttle.internal", &config.shuttle_env).to_ascii_lowercase();

        config.user_projects_namespace_ids.extend(
            client
                .list_namespaces()
                .max_results(5)
                .send()
                .await
                .map_err(Error::from_service_discovery)?
                .namespaces()
                .iter()
                .flat_map(|namespace| {
                    if namespace
                        .name
                        .as_deref()
                        .is_some_and(|name| name.starts_with(&prefix))
                    {
                        namespace.id.as_deref()
                    } else {
                        None
                    }
                })
                .map(str::to_string),
        );

        // If no namespaces with the proper name(s) exist, we'll create a valid one, and
        // add its ID to the orchestrator config before we return it
        if config.user_projects_namespace_ids.is_empty() {
            let tags = vec![
                Tag::builder().key("Env").value("Local").build().unwrap(),
                Tag::builder()
                    .key("UserSharedResource")
                    .value("True")
                    .build()
                    .unwrap(),
                Tag::builder()
                    .key("UseFor")
                    .value("UserProjects")
                    .build()
                    .unwrap(),
            ];

            let operation_id = client
                .create_http_namespace()
                .name(&prefix)
                .description("Shuttle user project service connect")
                .set_tags(Some(tags))
                .send()
                .await
                .map_err(Error::from_service_discovery)?
                .operation_id
                .ok_or_else(|| {
                    Error::Internal(format!(
                        "AWS returned an empty operation ID when creating the `{}` namespace",
                        &prefix
                    ))
                })?;

            let namespace_id = client
                .get_operation()
                .operation_id(&operation_id)
                .send()
                .await
                .map_err(Error::from_service_discovery)?
                .operation
                .ok_or_else(|| Error::Internal(format!(
                    "AWS returned an empty operation object when looking up the id of the newly created `{}` namespace",
                    &prefix,
                )))?
                .targets
                .and_then(|mut targets| targets.remove(&OperationTargetType::Namespace))
                .ok_or_else(|| Error::Internal(format!(
                    "AWS returned operation object with no NAMESPACE target when looking up the id of the newly created `{}` namespace",
                    &prefix,
                )))?;

            config.user_projects_namespace_ids.push(namespace_id)
        }

        tracing::debug!(?config, "populated orchestrator config from AWS");

        Ok(config)
    }

    #[instrument(skip_all, fields(
        shuttle.project.cloudmap.service.id = %cloudmap_service_id
    ))]
    async fn cloudmap_service(&self, cloudmap_service_id: &str) -> Result<GetServiceOutput> {
        self.servicediscovery
            .get_service()
            .id(cloudmap_service_id)
            .send()
            .await
            .map_err(Error::from_service_discovery)
    }

    //noinspection HttpUrlsUsage
    #[instrument(skip_all, fields(
        shuttle.project.id = project.id.as_ref(),
        shuttle.project.name = %project.name,
        shuttle.deployment.image = %image,
        shuttle.deployment.architecture = %cpu_architecture
    ))]
    async fn register_project_task_definition(
        &self,
        project: &Project,
        project_secret: &str,
        project_config: &ProjectConfig,
        image: &str,
        deployment_id: &str,
        cpu_architecture: aws_sdk_ecs::types::CpuArchitecture,
    ) -> Result<RegisterTaskDefinitionOutput> {
        let compute_config: ComputeConfig = project_config.compute_tier().into();

        info!("Registering task with family: '{}'", project.id.as_ref());

        let log_config = LogConfiguration::builder()
            .log_driver(aws_sdk_ecs::types::LogDriver::Awslogs)
            .options("awslogs-group", project.id.as_ref())
            .options("awslogs-region", "eu-west-2");

        let project_container = ContainerDefinition::builder()
            .name("runtime")
            .image(image)
            .essential(true)
            .log_configuration(
                log_config
                    .clone()
                    .options("awslogs-stream-prefix", deployment_id)
                    .build()
                    .map_err(Error::from_ecs)?,
            )
            .set_environment(Some(vec![
                KeyValuePair::builder()
                    .name("RUST_LOG")
                    .value(&self.config.user_projects_rust_log)
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE")
                    .value("true")
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_BETA")
                    .value("true")
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_PROJECT_ID")
                    .value(project.id.as_ref())
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_PROJECT_NAME")
                    .value(&project.name)
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_ENV")
                    .value("production") // TODO: Rework Environment enum
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_RUNTIME_IP")
                    .value("0.0.0.0")
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_RUNTIME_PORT")
                    .value(DEFAULT_USER_APP_PORT.to_string())
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_HEALTHZ_PORT")
                    .value("8001")
                    .build(),
                #[cfg(not(feature = "local"))]
                KeyValuePair::builder()
                    .name("SHUTTLE_API")
                    .value(format!("http://0.0.0.0:{}", self.config.control_api_port))
                    .build(),
                #[cfg(not(feature = "local"))]
                KeyValuePair::builder()
                    .name("OTEL_EXPORTER_OTLP_ENDPOINT")
                    .value("http://0.0.0.0:4318")
                    .build(),
                #[cfg(feature = "local")]
                KeyValuePair::builder()
                    .name("SHUTTLE_API")
                    .value(self.config.shuttle_api())
                    .build(),
                #[cfg(feature = "local")]
                KeyValuePair::builder()
                    .name("SHUTTLE_API_KEY")
                    .value(project_secret)
                    .build(),
            ]))
            .health_check(
                HealthCheck::builder()
                    .command("CMD-SHELL")
                    .command("curl -sf http://localhost:8001")
                    .interval(5)
                    .timeout(2)
                    .retries(3)
                    .start_period(5)
                    .build()
                    .map_err(Error::from_ecs)?,
            )
            .set_port_mappings(Some(vec![
                PortMapping::builder()
                    .name("runtime-user-service")
                    .container_port(DEFAULT_USER_APP_PORT)
                    .protocol(aws_sdk_ecs::types::TransportProtocol::Tcp)
                    .build(),
                PortMapping::builder()
                    .name("runtime-healthz")
                    .container_port(DEFAULT_RUNTIME_HEALTHZ_PORT)
                    .protocol(aws_sdk_ecs::types::TransportProtocol::Tcp)
                    .build(),
            ]));

        #[cfg(feature = "local")]
        let project_container = project_container
            .hostname(format!(
                "runtime.{}.{}",
                project.id.as_ref(),
                &self.config.user_projects_public_fqdn,
            ))
            .dns_servers("10.30.50.2")
            .set_extra_hosts(self.config.control_uri.host_str().map(|host| {
                aws_sdk_ecs::types::HostEntry::builder()
                    .hostname(host)
                    .ip_address("10.30.50.7")
                    .build()
                    .into_iter()
                    .collect::<Vec<_>>()
            }));

        #[cfg(not(feature = "local"))]
        let project_container = project_container.depends_on(
            ContainerDependency::builder()
                .container_name("sidecar")
                .condition(aws_sdk_ecs::types::ContainerCondition::Healthy)
                .build()
                .map_err(Error::from_ecs)?,
        );

        let otel_container = ContainerDefinition::builder()
            .image(
                self.config
                    .otel_collector_sidecar_image
                    .as_deref()
                    .unwrap_or_default(),
            )
            .name("aws-otel-collector-sidecar")
            .essential(false)
            .set_command(
                self.config
                    .otel_config_url_arg_for(&project.id, project_secret),
            )
            .set_port_mappings(Some(vec![
                PortMapping::builder()
                    .name("otlp-grpc-receiver")
                    .container_port(4317)
                    .protocol(aws_sdk_ecs::types::TransportProtocol::Tcp)
                    .build(),
                PortMapping::builder()
                    .name("otlp-http-receiver")
                    .container_port(4318)
                    .protocol(aws_sdk_ecs::types::TransportProtocol::Tcp)
                    .build(),
            ]))
            .set_environment(Some(vec![
                KeyValuePair::builder()
                    .name("AWS_REGION")
                    .value(&self.config.aws_region)
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_CONTAINER_METRICS_BUCKET")
                    .value(&self.config.ecs_container_metrics_bucket)
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_PROJECT_ID")
                    .value(project.id.as_ref())
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_PROJECT_NAME")
                    .value(&project.name)
                    .build(),
                KeyValuePair::builder()
                    .name("SHUTTLE_ENV")
                    .value(self.config.shuttle_env.to_terraform_str())
                    .build(),
                #[cfg(feature = "local")]
                KeyValuePair::builder()
                    .name("ECS_CONTAINER_METADATA_URI_V4")
                    .value("http://169.254.170.2/v3")
                    .build(),
            ]))
            .log_configuration(
                log_config
                    .clone()
                    .options("awslogs-stream-prefix", "otel")
                    .build()
                    .map_err(Error::from_ecs)?,
            )
            .health_check(
                HealthCheck::builder()
                    .command("CMD")
                    .command("/healthcheck")
                    .interval(5)
                    .timeout(2)
                    .retries(3)
                    .start_period(5)
                    .build()
                    .map_err(Error::from_ecs)?,
            );

        #[cfg(feature = "local")]
        let otel_container = otel_container
            .hostname(format!(
                "otel-collector.{}.{}",
                project.id.as_ref(),
                &self.config.user_projects_public_fqdn,
            ))
            .dns_servers("10.30.50.2")
            .set_extra_hosts(project_container.get_extra_hosts().clone());

        let mut task_def = self
            .ecs
            .register_task_definition()
            .family(project.id.as_ref())
            .network_mode(aws_sdk_ecs::types::NetworkMode::Awsvpc)
            .requires_compatibilities(aws_sdk_ecs::types::Compatibility::Fargate)
            .execution_role_arn(&self.config.user_projects_task_exec_role_arn)
            .task_role_arn(&self.config.user_projects_task_role_arn)
            .runtime_platform(
                RuntimePlatform::builder()
                    .operating_system_family(aws_sdk_ecs::types::OsFamily::Linux)
                    .cpu_architecture(if cfg!(all(feature = "local", target_arch = "aarch64")) {
                        aws_sdk_ecs::types::CpuArchitecture::Arm64
                    } else {
                        cpu_architecture
                    })
                    .build(),
            )
            .cpu(compute_config.cpu)
            .memory(compute_config.memory)
            .container_definitions(project_container.build())
            .container_definitions(otel_container.build())
            .set_tags(Some(
                [
                    (tags::USER_PROJECT, project.id.as_ref()),
                    (tags::OWNER, project.user_id.as_ref()),
                ]
                .into_iter()
                .map(|(k, v)| EcsTag::builder().key(k).value(v).build())
                .collect::<Vec<_>>(),
            ));

        if cfg!(not(feature = "local")) {
            let sidecar_container = ContainerDefinition::builder()
                .name("sidecar")
                .image(
                    self.config
                        .auth_sidecar_image
                        .as_deref()
                        .unwrap_or_default(),
                )
                .essential(false)
                .log_configuration(
                    log_config
                        .clone()
                        .options("awslogs-stream-prefix", "sidecar")
                        .build()
                        .map_err(Error::from_ecs)?,
                )
                .set_environment(Some(vec![
                    KeyValuePair::builder()
                        .name("PROJECT_ID")
                        .value(project.id.as_ref())
                        .build(),
                    KeyValuePair::builder()
                        .name("PROJECT_NAME")
                        .value(&project.name)
                        .build(),
                    KeyValuePair::builder()
                        .name("RUST_LOG")
                        .value("shuttle,INFO")
                        .build(),
                    KeyValuePair::builder()
                        .name("RUST_BACKTRACE")
                        .value("1")
                        .build(),
                    KeyValuePair::builder()
                        .name("PROXY_PORT")
                        .value(self.config.proxy_port.to_string())
                        .build(),
                    KeyValuePair::builder()
                        .name("TARGET_URI")
                        .value(self.config.control_uri.to_string())
                        .build(),
                    KeyValuePair::builder()
                        .name("PROJECT_SECRET")
                        .value(project_secret)
                        .build(),
                ]))
                .health_check(
                    HealthCheck::builder()
                        .command("CMD-SHELL")
                        .command(format!(
                            "netcat -z localhost {}",
                            self.config.sidecar_health_port
                        ))
                        .interval(10)
                        .timeout(2)
                        .retries(3)
                        .start_period(1)
                        .build()
                        .map_err(Error::from_ecs)?,
                );

            task_def = task_def.container_definitions(sidecar_container.build());
        }

        task_def.send().await.map_err(|err| {
            error!(
                error = &err as &dyn std::error::Error,
                shuttle.project.id = project.id.as_ref(),
                "Error registering project task definition"
            );
            Error::from_ecs(err)
        })
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
    ))]
    async fn list_task_definitions(&self, project_id: &ProjectId) -> Result<Vec<String>> {
        // We expect to retrieve at most one single task definition given we deregister
        // old ones everytime we update/delete projects.
        self.ecs
            .list_task_definitions()
            .family_prefix(project_id.to_string())
            .send()
            .await
            .map_err(|err| {
                error!(
                    error = &err as &dyn std::error::Error,
                    "Error listing task definition by family prefix"
                );
                Error::from_ecs(err)
            })
            .map(|o| o.task_definition_arns.unwrap_or_default())
    }

    /// Deregister task definitions, optionally only those older than N days.
    #[instrument(skip_all)]
    async fn deregister_task_defs(
        &self,
        task_def_arns: &[String],
        older_than_days: Option<i64>,
    ) -> Result<()> {
        // TODO: can be optimized by ensuring the incoming list to be sorted ascending (list_task_defs does this) and exit loop early
        for arn in task_def_arns {
            let should_delete = match older_than_days {
                None => true,
                Some(d) => {
                    // TODO: if purging old task defs, don't deregister one that a running service is pointing to currently
                    // Needs: task list
                    let old = TimeDelta::days(d).num_nanoseconds().unwrap();
                    let now = Utc::now().timestamp_nanos_opt().unwrap();

                    let task_def = self
                        .ecs
                        .describe_task_definition()
                        .task_definition(arn)
                        .send()
                        .await
                        .map_err(Error::from_ecs)?
                        .task_definition
                        .ok_or_else(|| {
                            Error::Internal(format!("Task definition by arn not found: {arn}"))
                        })?;
                    let reg_at = task_def.registered_at.unwrap().as_nanos() as i64;

                    now - reg_at > old
                }
            };
            if should_delete {
                match self
                    .ecs
                    .deregister_task_definition()
                    .task_definition(arn)
                    .send()
                    .await
                {
                    Ok(_) => {
                        info!(%arn, "Deregistered task definition");
                    }
                    Err(err) => {
                        error!(error = &err as &dyn std::error::Error);
                    }
                }
            }
        }

        Ok(())
    }

    async fn select_servicediscovery_namespace(&self) -> Result<String> {
        let filled_namespaces = self
            .db
            .get_filled_cloudmap_namespaces(self.config.cloudmap_instances_per_namespace)
            .await?;
        let namespace_id = self
            .config
            .user_projects_namespace_ids
            .iter()
            .find(|ns_id| !filled_namespaces.contains(&(*ns_id).to_owned()))
            .ok_or_else(|| Error::Internal("No CloudMap namespace available".to_string()))?;

        Ok(namespace_id.to_owned())
    }

    async fn create_cloudmap_service(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
    ) -> Result<(
        aws_sdk_servicediscovery::operation::create_service::CreateServiceOutput,
        String,
    )> {
        let ns_id = self.select_servicediscovery_namespace().await?;
        let service = self
            .servicediscovery
            .create_service()
            .name(project_id.as_ref())
            .namespace_id(&ns_id)
            .set_tags(Some(
                [
                    (tags::USER_PROJECT, project_id.as_ref()),
                    (tags::OWNER, user_id.as_ref()),
                ]
                .into_iter()
                .map(|(k, v)| SdTag::builder().key(k).value(v).build().unwrap())
                .collect::<Vec<_>>(),
            ))
            .send()
            .await
            .map_err(Error::from_service_discovery)?;

        Ok((service, ns_id))
    }

    #[instrument(skip(self))]
    async fn get_namespace_http_name_by_id(&self, namespace_id: &str) -> Result<Option<String>> {
        let resp = self
            .servicediscovery
            .get_namespace()
            .id(namespace_id)
            .send()
            .await
            .map_err(Error::from_service_discovery)?;

        // servicediscovery::discover_services takes the HttpName name of the namespace
        Ok(resp
            .namespace
            .and_then(|ns| ns.properties)
            .and_then(|p| p.http_properties)
            .and_then(|h| h.http_name))
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.project.name = %project.name,
        shuttle.project.cluster.arn = %project.config.cluster_arn(),
        shuttle.deployment.image = %image,
    ))]
    pub async fn start_or_update_service(
        &self,
        project: &Project,
        owner: &User,
        project_secret: &str,
        image: &str,
        deployment_id: &str,
        arch: BuildArchitecture,
    ) -> Result<Option<Service>> {
        let (service_registries, load_balancers) = match &project.config {
            ProjectConfig::ALB { .. } => {
                let tg_arn = self
                    .find_or_create_target_group_and_listener_rule(
                        &project.id,
                        &owner.id,
                        &project.name,
                    )
                    .await?;

                tracing::info!(
                    elb.target_group.arn = %tg_arn,
                    "associating target group with fargate service"
                );
                (
                    // Pass an empty vec, rather than None, to unset the cloudmap service if it
                    // existed.
                    Some(vec![]),
                    Some(vec![aws_sdk_ecs::types::LoadBalancer::builder()
                        // TODO: const
                        .container_name("runtime")
                        .container_port(DEFAULT_USER_APP_PORT)
                        .target_group_arn(tg_arn)
                        .build()]),
                )
            }
            ProjectConfig::Pingora {
                cloudmap_service_id,
                ..
            } => {
                let service_arn = self
                    .create_or_retrieve_cloudmap_service(project, cloudmap_service_id.as_deref())
                    .await?;
                (
                    Some(vec![ServiceRegistry::builder()
                        .registry_arn(service_arn)
                        .build()]),
                    // Pass an empty vec, rather than None, to unset the target group if it existed.
                    Some(vec![]),
                )
            }
        };

        // Fetch existing task definitions if any before creating an updated revision.
        let task_def_arns = self.list_task_definitions(&project.id).await?;

        let ecr_arch = match arch {
            BuildArchitecture::x86_64 => aws_sdk_ecs::types::CpuArchitecture::X8664,
            BuildArchitecture::arm64 => aws_sdk_ecs::types::CpuArchitecture::Arm64,
        };

        let task_def_registration = self
            .register_project_task_definition(
                project,
                project_secret,
                &project.config,
                image,
                deployment_id,
                aws_sdk_ecs::types::CpuArchitecture::clone(&ecr_arch),
            )
            .await?;

        info!("Registered task def: {task_def_registration:?}");

        let tags = [
            (tags::USER_PROJECT, project.id.as_ref()),
            (tags::OWNER, project.user_id.as_ref()),
        ]
        .into_iter()
        .map(|(k, v)| EcsTag::builder().key(k).value(v).build())
        .collect::<Vec<_>>();

        let task_def_arn = task_def_registration
            .task_definition
            .expect("task definition to have been returned")
            .task_definition_arn
            .expect("task definition to have an arn");
        let network_conf = {
            let mut vpc_conf = AwsVpcConfiguration::builder();
            for subnet in &*self.config.user_projects_subnets {
                vpc_conf = vpc_conf.subnets(subnet)
            }
            NetworkConfiguration::builder()
                .awsvpc_configuration(
                    vpc_conf
                        .set_security_groups(Some(
                            self.config.user_projects_security_groups.deref().clone(),
                        ))
                        .build()
                        .map_err(Error::from_ecs)?,
                )
                .build()
        };
        let config = create_deployment_configuration(false);
        let capacity_provider_str = if owner.is_pro_trial() {
            "FARGATE"
        } else {
            "FARGATE_SPOT"
        };
        let capacity_provider = CapacityProviderStrategyItemBuilder::default()
            .capacity_provider(capacity_provider_str)
            .weight(100)
            .build()?;

        let service = if self
            .describe_services(&[&project.id], project.config.cluster_arn())
            .await?
            .is_empty()
        {
            let span = tracing::info_span!(
                "ecs.deployment.create_service",
                shuttle.project.id = project.id.as_ref(),
                ecs.task.desired_count = project.config.replicas(),
                ecs.task.capacity_provider = %capacity_provider_str,
                ecs.task.architecture = %ecr_arch
            );
            self.ecs
                .create_service()
                .cluster(project.config.cluster_arn())
                .service_name(project.id.as_ref())
                .propagate_tags(PropagateTags::Service)
                .set_load_balancers(load_balancers)
                .deployment_configuration(config)
                .task_definition(task_def_arn)
                .network_configuration(network_conf)
                .set_service_registries(service_registries)
                .desired_count(project.config.replicas() as i32)
                .capacity_provider_strategy(capacity_provider)
                .set_tags(Some(tags))
                .send()
                .instrument(span)
                .await
                .map_err(Error::from_ecs)?
                .service
        } else {
            let span = tracing::info_span!(
                "ecs.deployment.update_service",
                shuttle.project.id = project.id.as_ref(),
                ecs.task.desired_count = project.config.replicas(),
                ecs.task.capacity_provider = %capacity_provider_str,
                ecs.task.architecture = %ecr_arch
            );
            self.ecs
                .update_service()
                .cluster(project.config.cluster_arn())
                .service(project.id.as_ref())
                .propagate_tags(PropagateTags::Service)
                .set_load_balancers(load_balancers)
                .deployment_configuration(config)
                .force_new_deployment(true)
                .task_definition(task_def_arn)
                .network_configuration(network_conf)
                .set_service_registries(service_registries)
                .desired_count(project.config.replicas() as i32)
                .capacity_provider_strategy(capacity_provider)
                .send()
                .instrument(span)
                .await
                .map_err(Error::from_ecs)?
                .service
        };

        info!("service output: {service:?}");

        // Deregister task defs older than 3 days. This roughly matches how far back ECR images are stored,
        // which is how far back we can provide a "rollback" action.
        // TODO: revisit this when manual rollback turns into an actual feature.
        self.deregister_task_defs(task_def_arns.as_slice(), Some(3))
            .await?;

        Ok(service)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.project.name = %project.name,
        shuttle.project.cluster.arn = %project.config.cluster_arn(),
    ))]
    pub async fn create_or_retrieve_cloudmap_service(
        &self,
        project: &Project,
        cloudmap_service_id: Option<&str>,
    ) -> Result<String> {
        let service_arn = if let Some(cloudmap_service_id) = cloudmap_service_id {
            self.cloudmap_service(cloudmap_service_id)
                .await?
                .service
                .expect("a service to exist")
                .arn
                .expect("the arn of a service to exist")
        } else {
            info!("Creating CloudMap service");
            let (serv, namespace_id) = self
                .create_cloudmap_service(&project.id, &project.user_id)
                .await?;
            let serv = serv.service.expect("a service to exist");
            // Error in case we can't find the namespace name by id. This should never happen since
            // we should have succeeded in creating the Cloudmap service just before, but you never know.
            let Some(ns_name) = self.get_namespace_http_name_by_id(&namespace_id).await? else {
                return Err(Error::Internal(format!(
                    "Couldn't find namespace http name by id {namespace_id}"
                )));
            };
            self.db
                .set_project_cloudmap_ids(
                    &project.id,
                    serv.id.as_ref().expect("the id of the service to exist"),
                    &namespace_id,
                    &ns_name,
                )
                .await?;

            serv.arn.expect("the arn of a service to exist")
        };
        info!("Got a CloudMap service with arn {service_arn}");
        Ok(service_arn)
    }

    /// stop_service but ignore ServiceNotFoundException
    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.project.name = %project.name,
        shuttle.project.cluster.arn = %project.config.cluster_arn(),
    ))]
    pub async fn stop_service_if_exists(&self, project: &Project) -> Result<Option<Service>> {
        let r = self.stop_service(project).await;
        if let Err(Error::Ecs(aws_sdk_ecs::Error::ServiceNotFoundException(_))) = r {
            return Ok(None);
        }
        r
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
        shuttle.project.name = %project.name,
        shuttle.project.cluster.arn = %project.config.cluster_arn(),
    ))]
    pub async fn stop_service(&self, project: &Project) -> Result<Option<Service>> {
        let service = self
            .ecs
            .update_service()
            .cluster(project.config.cluster_arn())
            .service(project.id.as_ref())
            .deployment_configuration(create_deployment_configuration(true))
            .desired_count(0)
            .send()
            .await
            .map_err(Error::from_ecs)?
            .service;
        info!("service output: {service:?}");

        Ok(service)
    }

    /// Delete a project's ECS service, then launch a background job to delete the associated
    /// cloudmap service.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.project.cluster.arn = %cluster_arn,
    ))]
    pub async fn delete_service_if_exists(
        &self,
        project_id: &ProjectId,
        cloudmap_service_id: Option<String>,
        cluster_arn: &str,
    ) -> Result<()> {
        match self
            .ecs
            .delete_service()
            .cluster(cluster_arn)
            .service(project_id.as_ref())
            .force(true)
            .send()
            .await
        {
            Ok(_) => {
                // This seems to happen even when the service does not exist
                info!("Deleted ECS service");
            }
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_service_not_found_exception()) =>
            {
                info!("ECS service not found, nothing to delete");
            }
            Err(e) => {
                return Err(Error::from_ecs(e));
            }
        }
        info!("Deregistering any remaining task definitions");
        self.deregister_task_defs(
            self.list_task_definitions(project_id).await?.as_slice(),
            None,
        )
        .await?;

        let Some(cloudmap_service_id) = cloudmap_service_id else {
            return Ok(());
        };

        self.start_cloudmap_service_deletion(project_id, cloudmap_service_id, cluster_arn)
            .await?;

        Ok(())
    }

    /// Launch a background job to delete an ECS service's associated cloudmap service.
    #[instrument(skip_all, fields(
        shuttle.project.id = project_id.as_ref(),
        shuttle.project.cloudmap.service.id = %cloudmap_service_id,
        shuttle.project.cluster.arn = cluster_arn,
    ))]
    pub async fn start_cloudmap_service_deletion(
        &self,
        project_id: &ProjectId,
        cloudmap_service_id: String,
        cluster_arn: &str,
    ) -> Result<()> {
        let current_span = Span::current();
        let cloudmap_delete_span = info_span!(
            parent: None,
            "delete_cloudmap_service",
            "shuttle.project.cluster.arn" = %cluster_arn,
            "shuttle.project.id" = %project_id,
        );
        cloudmap_delete_span.follows_from(current_span);
        info!(%cloudmap_service_id, "Deleting the cloudmap service");

        let orchestrator = self.clone();
        let delete_fut = async move {
            // We need to do a long poll until the service is drained.
            // We'll be waiting 5 minutes at most, polling every minute.
            tokio::time::sleep(Duration::from_secs(20)).await; // give some initial time for the service to drain
            let mut retry = 5;
            while retry > 0 {
                match orchestrator
                    .servicediscovery
                    .delete_service()
                    .id(&cloudmap_service_id)
                    .send()
                    .await
                {
                    Ok(_) => {
                        info!(%cloudmap_service_id, "Deleted the cloudmap service");
                        break;
                    }
                    Err(e)
                        if e.as_service_error()
                            .is_some_and(|e| e.is_service_not_found()) =>
                    {
                        info!(%cloudmap_service_id, "Cloudmap service did not exist");
                        break;
                    }
                    Err(e) if e.as_service_error().is_some_and(|e| e.is_resource_in_use()) => {
                        info!(
                            %cloudmap_service_id,
                            %retry,
                            "cloudmap service still in use, trying again soon"
                        );
                    }
                    Err(e) => {
                        error!(
                            error = &e as &dyn std::error::Error,
                            %cloudmap_service_id,
                            "error deleting cloudmap service"
                        );
                        break;
                    }
                }

                retry -= 1;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
        .instrument(cloudmap_delete_span);

        if let Err(err) = self.bg.try_start_task(delete_fut).await {
            error!(
                error = %err,
                "couldn't start deletion task"
            );
            return Err(Error::Internal(err));
        };

        Ok(())
    }

    /// Checks the ECS status of up to 10 services at a time.
    pub async fn describe_services(
        &self,
        project_ids: &[&ProjectId],
        cluster_arn: &str,
    ) -> Result<Vec<Service>> {
        let output = self
            .ecs
            .describe_services()
            .cluster(cluster_arn)
            .set_services(Some(
                project_ids.iter().map(|p_id| p_id.to_string()).collect(),
            ))
            .send()
            .await
            .map_err(Error::from_ecs)?;

        Ok(output.services.unwrap_or_default())
    }

    // Use this if we assume the cluster has enough capacity
    // to host any new project deployment.
    pub fn pick_cluster_from_config(&self) -> String {
        self.config.user_projects_cluster_arn.clone()
    }

    pub fn shuttlings_concurrent_deployments_limit(&self) -> u32 {
        self.config.shuttlings_concurrent_deployments_limit
    }

    /// Try to fetch the target group and listener rule for this project. If it doesn't exist, try
    /// to create it, as well as a default listener rule, returning the target group arn.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.target_group.arn
    ))]
    pub async fn find_or_create_target_group_and_listener_rule(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        project_name: &str,
    ) -> Result<String> {
        let Some((alb_arn, subdomain_name)) = self.find_tagged_alb(user_id).await? else {
            return Err(ApiError::internal("failed to find ALB for growth user").into());
        };

        let tg_arn = match self.find_target_group(project_id, user_id).await? {
            Some(arn) => arn,
            // No target group exists for this project, create one.
            None => self.create_target_group(project_id, user_id).await?,
        };

        Span::current().record("elb.target_group.arn", &tg_arn);

        // This is the default domain that will be used for each project that gets attached to an
        // ALB, with a subdomain decided on by the team that owns the ALB.
        let default_domain = format!(
            "{}.{}.{}",
            project_name, subdomain_name, self.config.user_projects_public_fqdn
        );

        self.find_or_create_listener_rule(
            Some(&alb_arn),
            &tg_arn,
            project_id,
            user_id,
            &default_domain,
        )
        .await?;

        if self.db.get_domain_by_fqdn(&default_domain).await?.is_none() {
            self.db
                .create_domain(&default_domain, project_id, None, true)
                .await?;
        };

        Ok(tg_arn)
    }

    /// Try to fetch the target group for this project. If it doesn't exist, try to create it, as
    /// well as a default listener rule, returning the target group arn.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.target_group.arn
    ))]
    async fn find_target_group(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
    ) -> Result<Option<String>> {
        let tg_arn = match self
            .elb
            .describe_target_groups()
            // A TG name cannot contain underscores, so replace it with a hyphen.
            .names(project_id.as_ref().replace("_", "-"))
            .send()
            .await
        {
            Ok(res) => res
                .target_groups
                .unwrap_or_default()
                .iter()
                .filter_map(|tg| tg.target_group_arn.clone())
                .next(),
            Err(err) => match err.into_service_error() {
                DescribeTargetGroupsError::TargetGroupNotFoundException(_) => None,
                other => {
                    return Err(
                        ApiError::internal_safe("failed to describe target groups", other).into(),
                    );
                }
            },
        };

        Ok(tg_arn)
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
    ))]
    async fn create_target_group(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
    ) -> Result<String> {
        let tg = self
            .elb
            .create_target_group()
            // A TG name cannot contain underscores, so replace it with a hyphen.
            .name(project_id.as_ref().replace("_", "-"))
            .healthy_threshold_count(3)
            .health_check_interval_seconds(10)
            .health_check_timeout_seconds(5)
            .health_check_path("/".to_string())
            .health_check_protocol(ProtocolEnum::Http)
            .health_check_port(DEFAULT_RUNTIME_HEALTHZ_PORT.to_string())
            .target_type(TargetTypeEnum::Ip)
            .vpc_id(&self.config.vpc_id)
            .protocol(ProtocolEnum::Http)
            .port(DEFAULT_USER_APP_PORT)
            .set_tags(Some(
                [
                    (tags::USER_PROJECT, project_id.as_ref()),
                    (tags::OWNER, user_id.as_ref()),
                ]
                .into_iter()
                .map(|(k, v)| {
                    aws_sdk_elasticloadbalancingv2::types::Tag::builder()
                        .key(k)
                        .value(v)
                        .build()
                })
                .collect::<Vec<_>>(),
            ))
            .send()
            .await
            .map_err(Error::from_elb)?;

        let Some(tg_arn) = tg
            .target_groups()
            .first()
            .and_then(|tg| tg.target_group_arn.clone())
        else {
            return Err(ApiError::internal("failed to create ALB target group for project").into());
        };

        Ok(tg_arn)
    }

    /// Try to fetch the listener rule for this project. If it doesn't exist, try to create it.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.target_group.arn = tg_arn,
        elb.loadbalancer.arn = alb_arn,
    ))]
    async fn find_or_create_listener_rule(
        &self,
        alb_arn: Option<&str>,
        tg_arn: &str,
        project_id: &ProjectId,
        user_id: &UserId,
        hostname: &str,
    ) -> Result<()> {
        let listener_arn = self
            .find_listener(alb_arn, user_id, &ProtocolEnum::Https)
            .await?;

        let rules = self.find_listener_rules(&listener_arn).await?;

        // Check if a rule with a hostname condition matching the default hostname exists.
        let rule_exists = rules.iter().any(|rule| {
            rule.conditions()
                .iter()
                .flat_map(|condition| condition.values())
                .any(|value| value == hostname)
        });

        if !rule_exists {
            // Listener rule for default domain does not exist, create it.
            let priority = get_next_priority(&rules);

            self.create_default_listener_rule(
                project_id,
                user_id,
                tg_arn,
                &listener_arn,
                hostname,
                priority,
            )
            .await?;
        };

        Ok(())
    }

    /// Try to find an ALB listener for a user, by the User AWS tag.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        elb.loadbalancer.arn,
    ))]
    pub async fn find_listener(
        &self,
        alb_arn: Option<&str>,
        user_id: &UserId,
        protocol: &ProtocolEnum,
    ) -> Result<String> {
        let alb_arn = if let Some(alb_arn) = alb_arn {
            alb_arn.to_string()
        } else {
            let (alb_arn, _) = self
                .find_tagged_alb(user_id)
                .await?
                .ok_or_else(|| ApiError::internal("failed to find ALB for user"))?;

            alb_arn
        };

        Span::current().record("elb.loadbalancer.arn", &alb_arn);

        let listener_arns = self
            .elb
            .describe_listeners()
            .load_balancer_arn(alb_arn)
            .send()
            .await
            .map_err(|err| ApiError::internal_safe("failed to describe listeners", err))?
            .listeners
            .unwrap_or_default()
            .iter()
            .filter(|listener| listener.protocol.as_ref() == Some(protocol))
            .filter_map(|listener| listener.listener_arn.clone())
            .collect();

        self.find_tagged_elb_resource(listener_arns, user_id.as_ref())
            .await
            .ok_or_else(|| ApiError::internal("failed to find listener for growth user").into())
    }

    /// Try to find all the HTTPS listener rules that exist for a given listener.
    #[instrument(skip_all, fields(
        elb.listener.arn = listener_arn,
    ))]
    pub async fn find_listener_rules(&self, listener_arn: &str) -> Result<Vec<Rule>> {
        let rules = self
            .elb
            .describe_rules()
            .listener_arn(listener_arn)
            .send()
            .await
            .map_err(|err| ApiError::internal_safe("failed to describe listener rules", err))?
            .rules
            .unwrap_or_default();

        Ok(rules)
    }

    /// Create a listener rule for a given listener with a hostname condition, then insert the
    /// hostname as a domain in the database for the given project.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.rule.hostname = host_name,
        elb.rule.priority = priority,
        elb.listener.arn = listener_arn,
        elb.target_group.arn = tg_arn,
    ))]
    async fn create_default_listener_rule(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        tg_arn: &str,
        listener_arn: &str,
        host_name: &str,
        priority: i32,
    ) -> Result<()> {
        tracing::info!(
            elb.listener_rule.hostname = %host_name,
            "creating listener rule with hostname condition"
        );

        let rules = self.find_listener_rules(listener_arn).await?;

        let priority = get_next_priority(&rules);

        let condition = RuleCondition::builder()
            .field("host-header")
            .host_header_config(
                HostHeaderConditionConfigBuilder::default()
                    .values(host_name)
                    .build(),
            )
            .build();

        let action = aws_sdk_elasticloadbalancingv2::types::Action::builder()
            .forward_config(
                ForwardActionConfig::builder()
                    .target_groups(
                        TargetGroupTuple::builder()
                            .target_group_arn(tg_arn)
                            .weight(1)
                            .build(),
                    )
                    .target_group_stickiness_config(
                        TargetGroupStickinessConfig::builder()
                            .enabled(false)
                            .build(),
                    )
                    .build(),
            )
            .r#type(ActionTypeEnum::Forward)
            .build();

        self.try_create_listener_rule(
            listener_arn,
            project_id,
            user_id,
            condition,
            action,
            priority,
        )
        .await?;

        Ok(())
    }

    /// Delete the associated target group for a project if it exists, as well as any related
    /// listener rules.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
    ))]
    pub async fn delete_target_group_and_rules_if_exists(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
    ) -> Result<()> {
        let Some(tg_arn) = self.find_target_group(project_id, user_id).await? else {
            // No TG found for this user, continue.
            return Ok(());
        };

        // This scenario is unlikely, but could lead to a dangling target group and listener
        // rules. However, if we can't find the ALB, we can't find the listener rules, and without
        // deleting them, we can't delete the TG. A target group is named by project ID, and all
        // listener rules forward a target group, so we should be able to manually debug this if we
        // see the below error.
        let Some((alb_arn, _)) = self.find_tagged_alb(user_id).await? else {
            let err =
                ApiError::internal("failed to find ALB for growth user, but found target group");
            tracing::error!(
                error = &err as &dyn std::error::Error,
                shuttle.user.id = %user_id,
                shuttle.project.id = %project_id,
                "can't delete target group for growth user, failed to find ALB"
            );
            return Ok(());
        };

        // Delete the listener rules that forward to the project target group first, which unblocks
        // deletion of the target group.
        self.delete_target_listener_rules(&alb_arn, user_id, &tg_arn)
            .await?;

        self.elb
            .delete_target_group()
            .target_group_arn(tg_arn)
            .send()
            .await
            .map_err(Error::from_elb)?;

        Ok(())
    }

    /// Delete HTTPS listener rules for an ALB, found by the User aws tag, with the given target
    /// group as its forward action target, found by the target group arn.
    #[instrument(skip_all, fields(
        shuttle.user.id = %user_id,
        elb.loadbalancer.arn = alb_arn,
    ))]
    async fn delete_target_listener_rules(
        &self,
        alb_arn: &str,
        user_id: &UserId,
        tg_arn: &str,
    ) -> Result<()> {
        let listener_arn = self
            .find_listener(Some(alb_arn), user_id, &ProtocolEnum::Https)
            .await?;
        let rules = self.find_listener_rules(&listener_arn).await?;

        for rule in rules {
            let Some(rule_arn) = rule.rule_arn() else {
                continue;
            };

            // Delete all listener rules that forward to the given target group arn, skip the
            // default rule.
            // NOTE: we assume that there is only one action per rule, and we assume that each
            // forward config only has one target group assigned. This is true at the time of
            // writing.
            // TODO: make this more robust for future changes? Would we ever have more than one
            // action or target group?
            if !rule.is_default.unwrap_or(false)
                && rule
                    .actions()
                    .first()
                    .and_then(|action| {
                        action.forward_config().and_then(|forward_config| {
                            forward_config
                                .target_groups()
                                .first()
                                .and_then(|tg| tg.target_group_arn())
                        })
                    })
                    .is_some_and(|arn| arn == tg_arn)
            {
                self.delete_listener_rule(rule_arn).await?;
            }
        }

        Ok(())
    }

    /// Delete ELB listener rule by rule arn.
    #[instrument(skip_all, fields(
        elb.rule.arn = rule_arn,
    ))]
    pub async fn delete_listener_rule(&self, rule_arn: &str) -> Result<()> {
        self.elb
            .delete_rule()
            .rule_arn(rule_arn)
            .send()
            .instrument(tracing::info_span!(
                "delete_listener_rule",
                elb.rule.arn = rule_arn
            ))
            .await
            .map_err(Error::from_elb)?;

        Ok(())
    }

    /// Find a customer's alb by the `User` tag, with the value being a user ID. Then, extract the
    /// subdomain name from the ALB tags, returning the ALB arn and the subdomain name.
    #[instrument(skip(self))]
    async fn find_tagged_alb(&self, user_id: &UserId) -> Result<Option<(String, String)>> {
        let alb_arns = self
            .elb
            .describe_load_balancers()
            .send()
            .await
            .map_err(|err| ApiError::internal_safe("failed to describe target groups", err))?
            .load_balancers
            .unwrap_or_default()
            .iter()
            .filter_map(|lb| lb.load_balancer_arn.clone())
            .collect();

        let tag_descriptions = self
            .elb
            .describe_tags()
            .set_resource_arns(Some(alb_arns))
            .send()
            .await
            .map_err(Error::from_elb)?
            .tag_descriptions
            .unwrap_or_default();

        for tag_description in tag_descriptions {
            let Some(resource_arn) = tag_description.resource_arn else {
                continue;
            };
            let mut has_target_value = false;
            let mut subdomain_name = None;

            let Some(tags) = tag_description.tags else {
                continue;
            };

            for tag in tags {
                if tag.value.as_deref() == Some(user_id.as_ref()) {
                    has_target_value = true;
                }

                if tag.key.as_deref() == Some(tags::SUBDOMAIN) {
                    subdomain_name = tag.value;
                }
            }

            if has_target_value {
                let Some(subdomain_name) = subdomain_name else {
                    tracing::error!("found user id tag for ALB, but not subdomain tag");
                    return Ok(None);
                };
                return Ok(Some((resource_arn, subdomain_name)));
            }
        }

        Ok(None)
    }

    #[instrument(skip(self))]
    async fn find_tagged_elb_resource(
        &self,
        resource_arns: Vec<String>,
        tag_value: &str,
    ) -> Option<String> {
        let tags = self
            .elb
            .describe_tags()
            .set_resource_arns(Some(resource_arns))
            .send()
            .await
            .ok()?
            .tag_descriptions
            .unwrap_or_default();

        for tag in tags {
            let resource_arn = tag.resource_arn?;
            if tag
                .tags?
                .iter()
                .any(|t| t.value.as_deref() == Some(tag_value))
            {
                return Some(resource_arn);
            }
        }
        None
    }

    /// Create a default response listener rule for HTTP-01 ACME challenges.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        shuttle.acme.challenge_token = %token,
        elb.loadbalancer.arn,
    ))]
    pub async fn create_acme_listener_rule(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        token: &str,
        key_authorization: &str,
    ) -> Result<Option<String>> {
        let listener_arn = self
            .find_listener(None, user_id, &ProtocolEnum::Http)
            .await?;

        let rules = self.find_listener_rules(&listener_arn).await?;

        let priority = get_next_priority(&rules);

        let path = format!("/.well-known/acme-challenge/{token}");

        tracing::info!(
            elb.listener_rule.path_pattern = %path,
            "creating ACME HTTP-01 challenge listener rule with path pattern condition"
        );

        let condition = RuleCondition::builder()
            .field("path-pattern")
            .path_pattern_config(
                PathPatternConditionConfigBuilder::default()
                    .values(path)
                    .build(),
            )
            .build();

        let action = aws_sdk_elasticloadbalancingv2::types::Action::builder()
            .fixed_response_config(
                FixedResponseActionConfig::builder()
                    .message_body(key_authorization)
                    .content_type("text/plain")
                    .status_code("200")
                    .build(),
            )
            .r#type(ActionTypeEnum::FixedResponse)
            .build();
        let rule = self
            .try_create_listener_rule(
                &listener_arn,
                project_id,
                user_id,
                condition,
                action,
                priority,
            )
            .await?;

        Ok(rule)
    }

    /// Create a listener rule for a given listener with a given action, condition and priority,
    /// that retries if the rule priority is already in use, to avoid a race condition when creating
    /// multiple rules concurrently.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.loadbalancer.arn,
        elb.rule.priority = priority,
    ))]
    pub async fn try_create_listener_rule(
        &self,
        listener_arn: &str,
        project_id: &ProjectId,
        user_id: &UserId,
        condition: RuleCondition,
        action: aws_sdk_elasticloadbalancingv2::types::Action,
        priority: i32,
    ) -> Result<Option<String>> {
        let mut iterations = 0;
        let mut delay = Duration::from_secs(2);
        loop {
            match self
                .elb
                .create_rule()
                .listener_arn(listener_arn)
                .conditions(condition.clone())
                .actions(action.clone())
                .priority(priority + iterations)
                .set_tags(Some(
                    [
                        (tags::USER_PROJECT, project_id.as_ref()),
                        (tags::OWNER, user_id.as_ref()),
                    ]
                    .into_iter()
                    .map(|(k, v)| {
                        aws_sdk_elasticloadbalancingv2::types::Tag::builder()
                            .key(k)
                            .value(v)
                            .build()
                    })
                    .collect::<Vec<_>>(),
                ))
                .send()
                .await
            {
                Ok(rule) => {
                    return Ok(rule.rules().first().and_then(|rule| rule.rule_arn.clone()));
                }
                Err(err)
                    if err
                        .as_service_error()
                        .is_some_and(|err| err.is_priority_in_use_exception()) =>
                {
                    iterations += 1;
                    delay *= 2;
                    if iterations >= 5 {
                        return Err(Error::from_elb(err));
                    }
                    tracing::debug!(
                        elb.rule.priority = priority,
                        iterations,
                        delay = delay.as_secs(),
                        "elb rule priority is already in use, retrying with higher priority"
                    );
                    tokio::time::sleep(delay).await;
                }
                Err(err) => {
                    return Err(Error::from_elb(err));
                }
            };
        }
    }

    /// If an acm cert arn is not included, import a cert into ACM, associate the cert with the
    /// owner's ALB HTTPS listener, before registering a listener rule with a hostname condition
    /// matching the cert subject.
    ///
    /// If an ACM cert arn is included, we pass it to the ACM SDK import call, which allows us to
    /// update the old cert in place, without creating a new ACM resource. That also means we don't
    /// need to create a listener rule or attach the cert to a listener, because this is already
    /// done.
    /// NOTE: the import certificate ACM API call has a quota of 1 RPS.
    #[instrument(skip_all, fields(
        shuttle.project.id = project_id.as_ref(),
        shuttle.user.id = user_id.as_ref(),
        shuttle.domain.fqdn = cpk.subject(),
    ))]
    pub async fn upsert_cert_and_register_listener(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        cpk: &ChainAndPrivateKey,
        acm_cert_arn: Option<String>,
    ) -> Result<String> {
        let cert_arn = self
            .upsert_certificate_to_acm(project_id, user_id, cpk, acm_cert_arn.clone())
            .await?
            .ok_or_else(|| ApiError::internal("failed to export certificate to ACM"))?;

        // The arn of an existing cert was not passed to this function, we are creating a new one,
        // so we need to associate with a listener and create a new listener rule.
        if acm_cert_arn.is_none() {
            let https_listener_arn = self
                .find_listener(None, user_id, &ProtocolEnum::Https)
                .await?;

            self.associate_acm_cert_with_listener(&cert_arn, &https_listener_arn)
                .await?;

            let tg_arn = self
                .find_target_group(project_id, user_id)
                .await?
                .ok_or_else(|| ApiError::internal("failed to find target group for project"))?;

            let rules = self.find_listener_rules(&https_listener_arn).await?;

            // Only create listener rule if it doesn't already exist.
            let rule_exists = rules.iter().any(|rule| {
                rule.conditions()
                    .iter()
                    .flat_map(|condition| condition.values())
                    .any(|value| value == &cpk.subject())
            });

            if !rule_exists {
                let priority = get_next_priority(&rules);

                let condition = RuleCondition::builder()
                    .field("host-header")
                    .host_header_config(
                        HostHeaderConditionConfigBuilder::default()
                            .values(cpk.subject())
                            .build(),
                    )
                    .build();

                let action = aws_sdk_elasticloadbalancingv2::types::Action::builder()
                    .forward_config(
                        ForwardActionConfig::builder()
                            .target_groups(
                                TargetGroupTuple::builder()
                                    .target_group_arn(tg_arn)
                                    .weight(1)
                                    .build(),
                            )
                            .target_group_stickiness_config(
                                TargetGroupStickinessConfig::builder()
                                    .enabled(false)
                                    .build(),
                            )
                            .build(),
                    )
                    .r#type(ActionTypeEnum::Forward)
                    .build();

                self.try_create_listener_rule(
                    &https_listener_arn,
                    project_id,
                    user_id,
                    condition,
                    action,
                    priority,
                )
                .await?;
            }
        }

        Ok(cert_arn)
    }

    /// Imports a certificate into ACM if no cert arn is passed. If a cert arn is passed in the
    /// call, the import operation will update the existing cert resource in place.
    /// NOTE: the import certificate ACM API call has a quota of 1 RPS.
    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.user.id = %user_id,
        elb.loadbalancer.arn,
    ))]
    pub async fn upsert_certificate_to_acm(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        cpk: &ChainAndPrivateKey,
        cert_arn: Option<String>,
    ) -> Result<Option<String>> {
        let (first_cert, _) = cpk.pop_left_from_chain();

        // Tags cannot be included in the request on re-import.
        let tags = if cert_arn.is_none() {
            Some(
                [
                    (tags::USER_PROJECT, project_id.as_ref()),
                    (tags::OWNER, user_id.as_ref()),
                    (tags::DOMAIN, &cpk.subject()),
                ]
                .into_iter()
                .map(|(k, v)| {
                    aws_sdk_acm::types::Tag::builder()
                        .key(k)
                        .value(v)
                        .build()
                        .expect("key field should be set")
                })
                .collect::<Vec<_>>(),
            )
        } else {
            None
        };

        // NOTE: the import certificate ACM API call has a quota of 1 RPS.
        // TODO: send import requests into a queue that can slowly export certs and retry on 429.
        let cert_arn = self
            .acm
            .import_certificate()
            .set_certificate_arn(cert_arn)
            .certificate(Blob::new(first_cert.to_pem().unwrap()))
            .certificate_chain(Blob::new(cpk.full_chain.as_bytes()))
            .private_key(Blob::new(cpk.private_key.as_bytes()))
            .set_tags(tags)
            .send()
            .await
            .map_err(Error::from_acm)?;

        Ok(cert_arn.certificate_arn)
    }

    #[instrument(skip_all, fields(
        acm.cert.arn = cert_arn,
        elb.listener.arn = https_listener_arn,
    ))]
    pub async fn associate_acm_cert_with_listener(
        &self,
        cert_arn: &str,
        https_listener_arn: &str,
    ) -> Result<()> {
        self.elb
            .add_listener_certificates()
            .listener_arn(https_listener_arn)
            .certificates(
                aws_sdk_elasticloadbalancingv2::types::Certificate::builder()
                    .certificate_arn(cert_arn)
                    .build(),
            )
            .send()
            .await
            .map_err(Error::from_elb)?;

        Ok(())
    }

    /// Find associated certificates for a project that have an ACM cert arn set, dissociate them
    /// from the owners ALB listener, and delete them from ACM.
    #[instrument(skip_all, fields(
        shuttle.project.id = project_id.as_ref(),
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn delete_project_acm_certificates_if_exists(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
    ) -> Result<()> {
        let acm_cert_arns = self
            .db
            .get_project_certs(project_id)
            .await?
            .into_iter()
            .filter_map(|cert| cert.acm_cert_arn)
            .collect::<Vec<_>>();

        if acm_cert_arns.is_empty() {
            return Ok(());
        }

        let listener_arn = self
            .find_listener(None, user_id, &ProtocolEnum::Https)
            .await?;

        // Dissociate the certs with the customers HTTPS listener.
        self.dissociate_acm_certs_with_listener_and_delete(&listener_arn, &acm_cert_arns, user_id)
            .await?;

        Ok(())
    }

    /// Detach input certificates from a given listener, and delete the certificates from ACM.
    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn dissociate_acm_certs_with_listener_and_delete(
        &self,
        listener_arn: &str,
        cert_arns: &[String],
        user_id: &UserId,
    ) -> Result<()> {
        tracing::info!(?cert_arns, "dissociating and deleting ACM certs");

        self.elb
            .remove_listener_certificates()
            .listener_arn(listener_arn)
            .set_certificates(Some(
                cert_arns
                    .iter()
                    .map(|arn| {
                        aws_sdk_elasticloadbalancingv2::types::Certificate::builder()
                            .certificate_arn(arn)
                            .build()
                    })
                    .collect(),
            ))
            .send()
            .await
            .map_err(Error::from_elb)?;

        for cert_arn in cert_arns {
            self.delete_acm_certificate(cert_arn).await?;
            // Short sleep to avoid hitting API quota.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        Ok(())
    }

    /// Delete a certificate in ACM by ARN, retrying the operation if the cert is considered still
    /// in use, since dissociating a cert with an ALB takes a few seconds.
    /// NOTE: the delete cert ACM API call has an API quota of 10 RPS.
    #[instrument(skip_all, fields(
        acm.cert.arn = %cert_arn,
    ))]
    async fn delete_acm_certificate(&self, cert_arn: &str) -> Result<()> {
        let mut iterations = 0;
        // Sleep duration in seconds.
        let sleep_duration = 5;
        loop {
            iterations += 1;

            match self
                .acm
                .delete_certificate()
                .certificate_arn(cert_arn)
                .send()
                .await
            {
                Ok(_) => {
                    return Ok(());
                }
                Err(err)
                    if err
                        .as_service_error()
                        .is_some_and(|e| e.is_resource_not_found_exception()) =>
                {
                    return Ok(());
                }
                Err(err)
                    if err
                        .as_service_error()
                        .is_some_and(|e| e.is_resource_in_use_exception()) =>
                {
                    if iterations >= 5 {
                        return Err(Error::from_acm(err));
                    }
                    tracing::debug!(
                        acm.cert.arn = %cert_arn,
                        iterations,
                        "acm cert is still in use, retrying"
                    );
                    tokio::time::sleep(Duration::from_secs(iterations * sleep_duration)).await;
                }
                Err(err) => {
                    return Err(Error::from_acm(err));
                }
            }
        }
    }
}

pub fn create_deployment_configuration(scale_to_zero: bool) -> DeploymentConfiguration {
    // Enable the circuit breaker for project deployments, so bad deployments aren't
    // perpetually restarted by the ECS scheduler. With a desired count of 1, a task will
    // restart 3 times before rolling back. For more information, see:
    // https://docs.aws.amazon.com/AmazonECS/latest/developerguide/deployment-circuit-breaker.html#failure-threshold
    let circuit_breaker = DeploymentCircuitBreaker::builder()
        .enable(true)
        .rollback(true)
        .build();

    DeploymentConfiguration::builder()
        .set_deployment_circuit_breaker(Some(circuit_breaker))
        // allow scale down to 0% when stopping the service
        .minimum_healthy_percent(if scale_to_zero { 0 } else { 100 })
        // allows the next task to launch before stopping the previous one (when desired_count is 1)
        .maximum_percent(200)
        .build()
}

/// Find the next available priority for a listener rule, assuming each new rule added to a listener
/// is incremented by one from the previous highest priority.
fn get_next_priority(rules: &[Rule]) -> i32 {
    let max_priority = rules
        .iter()
        .filter_map(|rule| rule.priority.as_ref())
        .filter_map(|p| p.parse::<i32>().ok())
        .max()
        .unwrap_or(1);

    // A rule priority has to be between 1 and 50000.
    std::cmp::min(max_priority + 1, 50000)
}
