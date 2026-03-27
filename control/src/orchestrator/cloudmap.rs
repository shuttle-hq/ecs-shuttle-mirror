use tracing::instrument;

use crate::orchestrator::error::Error;

/// Populate cloudmap service instance attributes with additional fields provided as parameter.
///
/// This method will fail on network errors, or if the instance isn't found in cloudmap - this can
/// happen, when the Orchestrator creates a cloudmap service during a shuttle service update, and
/// an ECS task definition update appends the instance to a cloudmap service asynchronously after
/// this method is called.
///
#[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
        shuttle.project.cloudmap.service.id = %service_id,
    ))]
pub async fn update_cloudmap_service_attributes(
    client: &aws_sdk_servicediscovery::Client,
    namespace_name: &str,
    project_id: &str,
    service_id: &str,
    input: std::collections::HashMap<String, String>,
) -> super::error::Result<()> {
    tracing::debug!(
            "Searching for instances in cloudmap using namespace_name {namespace_name} and service name {project_id}"
        );

    let discover_instances = client
        .discover_instances()
        .namespace_name(namespace_name)
        .service_name(project_id)
        .send()
        .await
        .map_err(Error::from_service_discovery)?
        .instances;

    // We loop through all discovered instances, because ECS will register a new instance into
    // Cloudmap before removing the old one, thereby creating a window where two instances
    // represent the same task.
    match discover_instances {
        None => {
            // No instances found in cloudmap
            tracing::error!("Couldn't find instances in cloudmap with service id {service_id}");

            return Err(Error::from_service_discovery(
                    aws_sdk_servicediscovery::Error::InstanceNotFound(
                        aws_sdk_servicediscovery::types::error::builders::InstanceNotFoundBuilder::default(
                        )
                        .message("Failed to find instance in cloudmap service to update custom attributes")
                        .build(),
                    ),
                ));
        }
        Some(discover_instances) => {
            for instance in discover_instances {
                match (instance.instance_id(), instance.attributes()) {
                    (None, _) | (_, None) => {
                        // No attributes in cloudmap instance, do not return an error,
                        // continue looping through instances
                        tracing::error!("Couldn't find instance_id or attributes in cloudmap instances with service id {service_id}");
                    }
                    (Some(instance_id), Some(attributes)) => {
                        let mut input = input.clone();
                        for (key, value) in attributes.iter() {
                            input
                                .entry(String::from(key))
                                .or_insert(String::from(value));
                        }

                        tracing::debug!(
                            "Found instance in cloudmap [{:?}], inserting attributes [{:?}]",
                            &instance_id,
                            &attributes
                        );

                        let res = client
                            .register_instance()
                            .instance_id(instance_id)
                            .service_id(service_id)
                            .set_attributes(Some(input))
                            .send()
                            .await
                            .map_err(Error::from_service_discovery);
                        match res {
                            Err(e) => tracing::warn!("Failed to update attributes: {:?}", e),
                            Ok(attributes) => tracing::info!(
                                "Successfully updated cloudmap instance attributes: {attributes:?}"
                            ),
                        }
                    }
                }
            }
        }
    }

    Ok(())
}
