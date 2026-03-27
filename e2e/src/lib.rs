use std::time::Duration;

use anyhow::bail;
use shuttle_api_client::ShuttleApiClient;
use shuttle_common::models::deployment::{
    BuildArgs, BuildArgsRust, DeploymentRequest, DeploymentRequestBuildArchive, DeploymentState,
};

pub mod config;

const POLL_SLEEP_DURATION: u64 = 30;
const POLL_MAX_ATTEMPS: u32 = 24;

pub async fn e2e_deploy_build_delete_project(
    client: ShuttleApiClient,
    project_name: &str,
    archive_bytes: Vec<u8>,
) -> anyhow::Result<()> {
    tracing::info!("cleaning up from previous runs");
    // Start with a delete, in case a previous run failed to reach the delete step. We ignore the
    // response status. First we need to see if a project with the given test name exists.
    if let Some(project) = client
        .get_projects_list()
        .await?
        .into_inner()
        .projects
        .into_iter()
        .find(|p| p.name == project_name)
    {
        client.delete_project(&project.id).await?;
    };

    tracing::info!("creating project");
    let project_id = client.create_project(project_name).await?.into_inner().id;

    tracing::info!("uploading archive");
    let archive_version_id = client
        .upload_archive(&project_id, archive_bytes)
        .await?
        .into_inner()
        .archive_version_id;

    // IMPORTANT: this package name must match the package name of the Cargo.toml in the project
    // archive.
    let rust_build_args = BuildArgsRust {
        package_name: Some(project_name.to_string()),
        ..Default::default()
    };

    let deployment_req = DeploymentRequest::BuildArchive(Box::new(DeploymentRequestBuildArchive {
        archive_version_id,
        build_args: Some(BuildArgs::Rust(rust_build_args)),
        secrets: None,
        build_meta: None,
        infra: None,
    }));

    tracing::info!("sending deployment");
    let mut deployment_res = client
        .deploy(&project_id, deployment_req)
        .await?
        .into_inner();
    tracing::info!("deployment id: {}", deployment_res.id);

    let mut attempts = 0;
    loop {
        tracing::info!("deployment state: {}", deployment_res.state);
        match deployment_res.state {
            // The deployment is in progress, continue polling.
            DeploymentState::Pending | DeploymentState::Building | DeploymentState::InProgress => {}
            // The deployment succeeded, break and proceed to the next step.
            DeploymentState::Running => {
                break;
            }
            // The deployment reached an unexpected state, return an error.
            DeploymentState::Stopped
            | DeploymentState::Stopping
            | DeploymentState::Failed
            | DeploymentState::Unknown(_) => {
                bail!(
                    "deployment failed to reach the running state, final state: {}",
                    deployment_res.state
                );
            }
        }

        attempts += 1;

        if attempts > POLL_MAX_ATTEMPS {
            panic!("failed to reach running state in {attempts} attempts");
        }

        tokio::time::sleep(Duration::from_secs(POLL_SLEEP_DURATION)).await;

        deployment_res = client
            .get_deployment(&project_id, &deployment_res.id)
            .await?
            .into_inner();
    }

    let app_url = &deployment_res.uris[0];
    tracing::info!("calling deployed application at: {}", app_url);
    let res = reqwest::get(app_url).await?;

    if !res.status().is_success() {
        bail!(
            "proxied request to deployed application failed, res status: {}",
            res.status()
        );
    }

    client.delete_project(&project_id).await?.into_inner();

    Ok(())
}
