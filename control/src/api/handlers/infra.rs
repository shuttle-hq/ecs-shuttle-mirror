use shuttle_common::models::{error::ApiError, infra::InfraRequest};
use tracing::{instrument, Span};

use crate::{
    api::error::{Internal, PermissionError},
    state::{models::Project, users::User, Database},
};

pub async fn plan_infra(
    project: Project,
    owner: &User,
    infra: &InfraRequest,
    db: Database,
) -> Result<(), ApiError> {
    plan_or_apply_infra(false, project, owner, infra, db)
        .await
        .map(|_| ())
}

pub async fn apply_infra(
    project: Project,
    owner: &User,
    infra: &InfraRequest,
    db: Database,
) -> Result<Project, ApiError> {
    plan_or_apply_infra(true, project, owner, infra, db).await
}

#[instrument(skip_all, fields(
    name = if apply {"apply_infra"} else {"plan_infra"},
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %owner.id,
    shuttle.user.account_tier = %owner.account_tier,
    shuttle.infra.instance_size,
    shuttle.infra.replicas,
))]
async fn plan_or_apply_infra(
    apply: bool,
    mut project: Project,
    owner: &User,
    infra: &InfraRequest,
    db: Database,
) -> Result<Project, ApiError> {
    let span = Span::current();
    if let Some(ref instance_size) = infra.instance_size {
        span.record("shuttle.infra.instance_size", format!("{instance_size:?}"));
    }
    if let Some(ref replicas) = infra.replicas {
        span.record("shuttle.infra.replicas", replicas);
    }

    // Step 1: Check permissions for each requested change and mutate this copy of the project
    if let Some(new_count) = infra.replicas {
        if !owner.is_admin() {
            return Err(
                PermissionError("Changing replicas is exclusive to admins.".to_owned()).into(),
            );
        }

        project.config.set_replicas(new_count)?;
    }
    if let Some(ref new_tier) = infra.instance_size {
        if !owner.allowed_compute_tiers().contains(new_tier) {
            return Err(PermissionError(format!(
                "Instance size {} is not available on your tier.",
                new_tier.to_fancy_string(),
            ))
            .into());
        }
        if *new_tier > *project.config.compute_tier() {
            return Err(PermissionError("Increasing instance size is disabled.".into()).into());
        }

        project.config.set_compute_tier(new_tier.clone());
    }

    // Step 2: if applying, save the pending changes and return the updated project
    if apply {
        db.set_project_config(&project.id, &project.config).await?;
        // refetch to make sure most recent data is present
        project = db
            .project_by_id(&project.id)
            .await?
            .ok_or(Internal("expected project to still exist"))?;
    }

    Ok(project)
}
