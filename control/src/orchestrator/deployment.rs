use std::str::FromStr;

use aws_sdk_ecs::types::{Deployment, DeploymentRolloutState};

use super::{Error, Result};
use crate::state::types::EcsDeploymentId;

#[derive(Clone)]
pub struct Summary {
    pub id: EcsDeploymentId,
    pub rollout_state: DeploymentRolloutState,
    pub running_count: i32,
    pub desired_count: i32,
}

impl Summary {
    pub fn new(
        id: EcsDeploymentId,
        rollout_state: DeploymentRolloutState,
        running_count: i32,
        desired_count: i32,
    ) -> Self {
        Summary {
            id,
            rollout_state,
            running_count,
            desired_count,
        }
    }

    /// The deployments vector is expected to be passed down from the create/update ECS service
    /// API calls, and should contain one or two deployments at most accordingly to the rolling
    /// update strategy. We can have 1 primary deployment and multiple actives (lower than 10 from
    /// my experiments, and if we try to push for more ECS update service returns with error),
    /// but between the active deployments only one should be completed.
    #[allow(clippy::result_large_err)]
    pub fn primary_deployment(deployments: &[Deployment]) -> Result<Summary> {
        if deployments.is_empty() {
            return Err(Error::Internal(
                "primary deployment can not be extracted from an empty deployments list"
                    .to_string(),
            ));
        }

        // Filter for the primary deployment_id.
        let primary_deployments = deployments
            .iter()
            .filter(|d| {
                d.status()
                    .map(|s| s.to_uppercase() == "PRIMARY")
                    .unwrap_or(false)
            })
            .collect::<Vec<&Deployment>>();
        let len = primary_deployments.len();
        if len != 1 {
            return Err(Error::Internal(format!(
                "Unexpected number of ECS primary deployments: {len}"
            )));
        }

        primary_deployments
            .first()
            .and_then(|pd| {
                pd.id()
                    .and_then(|id| EcsDeploymentId::from_str(id).ok())
                    .and_then(|id| {
                        pd.rollout_state
                            .clone()
                            .map(|rs| Summary::new(id, rs, pd.running_count, pd.desired_count))
                    })
            })
            .ok_or_else(|| {
                Error::Internal("failed in extracting the primary deployment".to_string())
            })
    }
}
