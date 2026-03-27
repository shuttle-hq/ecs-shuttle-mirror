use std::net::IpAddr;
use std::net::SocketAddr;

use async_trait::async_trait;
use aws_sdk_servicediscovery::types::HttpInstanceSummary;
use aws_sdk_servicediscovery::{
    types::error::builders::InstanceNotFoundBuilder, Client as CloudmapClient,
};

use super::{EcsHostResolution, EcsHostResolver, ResolutionError, RouteResolver};

const DEFAULT_USER_APP_PORT: u16 = 3000;

pub struct CloudmapHostResolver<RouteStore> {
    routes: RouteStore,
    cloudmap: CloudmapClient,
}

impl<RouteStore: RouteResolver> CloudmapHostResolver<RouteStore> {
    pub fn new(client: CloudmapClient, routes: RouteStore) -> Self {
        Self {
            routes,
            cloudmap: client,
        }
    }
}

#[async_trait]
impl<RouteStore: RouteResolver> EcsHostResolver for CloudmapHostResolver<RouteStore> {
    async fn resolve_host(&self, host: &str) -> Result<EcsHostResolution, ResolutionError> {
        tracing::trace!("Resolving host");

        let Some(route) = self.routes.get_domain_route(host).await? else {
            return Ok(EcsHostResolution::Unresolvable);
        };

        tracing::trace!(?route, "Found route");

        let Some(ns) = route.cloudmap_namespace_name else {
            tracing::trace!(?route, "No CM namespace found in route");
            return Ok(EcsHostResolution::Unresolvable);
        };

        // Fetch the instance using Cloudmap for the given host
        let instances = self
            .cloudmap
            .discover_instances()
            .namespace_name(&ns)
            .service_name(&route.project_id)
            // TODO: enable again once we've enabled Cloudmap health check status
            // .health_status(aws_sdk_servicediscovery::types::HealthStatusFilter::Healthy)
            // TODO: revisit to maybe check more than just one result
            .max_results(1)
            .send()
            .await
            .map_err(|error| {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "Couldn't get instance(s) from service discovery"
                );
                ResolutionError::Cloudmap(error.into())
            })?;

        tracing::trace!(?instances, "Got instances");

        let address = if cfg!(not(feature = "local")) {
            instances
                .instances()
                .first()
                .and_then(HttpInstanceSummary::attributes)
                .and_then(|attr| attr.get("AWS_INSTANCE_IPV4"))
                .and_then(|ipv4| ipv4.parse::<IpAddr>().ok())
                .map(|ipv4| SocketAddr::from((ipv4, DEFAULT_USER_APP_PORT)))
        } else {
            // Locally we receive the socket address of the runtime container of a deployed
            // project as the `instance_id` in the CloudMap output.
            // TODO: figure out if this is a LocalStack bug, and if so if there is a workaround
            instances
                .instances()
                .first()
                .ok_or::<ResolutionError>(
                    aws_sdk_servicediscovery::Error::InstanceNotFound(
                        InstanceNotFoundBuilder::default().build(),
                    )
                    .into(),
                )?
                .instance_id
                .as_ref()
                .and_then(|value| value.parse::<SocketAddr>().ok())
        };

        tracing::trace!(?address, "Resolved service name");

        Ok(EcsHostResolution::Resolved {
            address,
            project_id: route.project_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use aws_sdk_servicediscovery::config::{
        BehaviorVersion, Config as CloudmapClientConfig, Credentials as CloudmapClientCredentials,
        Region as AWSRegion,
    };
    use aws_smithy_runtime::client::http::test_util::{ReplayEvent, StaticReplayClient};
    use http::{Request as HttpRequest, Response as HttpResponse};
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_backends_internal::models::state::DomainRoute;
    use tokio::sync::Mutex;

    use super::{
        async_trait, CloudmapClient, CloudmapHostResolver, EcsHostResolution, EcsHostResolver,
        RouteResolver, SocketAddr,
    };
    use crate::resolver::ResolutionError;

    #[derive(Debug)]
    struct MockRouteResolver(Mutex<Vec<DomainRoute>>);

    #[async_trait]
    impl RouteResolver for MockRouteResolver {
        async fn get_domain_route(&self, _: &str) -> Result<Option<DomainRoute>, ResolutionError> {
            Ok(self.0.lock().await.pop())
        }
    }

    impl<Routes: IntoIterator<Item = DomainRoute>> From<Routes> for MockRouteResolver {
        fn from(routes: Routes) -> Self {
            Self(Mutex::new(routes.into_iter().collect()))
        }
    }

    #[fixture]
    fn credentials() -> CloudmapClientCredentials {
        CloudmapClientCredentials::new(
            "shuttle-proxy-tests",
            "shuttle-proxy-tests",
            Some("shuttle-proxy-tests".into()),
            None,
            "shuttle-proxy-tests",
        )
    }

    #[fixture]
    fn resolver(credentials: CloudmapClientCredentials) -> CloudmapHostResolver<MockRouteResolver> {
        let discover_instances = ReplayEvent::new(
            HttpRequest::builder()
                .method("POST")
                .uri("https://data-servicediscovery.eu-west-2.amazonaws.com/")
                .body(
                    serde_json::json!({
                        "NamespaceName": "app.testing.shuttle.internal",
                        "ServiceName": "proj_0000000000000000000TESTING",
                    })
                    .to_string()
                    .into(),
                )
                .unwrap(),
            HttpResponse::builder()
                .status(200)
                .body(
                    serde_json::json!({
                      "Instances": [
                        {
                          "Attributes": {
                            "AVAILABILITY_ZONE": "eu-west-2b",
                            "AWS_INIT_HEALTH_STATUS": "UNHEALTHY",
                            "AWS_INSTANCE_IPV4": std::net::Ipv4Addr::LOCALHOST,
                            "ECS_CLUSTER_NAME": "testing-user-cluster-fargate-1",
                            "ECS_SERVICE_NAME": "proj_0000000000000000000TESTING",
                            "ECS_TASK_DEFINITION_FAMILY": "proj_0000000000000000000TESTING",
                            "REGION": "eu-west-2"
                          },
                          "HealthStatus": "UNKNOWN",
                          "InstanceId": "7945a3294f6649f7b2769c0ed9149701",
                          "NamespaceName": "app.testing.shuttle.internal",
                          "ServiceName": "proj_0000000000000000000TESTING",
                        }
                      ],
                      "InstancesRevision": 1,
                    })
                    .to_string()
                    .into(),
                )
                .unwrap(),
        );

        let replay_client = StaticReplayClient::new(vec![discover_instances]);

        let config = CloudmapClientConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .credentials_provider(credentials)
            .region(AWSRegion::new("eu-west-2"))
            .http_client(replay_client)
            .build();

        CloudmapHostResolver {
            routes: Some(DomainRoute {
                fqdn: String::from("test-ecs-host-resolver.shuttle.app"),
                project_id: String::from("proj_0000000000000000000TESTING"),
                cloudmap_namespace_name: Some(String::from("app.testing.shuttle.internal")),
            })
            .into(),
            cloudmap: CloudmapClient::from_conf(config),
        }
    }

    // TODO(the-wondersmith): investigate using `sqlx`'s built-in `test` attribute
    //                   ref: https://docs.rs/sqlx/latest/sqlx/attr.test.html

    /// Test the basic "happy path" of `CloudmapHostResolver::resolve_host`
    #[rstest]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn test_properly_mapped_hostname(
        resolver: CloudmapHostResolver<MockRouteResolver>,
    ) -> anyhow::Result<()> {
        let resolution = resolver
            .resolve_host("test-ecs-host-resolver.shuttle.app")
            .await?;

        assert_eq!(
            resolution,
            EcsHostResolution::Resolved {
                project_id: String::from("proj_0000000000000000000TESTING"),
                address: if cfg!(feature = "local") {
                    None
                } else {
                    Some(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 3000)))
                },
            }
        );

        Ok(())
    }
}
