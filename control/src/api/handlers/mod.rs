// flatten all handler functions into this module so that a * import can import them all
mod admin;
pub use admin::*;
pub mod deployment;
mod device_auth;
pub use device_auth::*;
pub mod github;
pub use github::*;
pub mod infra;
mod teams;
pub use teams::*;
mod users;
pub use users::*;

use std::{collections::HashMap, str::FromStr};

use aws_sdk_elasticloadbalancingv2::types::ProtocolEnum;
use axum::extract::{Json, Path, Query, State};
use bytes::Bytes;
use serde::Deserialize;
use shuttle_common::{
    models::{
        certificate::{
            AddCertificateRequest, CertificateListResponse, CertificateResponse,
            DeleteCertificateRequest,
        },
        deployment::{
            DeploymentListResponse, DeploymentRequest, DeploymentResponse, DeploymentState,
            UploadArchiveResponse,
        },
        error::{ApiError, ErrorContext},
        log::LogsResponse,
        project::{
            ComputeTier, ProjectCreateRequest, ProjectLimitsResponse, ProjectListResponse,
            ProjectResponse, ProjectUpdateRequest,
        },
        resource::{
            ProvisionResourceRequest, ResourceListResponse, ResourceResponse, ResourceState,
            ResourceType, SetEnvVarsRequest,
        },
        telemetry::{
            TelemetryConfigResponse, TelemetrySinkConfig, TelemetrySinkConfigDiscriminants,
        },
        user::{AccountLimitsResponse, AccountTier},
    },
    DatabaseInfo, DatabaseResource, DbInput,
};
use tracing::{instrument, Span};

use self::deployment::{
    get_deployable_arch, make_build_deployment, make_image_deployment, make_redeployment,
};
use super::{
    error::{Internal, Invalid, InvalidProjectRename, NotFound, PermissionError},
    extractors::{CredentialType, DeploymentExt, ProjectFromSecret, UserAndProject},
    ApiState,
};
use crate::{
    api::error::ImageNotFound,
    constants::{
        flags::FF_ALB, users::GITHUB_APP_SYSTEM_USER_ID, DEPLOYMENT_CREATED_VIA_GITHUB,
        PRO_TIER_INCLUDED_ACTIVE_PROJECTS, PRO_TIER_INCLUDED_PROJECT_SLOTS, PRO_TIER_PROJECT_SLOTS,
        TOTAL_CONCURRENT_BUILD_LIMIT,
    },
    metrics::RUNNING_SHUTTLINGS_DEPLOYMENTS,
    state::{
        models::{Project, ProjectConfig, ResourceTypeWrapper, UpdateProjectConfig},
        types::{CertId, DeploymentId, ProjectId, ProjectName, UserId},
        users::User,
        Database,
    },
    templates::to_otel_config,
};

#[utoipa::path(
    get,
    path = "/projects/{project_name}/name",
    params(("project_name" = String, Path, pattern = "^[a-z0-9-]{1,32}")),
    responses(
        (status = OK, body = bool, content_type = "application/json"),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    )
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project_name,
))]
pub async fn check_project_name(Path(project_name): Path<String>) -> Result<Json<bool>, ApiError> {
    ProjectName::from_str(&project_name)?;

    // For now, always return that the project name is available,
    // since there can't be a name conflict with another user's project.
    Ok(Json(true))
}

#[utoipa::path(
    post,
    path = "/projects",
    request_body(
        content = ProjectCreateRequest, example = json!({"name": "shuttlings-next"})),
    responses(
        (status = OK, body = ProjectResponse, links(
            ("project_status" = (
                operation_id = "project_status",
                parameters(("project" = "$response.body#/id")),
            )),
            ("update_project" = (
                operation_id = "update_project",
                parameters(("project" = "$response.body#/id")),
            )),
            ("delete_project" = (
                operation_id = "delete_project",
                parameters(("project" = "$response.body#/id")),
            )),
        )),
        (status = BAD_REQUEST),
        (status = FORBIDDEN),
        (status = UNPROCESSABLE_ENTITY),
        (status = UNAUTHORIZED),
    )
)]
#[instrument(skip_all, fields(
    otel.kind = "Server",
    shuttle.project.name = %project_req.name,
    shuttle.project.id,
    shuttle.user.id = %user.id,
))]
pub async fn create_project(
    user: User,
    State(ApiState {
        db,
        builder_api,
        orchestrator,
        logs_api,
        wildcard_fqdn,
        ..
    }): State<ApiState>,
    Json(project_req): Json<ProjectCreateRequest>,
) -> Result<Json<ProjectResponse>, ApiError> {
    let project_name = ProjectName::from_str(&project_req.name)?;

    // First check if the project already exists.
    let project = if let Some(project) = db
        .project_by_user_and_name(&user.id, project_name.as_ref())
        .await?
    {
        project
    } else {
        // check project slots limit
        if !user.is_admin() {
            return Err(ApiError::forbidden("Creating new projects is blocked."));

            #[allow(unreachable_code)]
            let project_slot_count = db.count_projects_user_owns(&user.id).await?;
            let slots_limit = user.project_slots_limit()?;
            if project_slot_count >= slots_limit as i64 {
                return Err(ApiError::forbidden(
                    match user.account_tier {
                        AccountTier::ProTrial => format!(
                            "You are on the Pro Trial plan, which includes up to {slots_limit} projects.\n\
                            To create more, add your card details in Account Settings to upgrade to the Pro plan.\n\
                            Pro includes {PRO_TIER_INCLUDED_PROJECT_SLOTS} projects by default, and you can create up to {PRO_TIER_PROJECT_SLOTS}. \
                            Additional projects are billed based on usage."
                        ),
                        _ => format!(
                            "The project limit for your account is {slots_limit}, and you have \
                            {project_slot_count} projects. To create new projects, delete existing ones or \
                            upgrade your account."
                        ),
                    }
                ));
            }
        }

        let cluster_arn = orchestrator.pick_cluster_from_config();
        let project_config = match user.account_tier {
            shuttle_common::models::user::AccountTier::Growth if user.has_flag(FF_ALB)? => {
                ProjectConfig::default_alb(cluster_arn)
            }
            _ => ProjectConfig::default_pingora(cluster_arn),
        };

        db.try_create_project_and_domain(
            &user.id,
            project_name.as_ref(),
            &project_config,
            &wildcard_fqdn,
        )
        .await?
    };

    Span::current().record("shuttle.project.id", project.id.as_ref());

    // NOTE: Ensure all calls here are idempotent (do not fail if the resource exists, and don't create duplicate resources)
    let ecr_repo = builder_api.create_ecr_repo_if_not_exists(&project).await?;
    // save the repo uri if it was created
    if let Some(ecr_repo) = ecr_repo {
        db.set_project_repo_uri(
            &project.id,
            &ecr_repo
                .repository_uri
                .ok_or(Internal("expected repository to have a uri"))?,
        )
        .await?;
    }
    logs_api
        .create_project_log_group_if_not_exists(&project)
        .await?;
    builder_api
        .create_cb_project_if_not_exists(&project)
        .await?;

    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    let repo = db.get_project_gh_repo(&project.id).await?;

    Ok(Json(project.into_response(
        None,
        uris,
        repo.map(|(r, l)| l.into_response(r)),
        true,
    )))
}

#[utoipa::path(
    method(put, patch),
    path = "/projects/{project}",
    params(("project" = ProjectId, Path)),
    request_body(content = ProjectUpdateRequest, example = json!({"name": "new-name"})),
    responses(
        (status = OK, body = ProjectResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn update_project(
    UserAndProject {
        user,
        mut project,
        mut is_owner,
        ..
    }: UserAndProject,
    State(ApiState {
        db, wildcard_fqdn, ..
    }): State<ApiState>,
    Json(req): Json<ProjectUpdateRequest>,
) -> Result<Json<ProjectResponse>, ApiError> {
    // Check one request field at a time and update each item individually.
    // Mutate the project struct to match what is being persisted.

    if let Some(new_name) = req.name {
        // Don't allow ALB users to rename their projects and change their default domain.
        // TODO: refactor below logic to also support renaming ALB projects, which includes updating
        // the ALB listener rule for the project domain.
        if project.config.is_alb() {
            return Err(PermissionError(String::from(
                "Renaming projects deployed with ALBs is not supported",
            ))
            .into());
        }

        // verify new name validity
        let new_name = ProjectName::new(&new_name)?.to_string();

        // Deny renaming to same name, or to a name that is already used by the owner's account
        // (causes db constraint error).
        if project.name == new_name
            || db
                .check_project_name_exists(&project.user_id, &new_name)
                .await?
        {
            return Err(InvalidProjectRename)?;
        }

        let old_name_is_shuttlings = project.is_shuttlings_project();
        let old_domain = format!("{}.{}", project.subdomain_name(), wildcard_fqdn);
        project.name = new_name.clone();
        let new_name_is_shuttlings = project.is_shuttlings_project();
        let new_domain = format!("{}.{}", project.subdomain_name(), wildcard_fqdn);

        // Deny renaming a shuttlings project to a non-shuttlings project, and vice versa,
        // so that renaming a project does not avoid any special logic on shuttlings projects
        if old_name_is_shuttlings != new_name_is_shuttlings {
            return Err(InvalidProjectRename)?;
        }

        // change the name column first, as it can error on conflict
        db.set_project_name(&project.id, project.name.as_ref())
            .await?;
        // now swapping the domain should be safe
        db.create_domain(new_domain.as_str(), &project.id, None, false)
            .await?;
        db.delete_domain_and_related_cert(old_domain.as_str())
            .await?;
    }

    if let Some(new_project_config) = req.config {
        // restricted to admins
        if !user.is_admin() {
            return Err(ApiError::forbidden(
                "updating config is restricted to admins",
            ));
        }

        let project_config: ProjectConfig =
            serde_json::from_value(new_project_config).map_err(ApiError::bad_request)?;

        db.set_project_config(&project.id, &project_config).await?;
        project.config = project_config;
    }

    if let Some(new_owner) = req.user_id {
        // restricted to admins
        if !user.is_admin() {
            return Err(ApiError::forbidden(
                "transfering project is restricted to admins",
            ));
        }

        // verify new user validity
        let new_user_id = UserId::from_str(&new_owner)?;
        // Deny moving to current owner
        if project.user_id == new_user_id {
            return Err(Invalid(
                "ownership transfer. Can't transfer to current owner.".to_owned(),
            ))?;
        }

        // verify user exists
        if db.get_bare_user_by_id(&new_user_id).await?.is_none() {
            return Err(Invalid(
                "ownership transfer. Can't transfer to non-existent user".to_owned(),
            ))?;
        };

        db.set_project_owner(&project.id, &new_user_id).await?;
        // can only be true if an admin transfers it to himself
        is_owner = user.id == new_user_id;
        project.user_id = new_user_id;
    }

    let state = db
        .current_deployment_with_optional_build(&project.id)
        .await?
        .map(|depl| depl.state());
    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    let repo = db.get_project_gh_repo(&project.id).await?;

    Ok(Json(project.into_response(
        state,
        uris,
        repo.map(|(r, l)| l.into_response(r)),
        is_owner,
    )))
}

/// Update scaling configuration, replicas and/or compute tier, for a given project.
///
/// This endpoint is called during the provisioning phase of the buildspec to update
/// the project's compute tier based on the build manifest.
///
/// When the build completes, CodeBuild executes a request to this endpoint with the
/// appropriate compute tier extracted from the manifest.
#[utoipa::path(
    method(put, patch),
    path = "/projects/{project}/config",
    params(("project" = ProjectId, Path)),
    request_body(content = UpdateProjectConfig, example = json!({"compute_tier": "m"})),
    responses(
        (status = OK, body = ProjectResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.project.instance_size,
    shuttle.user.id = %user.id,
    shuttle.user.account_tier = %user.account_tier,
))]
pub async fn update_project_config(
    UserAndProject {
        user,
        mut project,
        is_owner,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Json(update): Json<UpdateProjectConfig>,
) -> Result<Json<ProjectResponse>, ApiError> {
    if !user.is_admin() {
        return Err(ApiError::unauthorized("Must be an admin for this endpoint"));
    }

    if let Some(new_count) = update.replicas {
        if !user.is_employee() {
            // Return PermissionError when non-employee users try to set replicas
            return Err(PermissionError(format!(
                "Replicas {new_count} is not available on any tier."
            ))
            .into());
        }

        project.config.set_replicas(new_count)?;
    }

    if let Some(new_tier) = update.compute_tier {
        match new_tier {
            ComputeTier::S | ComputeTier::M | ComputeTier::L | ComputeTier::XL
                if !user.is_pro() =>
            {
                return Err(PermissionError(format!(
                    "Instance size {} is available on Pro tier and above.",
                    new_tier.to_fancy_string(),
                ))
                .into())
            }
            ComputeTier::XXL if !user.is_growth() => {
                return Err(PermissionError(format!(
                    "Instance size {} is available on Growth tier and above.",
                    new_tier.to_fancy_string(),
                ))
                .into())
            }
            _ => (),
        }

        Span::current().record("shuttle.project.instance_size", format!("{new_tier:?}"));

        project.config.set_compute_tier(new_tier);
    }

    if let Some(new_arch) = update.architecture {
        if !user.is_admin() {
            return Err(ApiError::unauthorized(
                "Must be an admin to update the build architecture",
            ));
        }

        project.config.set_architecture(new_arch);
    }

    db.set_project_config(&project.id, &project.config).await?;

    let state = db
        .current_deployment_with_optional_build(&project.id)
        .await?
        .map(|depl| depl.state());
    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    let repo = db.get_project_gh_repo(&project.id).await?;

    // TODO: change this to some ProjectConfigResponse model before exposing to users
    Ok(Json(project.into_response(
        state,
        uris,
        repo.map(|(r, l)| l.into_response(r)),
        is_owner,
    )))
}

#[utoipa::path(
    post,
    path = "/projects/{project}/archives",
    params(("project" = ProjectId, Path)),
    request_body(content = Vec<u8>),
    responses(
        (status = OK, body = UploadArchiveResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    otel.kind = "Server",
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn upload_archive(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { builder_api, .. }): State<ApiState>,
    bytes: Bytes,
) -> Result<Json<UploadArchiveResponse>, ApiError> {
    let version_id = builder_api.upload_archive(&project, bytes.to_vec()).await?;

    Ok(Json(UploadArchiveResponse {
        archive_version_id: version_id,
    }))
}

#[instrument(skip_all, fields(
    shuttle.user.id = owner.id.as_ref(),
    shuttle.user.active_projects_count,
))]
async fn check_active_project_limit(
    db: &Database,
    project: &Project,
    owner: &User,
) -> Result<(), ApiError> {
    let active_project_ids = db.active_projects_user_owns(&owner.id).await?;

    Span::current().record(
        "shuttle.user.active_projects_count",
        active_project_ids.len(),
    );

    if !owner.is_admin() {
        return Err(ApiError::forbidden(
            "Shuttle has been sunset and deployments are blocked",
        ));
    }

    let active_limit = owner.project_active_limit()?;
    if active_project_ids.len() >= active_limit as usize
        && !active_project_ids.contains(&project.id)
    {
        return Err(ApiError::forbidden(
            match owner.account_tier {
                AccountTier::Basic if active_limit == 0 => format!(
                    "The Community Tier has been sunset.\n\
                    To deploy projects, upgrade to the Pro plan.\n\
                    Pro includes {PRO_TIER_INCLUDED_ACTIVE_PROJECTS} active projects by default, and you can create up to {PRO_TIER_PROJECT_SLOTS}. \
                    Additional projects are billed based on usage."
                ),
                _ => format!(
                    "The active project limit for your account is {active_limit}, and you have \
                    {} active projects. To deploy in this project, stop deployments in other projects or \
                    upgrade your account.", active_project_ids.len()
                ),
            }
        ));
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/projects/{project}/deployments",
    params(("project" = ProjectId, Path)),
    request_body(content = DeploymentRequest),
    responses(
        (status = OK, body = DeploymentResponse),
        (status = NOT_FOUND),
        (status = FORBIDDEN),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    otel.kind = "Server",
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id,
    shuttle.deployment.created_via,
))]
pub async fn create_deployment(
    UserAndProject {
        user,
        project,
        owner,
        ..
    }: UserAndProject,
    State(ApiState {
        orchestrator,
        db,
        builder_api,
        provisioner,
        bg,
        ..
    }): State<ApiState>,
    Json(deployment_req): Json<DeploymentRequest>,
) -> Result<Json<DeploymentResponse>, ApiError> {
    let created_by_github_app = user.id.as_ref() == GITHUB_APP_SYSTEM_USER_ID;
    let created_via = if created_by_github_app {
        let created_via = DEPLOYMENT_CREATED_VIA_GITHUB;
        Span::current().record("shuttle.deployment.created_via", created_via);
        Some(created_via)
    } else {
        None
    };

    // check for the github deployer user so it can't be used to avoid limits
    if !user.is_admin() || created_by_github_app {
        check_active_project_limit(&db, &project, &owner).await?;
    }

    if project.is_shuttlings_project() {
        let shuttlings_depl_count = db.total_running_shuttlings_projects_count().await?;
        RUNNING_SHUTTLINGS_DEPLOYMENTS.set(shuttlings_depl_count);

        // If we are at the shuttlings deployment capacity
        // and if this project is not contributing to the capacity
        // (has no running deployments and thus wants to increase the number of running shuttlings projects),
        // deny the deployment.
        if shuttlings_depl_count >= orchestrator.shuttlings_concurrent_deployments_limit() as i64
            && db
                .running_deployments_with_optional_builds(&project.id)
                .await?
                .is_empty()
        {
            return Err(ApiError::service_unavailable(
                "The system has reached the allocated server capacity for Christmas Code Hunt deployments. \
                Please try re-deploying your project tomorrow. \
                You can continue making progress with the local validator."
            ));
        }
    }

    let deployment = match deployment_req {
        DeploymentRequest::BuildArchive(req) => {
            let in_progress_builds = db.unfinished_build_count().await?;
            if in_progress_builds >= TOTAL_CONCURRENT_BUILD_LIMIT as i64 {
                return Err(ApiError::service_unavailable(
                    "To ensure a stable and secure environment for all users, we limit the number of concurrent builds. \
                    The system has temporarily reached this capacity. \
                    Please try deploying again in 15 minutes."
                ));
            }
            make_build_deployment(
                *req,
                db.clone(),
                orchestrator,
                provisioner,
                &project,
                &owner,
                builder_api,
                bg,
                created_via,
            )
            .await?
        }
        DeploymentRequest::Image(req) => {
            // TODO: validate image uri against list of allowed+available images before this can be opened to all users.
            if !user.is_admin() {
                return Err(ApiError::forbidden(
                    "image deployments are restricted to admins",
                ));
            }
            make_image_deployment(
                req,
                db.clone(),
                orchestrator,
                provisioner,
                builder_api,
                &project,
                &owner,
                None,
            )
            .await?
        }
    };
    Span::current().record("shuttle.deployment.id", deployment.id.as_ref());

    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    Ok(Json(deployment.into_response(uris)))
}

#[utoipa::path(
    delete,
    path = "/projects/{project}/deployments",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn stop_all_deployments(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState {
        orchestrator, db, ..
    }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    let service = orchestrator
        .stop_service_if_exists(&project)
        .await
        .context_internal_error("Failed to stop service")?;

    // For cleanup in the case of deployments stuck in Pending state:
    // If there are no running or pending tasks, and no ongoing builds, assume it is safe to set all Pending deployments to Stopped.
    if service
        .map(|s| s.running_count + s.pending_count)
        .unwrap_or(0)
        == 0
    {
        let builds = db
            .project_in_progress_build_count(&project.id)
            .await
            .context_internal_error("Failed to clean up Pending deployment states")?;
        if builds == 0 {
            let pending_depls = db.project_pending_deployments(&project.id).await?;
            for d in &pending_depls {
                tracing::warn!(
                    shuttle.deployment.id = d.id.as_ref(),
                    "Cleaning up Pending deployment state"
                );
                db.set_deployment_state_internal(&d.id, &DeploymentState::Stopped)
                    .await
                    .context_internal_error("Failed to clean up Pending deployment states")?;
            }
        }
    }

    Ok(Json(format!(
        "Stopping running deployment(s) in {}",
        project.id
    )))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/deployments/{deployment_id}/redeploy",
    params(("project" = ProjectId, Path), ("deployment_id" = DeploymentId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = FORBIDDEN),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id = %deployment.id,
))]
pub async fn check_redeploy(
    DeploymentExt {
        deployment,
        user_and_project:
            UserAndProject {
                user,
                project,
                owner,
                ..
            },
    }: DeploymentExt,
    State(ApiState {
        builder_api, db, ..
    }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    if !user.is_admin() {
        check_active_project_limit(&db, &project, &owner).await?;
    }

    get_deployable_arch(
        project.id.as_ref(),
        &owner,
        &deployment.image_tag.ok_or(ImageNotFound)?,
        builder_api,
    )
    .await?;

    Ok(Json("Redeployment available".to_owned()))
}

#[utoipa::path(
    post,
    path = "/projects/{project}/deployments/{deployment_id}/redeploy",
    params(("project" = ProjectId, Path), ("deployment_id" = DeploymentId, Path)),
    responses(
        (status = OK, body = DeploymentResponse),
        (status = NOT_FOUND),
        (status = FORBIDDEN),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id = %deployment.id,
))]
pub async fn create_redeploy(
    DeploymentExt {
        deployment,
        user_and_project:
            UserAndProject {
                user,
                project,
                owner,
                ..
            },
    }: DeploymentExt,
    State(ApiState {
        db,
        orchestrator,
        provisioner,
        builder_api,
        ..
    }): State<ApiState>,
) -> Result<Json<DeploymentResponse>, ApiError> {
    if !user.is_admin() {
        check_active_project_limit(&db, &project, &owner).await?;
    }

    let new_deployment = make_redeployment(
        db.clone(),
        orchestrator,
        provisioner,
        builder_api,
        &project,
        &owner,
        deployment,
    )
    .await?;

    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    Ok(Json(new_deployment.into_response(uris)))
}

#[utoipa::path(
    delete,
    path = "/projects/{project}",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = BAD_REQUEST),
        (status = NOT_FOUND),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    otel.kind = "Server",
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project(
    UserAndProject {
        user,
        project,
        is_owner,
        ..
    }: UserAndProject,
    State(state): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    if !user.is_admin() && !is_owner {
        return Err(
            PermissionError(String::from("Only the project owner can delete projects")).into(),
        );
    }

    let msg = format!("Deleted {} ({})", project.id.as_ref(), project.name);
    delete_project_inner(state, project).await?;

    Ok(Json(msg))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
))]
async fn delete_project_inner(
    ApiState {
        orchestrator,
        db,
        builder_api,
        provisioner,
        logs_api,
        ..
    }: ApiState,
    project: Project,
) -> Result<(), ApiError> {
    // NOTE: Ensure all calls here are idempotent (do not fail if the resource does not exist)

    // 1. Delete the ECS service, and start deleting the cloudmap service in a background task.
    match project.config {
        ProjectConfig::Pingora {
            cluster_arn,
            cloudmap_service_id,
            ..
        } => {
            orchestrator
                .delete_service_if_exists(&project.id, cloudmap_service_id, &cluster_arn)
                .await?;
        }
        ProjectConfig::ALB { cluster_arn, .. } => {
            orchestrator
                .delete_service_if_exists(&project.id, None, &cluster_arn)
                .await?;
        }
    }

    // 2. Delete associated target group and listener rules.
    orchestrator
        .delete_target_group_and_rules_if_exists(&project.id, &project.user_id)
        .await?;

    // 3. Delete associated ACM certificates if any exist.
    orchestrator
        .delete_project_acm_certificates_if_exists(&project.id, &project.user_id)
        .await?;

    // 4. Delete provisioned user-facing resources
    for resource in db.get_project_resources(&project.id, true).await? {
        // TODO: refactor this so that resource deletion happens in the background.
        provisioner
            .delete_resource(&resource.r#type, &project.id)
            .await?;
    }

    // 5. Delete internal resources related to the project
    if let Some(uri) = project.repo_uri {
        let repo_name = uri
            .split('/')
            .next_back()
            .ok_or(Internal("expected repo uri to have correct format"))?;
        builder_api.delete_ecr_repo_if_exists(repo_name).await?;
    }
    builder_api
        .delete_cb_project_if_exists(project.id.as_ref())
        .await?;
    logs_api
        .delete_project_log_group_if_exists(&project.id)
        .await?;

    // 6. Finally, mark it deleted
    db.mark_project_and_related_resources_deleted(&project.id)
        .await?;

    Ok(())
}

#[utoipa::path(
    get,
    path = "/projects/{project}",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = ProjectResponse),
        (status = BAD_REQUEST),
        (status = NOT_FOUND),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn project_status(
    UserAndProject {
        project,
        user,
        is_owner,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<ProjectResponse>, ApiError> {
    let state = db
        .current_deployment_with_optional_build(&project.id)
        .await?
        .map(|depl| depl.state());
    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    let repo = db.get_project_gh_repo(&project.id).await?;

    Ok(Json(project.into_response(
        state,
        uris,
        repo.map(|(r, l)| l.into_response(r)),
        is_owner,
    )))
}

#[utoipa::path(
    get,
    path = "/projects",
    responses(
        (status = OK, body = ProjectListResponse),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn project_list(
    user: User,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<ProjectListResponse>, ApiError> {
    let projects = db.get_projects_user_can_access(&user.id).await?;

    let mut response_list = Vec::new();
    for project in projects {
        let state = db
            .current_deployment_with_optional_build(&project.id)
            .await?
            .map(|depl| depl.state());
        let uris = db
            .get_project_http_uris(&project.id, project.config.is_alb())
            .await?;
        let repo = db.get_project_gh_repo(&project.id).await?;

        response_list.push(project.into_response(
            state,
            uris,
            repo.map(|(r, l)| l.into_response(r)),
            project.user_id == user.id,
        ));
    }

    Ok(Json(ProjectListResponse {
        projects: response_list,
    }))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.resource.r#type = %resource_req.r#type,
))]
pub async fn provision_resource(
    // Semi-private endpoint: uses project secret extractor only.
    // Should be called from runtime via sidecar.
    // Might be made public in the future.
    ProjectFromSecret(project): ProjectFromSecret,
    State(ApiState {
        db, provisioner, ..
    }): State<ApiState>,
    Json(resource_req): Json<ProvisionResourceRequest>,
) -> Result<Json<ResourceResponse>, ApiError> {
    let output = match resource_req.r#type {
        ResourceType::DatabaseSharedPostgres
        | ResourceType::DatabaseAwsRdsMariaDB
        | ResourceType::DatabaseAwsRdsMySql
        | ResourceType::DatabaseAwsRdsPostgres => {
            let config: DbInput = serde_json::from_value(resource_req.config.clone())
                .context_internal_error("deserializing resource config")?;

            let (resource, state) = provisioner
                .request_db(project, config, resource_req.r#type.clone())
                .await?;

            // Only the ready state will have data.
            // TODO: do this in a cleaner way, to prevent bugs if we return data for other
            // states in the future.
            if let Some(data) = resource {
                let db_info: DatabaseInfo = serde_json::from_slice(&data)
                    .context_internal_error("failed to deserialize resource record")?;
                let output = serde_json::to_value(DatabaseResource::ConnectionString(
                    db_info.connection_string(true),
                ))
                .context_internal_error("failed to serialize resource record")?;

                ResourceResponse {
                    r#type: resource_req.r#type,
                    state,
                    config: resource_req.config,
                    output,
                }
            } else {
                ResourceResponse {
                    r#type: resource_req.r#type,
                    state,
                    config: resource_req.config,
                    output: serde_json::Value::Null,
                }
            }
        }
        ResourceType::Secrets => {
            let Some(secrets) = db
                .get_project_resource_by_type(ResourceType::Secrets, &project.id)
                .await?
            else {
                // If a project is requesting secrets, the secrets should have been included
                // with the deployment, and they should have been recorded on arrival.
                return Err(ApiError::internal("no recorded secrets found"));
            };

            let secrets = serde_json::from_slice::<HashMap<String, String>>(&secrets.data)
                .context_internal_error("failed to deserialize secrets")?;
            let output = serde_json::to_value(secrets)
                .context_internal_error("failed to serialize resource record")?;

            // Set the resource output in the response bytes.
            ResourceResponse {
                r#type: resource_req.r#type,
                state: ResourceState::Ready,
                config: resource_req.config,
                output,
            }
        }
        other => {
            return Err(ApiError::internal(format!(
                "{other:?} can't be requested during deployment",
            )));
        }
    };

    // Return the resource provisioning output.
    Ok(Json(output))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/deployments/current",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = Option<DeploymentResponse>),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn deployment_current(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<Option<DeploymentResponse>>, ApiError> {
    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    let res = db
        .current_deployment_with_optional_build(&project.id)
        .await?
        .map(|d| d.into_response(uris));

    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/deployments/{deployment_id}",
    params(("project" = ProjectId, Path), ("deployment_id" = DeploymentId, Path)),
    responses(
        (status = OK, body = DeploymentResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    otel.kind = "Server",
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id = %deployment.id,
))]
pub async fn deployment_status(
    DeploymentExt {
        deployment,
        user_and_project: UserAndProject { user, project, .. },
    }: DeploymentExt,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<DeploymentResponse>, ApiError> {
    let uris = db
        .get_project_http_uris(&project.id, project.config.is_alb())
        .await?;
    Ok(Json(deployment.into_response(uris)))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct LogsQuery {
    start_time: Option<i64>,
    end_time: Option<i64>,
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_logs(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { logs_api, .. }): State<ApiState>,
    Query(LogsQuery {
        start_time,
        end_time,
    }): Query<LogsQuery>,
) -> Result<Json<LogsResponse>, ApiError> {
    // NOTE: it is not possible to fetch logs beyond the last 7 days.
    Ok(Json(LogsResponse {
        logs: logs_api
            .get_logs(&project.id, None, start_time, end_time)
            .await?,
    }))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/deployments/{deployment_id}/logs",
    params(("project" = ProjectId, Path), ("deployment_id" = DeploymentId, Path), LogsQuery),
    responses(
        (status = OK, body = LogsResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id = %deployment.id,
))]
pub async fn get_deployment_logs(
    DeploymentExt {
        deployment,
        user_and_project: UserAndProject { user, project, .. },
    }: DeploymentExt,
    State(ApiState { logs_api, .. }): State<ApiState>,
    Query(LogsQuery {
        start_time,
        end_time,
    }): Query<LogsQuery>,
) -> Result<Json<LogsResponse>, ApiError> {
    // NOTE: it is not possible to fetch logs beyond the last 7 days.
    Ok(Json(LogsResponse {
        logs: logs_api
            .get_logs(
                &project.id,
                Some(deployment.id.to_string()),
                start_time,
                end_time,
            )
            .await?,
    }))
}

/// Request all the resource records for a given project.
#[utoipa::path(
    get,
    path = "/projects/{project}/resources",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = ResourceListResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_resources(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { provisioner, .. }): State<ApiState>,
) -> Result<Json<ResourceListResponse>, ApiError> {
    let resources = provisioner.list_resources(&project.id).await?;

    Ok(Json(ResourceListResponse { resources }))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.resource.r#type = %ResourceType::Secrets,
))]
pub async fn get_project_secrets(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<ResourceResponse>, ApiError> {
    // Return an empty hashmap if the secrets don't exist.
    let secrets: HashMap<String, String> = if let Some(secrets) = db
        .get_project_resource_by_type(ResourceType::Secrets, &project.id)
        .await?
    {
        serde_json::from_slice(&secrets.data)
            .context_internal_error("failed to deserialize secrets")?
    } else {
        HashMap::new()
    };

    let secrets_response = ResourceResponse {
        r#type: ResourceType::Secrets,
        state: ResourceState::Ready,
        config: serde_json::Value::Null,
        output: serde_json::to_value(secrets)
            .context_internal_error("failed to serialize secrets")?,
    };

    Ok(Json(secrets_response))
}

#[derive(Deserialize)]
pub struct PaginationArgs {
    /// Page to fetch, starting from 0.
    pub page: Option<i32>,
    /// Number of results per page.
    pub per_page: Option<i32>,
}

#[utoipa::path(
    get,
    path = "/projects/{project}/deployments",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = DeploymentListResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn deployment_list(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Query(PaginationArgs { page, per_page }): Query<PaginationArgs>,
) -> Result<Json<DeploymentListResponse>, ApiError> {
    let per_page = per_page.unwrap_or(100).max(1);
    let page = page.unwrap_or(0).max(0);
    let deployments = db
        .deployments_with_optional_builds(&project.id, page * per_page, per_page)
        .await?;

    Ok(Json(DeploymentListResponse {
        deployments: deployments
            .into_iter()
            // TODO?: deployment list does not include URIs. Decide if and how it should.
            .map(|d| d.into_response(vec![]))
            .collect(),
    }))
}

/// TODO: will be moved to secrets/env var api in future update
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn patch_project_secrets(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { provisioner, .. }): State<ApiState>,
    Json(vars_req): Json<SetEnvVarsRequest>,
) -> Result<Json<String>, ApiError> {
    let count = vars_req.vars.len();
    provisioner
        .update_and_record_secrets(project.id, vars_req.vars)
        .await?;

    Ok(Json(format!("{count} secrets recorded")))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project_secret_keys(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { provisioner, .. }): State<ApiState>,
    Json(keys): Json<Vec<String>>,
) -> Result<Json<String>, ApiError> {
    let count = keys.len();
    provisioner.delete_secret_keys(project.id, keys).await?;

    Ok(Json(format!("Deleted {count} secret keys")))
}

/// Delete secrets for a given project. (workaround wrapper to solve API route matching order)
/// TODO: will be moved to secrets/env var api in future update
pub async fn delete_project_secrets(
    uap: UserAndProject,
    state: State<ApiState>,
) -> Result<Json<String>, ApiError> {
    delete_project_resource(
        uap,
        state,
        Path((
            "(this is not used in the handler)".to_owned(),
            "secrets".to_owned(),
        )),
    )
    .await
}

/// Delete a resource of a given type for a given project.
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project_resource(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { provisioner, .. }): State<ApiState>,
    Path((_project, resource_type)): Path<(String, String)>,
) -> Result<Json<String>, ApiError> {
    let r#type = ResourceTypeWrapper::from_str(&resource_type).map_err(ApiError::bad_request)?;

    provisioner.delete_resource(&r#type, &project.id).await?;

    Ok(Json(format!("Deleted resource {}", r#type.as_ref())))
}

/// Dump a resource (supported for Shared Postgres DB)
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn dump_project_resource(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { provisioner, .. }): State<ApiState>,
    Path((_project, resource_type)): Path<(String, String)>,
) -> Result<Vec<u8>, ApiError> {
    let r#type = ResourceTypeWrapper::from_str(&resource_type).map_err(ApiError::bad_request)?;
    let v = provisioner.dump_resource(&r#type, &project.id).await?;

    Ok(v)
}

#[utoipa::path(
    get,
    path = "/projects/{project}/certificates",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = CertificateListResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
    )
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_certificates(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<CertificateListResponse>, ApiError> {
    Ok(Json(CertificateListResponse {
        certificates: db
            .get_project_certs(&project.id)
            .await?
            .into_iter()
            .map(|c| c.into_response())
            .collect(),
    }))
}

#[utoipa::path(
    post,
    path = "/projects/{project}/certificates",
    params(("project" = ProjectId, Path)),
    request_body(content = AddCertificateRequest, example = json!({"subject": "chewsday.innit.co.uk"})),
    responses(
        (status = OK, body = CertificateResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    )
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.certificate.id,
    shuttle.certificate.subject = subject,
))]
pub async fn post_project_certificate(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState {
        db,
        acme,
        orchestrator,
        ..
    }): State<ApiState>,
    Json(AddCertificateRequest { subject }): Json<AddCertificateRequest>,
) -> Result<Json<CertificateResponse>, ApiError> {
    if !user.is_admin() {
        let (account_limit, per_project_limit) = user.custom_domain_limit();
        let account_cert_count = db
            .count_user_domains_with_custom_cert(&project.user_id)
            .await?;
        if account_cert_count >= account_limit as i64 {
            return Err(ApiError::forbidden(
                format!(
                    "The custom domain limit for this project's account is {account_limit}, and it has \
                    {account_cert_count} custom domains. To add more custom domains, delete existing ones or \
                    upgrade the project owner's account."
                ),
            ));
        }
        let project_cert_count = db
            .count_project_domains_with_custom_cert(&project.id)
            .await?;
        if project_cert_count >= per_project_limit as i64 {
            return Err(ApiError::forbidden(
                format!(
                    "The custom domain limit for this project is {per_project_limit}, and it has \
                    {project_cert_count} custom domains. To add more custom domains, delete existing ones or \
                    upgrade the project owner's account."
                ),
            ));
        }
    }

    // Verify that a cert doesn't already exist for this subject. A user cannot renew their own
    // certificates.
    if db
        .get_domain_by_fqdn(&subject)
        .await?
        .is_some_and(|domain| domain.1.is_some())
    {
        return Err(ApiError::bad_request(format!(
            "A certificate already exists for '{subject}', which will be renewed automatically"
        )));
    }

    let cert_id = CertId::new();
    Span::current().record("shuttle.certificate.id", cert_id.as_ref());

    let has_alb = project.config.is_alb();
    let cpk = acme
        .request_new_cert(&subject, &project.id, &project.user_id, has_alb)
        .await?;
    tracing::info!("Created/renewed certificate for {subject}");

    if has_alb {
        let acm_cert_arn = orchestrator
            .upsert_cert_and_register_listener(&project.id, &project.user_id, &cpk, None)
            .await?;

        db.create_or_update_acm_cert(&cert_id, &cpk.subject(), &cpk.not_after(), &acm_cert_arn)
            .await?;

        db.create_domain(&subject, &project.id, Some(&cert_id), true)
            .await?;
    } else {
        db.create_or_update_cert(&cert_id, &cpk).await?;

        db.create_domain(&subject, &project.id, Some(&cert_id), false)
            .await?;
    }

    let res = CertificateResponse {
        id: cert_id.to_string(),
        subject,
        serial_hex: cpk.serial_hex().unwrap_or_default(),
        not_after: cpk.not_after().to_rfc3339(),
    };

    Ok(Json(res))
}

#[utoipa::path(
    delete,
    path = "/projects/{project}/certificates",
    params(("project" = ProjectId, Path)),
    request_body(content = DeleteCertificateRequest, example = json!({"subject": "chewsday.innit.co.uk"})),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    )
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.certificate.subject = subject,
))]
pub async fn delete_project_certificate(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState {
        db, orchestrator, ..
    }): State<ApiState>,
    Json(DeleteCertificateRequest { subject }): Json<DeleteCertificateRequest>,
) -> Result<Json<String>, ApiError> {
    // 404 if domain with a custom cert does not exist for this fqdn in this project
    let Some((_, Some(cert_id), pid)) = db.get_domain_by_fqdn(&subject).await? else {
        return Err(NotFound("certificate").into());
    };
    if pid != project.id {
        return Err(NotFound("certificate").into());
    }

    // If the cert has an ACM cert arn, ensured it is detached from the users ALB listener, the
    // cert is deleted in ACM, and the listener rule for the subject is deleted.
    if let Some(acm_cert_arn) = db.get_cert_by_id(&cert_id).await?.acm_cert_arn {
        let listener_arn = orchestrator
            .find_listener(None, &project.user_id, &ProtocolEnum::Https)
            .await?;

        orchestrator
            .dissociate_acm_certs_with_listener_and_delete(
                &listener_arn,
                &[acm_cert_arn],
                &project.user_id,
            )
            .await?;

        let rules = orchestrator.find_listener_rules(&listener_arn).await?;

        // If a listener rule exists for this user's ALB with this subject, delete it as well.
        if let Some(rule_arn) = rules
            .iter()
            .find(|rule| {
                rule.conditions()
                    .iter()
                    .flat_map(|condition| condition.values())
                    .any(|value| value == &subject)
            })
            .and_then(|rule| rule.rule_arn())
        {
            orchestrator.delete_listener_rule(rule_arn).await?;
        };
    }

    db.delete_domain_and_related_cert(&subject).await?;

    Ok(Json(format!("Deleted certificate for {subject}")))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/telemetry/config",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = TelemetryConfigResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_telemetry_config(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<TelemetryConfigResponse>, ApiError> {
    db.get_project_telemetry_configs(&project.id)
        .await
        .map_err(Into::into)
        .map(|value| Json(value.into()))
}

#[utoipa::path(
    post,
    path = "/projects/{project}/telemetry/config",
    params(("project" = ProjectId, Path)),
    request_body(content = TelemetrySinkConfig),
    responses(
        (status = OK),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn update_project_telemetry_config(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Json(config): Json<TelemetrySinkConfig>,
) -> Result<(), ApiError> {
    db.update_project_telemetry_config(&project.id, config)
        .await
        .map_err(Into::into)
}

#[utoipa::path(
    delete,
    path = "/projects/{project}/telemetry/config/{sink}",
    params(("project" = ProjectId, Path), ("sink" = String, Path)),
    responses(
        (status = OK),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project_telemetry_config(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Path((_p, sink)): Path<(String, TelemetrySinkConfigDiscriminants)>,
) -> Result<(), ApiError> {
    db.delete_project_telemetry_config(&project.id, sink)
        .await
        .map_err(Into::into)
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_otel_collector_config(
    UserAndProject {
        user,
        project,
        credential,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<String, ApiError> {
    // allow only admins and the runtime container to fetch this config
    if !user.is_admin() && credential != CredentialType::ProjectSecret {
        return Err(ApiError::unauthorized(
            "restricted to admin and runtime container",
        ));
    }

    let upgraded = user.is_full_otel_export_eligible()?;
    let configs = db.get_project_telemetry_configs(&project.id).await?;
    let yaml = configs
        .iter()
        .map(|config| to_otel_config(config, upgraded))
        .collect::<Vec<_>>()
        .join("\n");

    Ok(yaml)
}

#[utoipa::path(
    get,
    path = "/users/me/limits",
    responses(
        (status = OK, body = AccountLimitsResponse),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn get_account_limits(
    user: User,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<AccountLimitsResponse>, ApiError> {
    let projects_count = db.count_projects_user_owns(&user.id).await?;
    let projects_limit = user.project_slots_limit()?;
    let active_projects_count = db.active_projects_user_owns(&user.id).await?.len();
    let active_projects_limit = user.project_active_limit()?;
    let certificate_count = db.count_user_domains_with_custom_cert(&user.id).await?;
    let certificate_limit = user.custom_domain_limit().0;

    Ok(Json(AccountLimitsResponse {
        projects_count: Some(projects_count as u32),
        projects_limit: Some(projects_limit),
        active_projects_count: Some(active_projects_count as u32),
        active_projects_limit: Some(active_projects_limit),
        certificate_count: Some(certificate_count as u32),
        certificate_limit: Some(certificate_limit),
    }))
}

#[utoipa::path(
    get,
    path = "/projects/{project}/limits",
    params(("project" = ProjectId, Path)),
    responses(
        (status = OK, body = ProjectLimitsResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_limits(
    UserAndProject {
        user,
        project,
        owner,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<ProjectLimitsResponse>, ApiError> {
    let active_limit = owner.project_active_limit()?;
    let active_project_ids = db.active_projects_user_owns(&owner.id).await?;
    let can_deploy = active_project_ids.len() < active_limit as usize
        || active_project_ids.contains(&project.id);

    let certificate_count = db
        .count_project_domains_with_custom_cert(&project.id)
        .await?;
    let certificate_limit = owner.custom_domain_limit().1;
    let can_add_certificate = (certificate_count as u32) < certificate_limit;

    let telemetry = owner.is_full_otel_export_eligible()?;

    let max_compute_tier = owner
        .allowed_compute_tiers()
        .last()
        .ok_or_else(|| ApiError::internal("expected at least one compute tier"))?
        .clone();

    Ok(Json(ProjectLimitsResponse {
        can_deploy: Some(can_deploy),
        can_add_certificate: Some(can_add_certificate),
        full_telemetry_enabled: Some(telemetry),
        max_compute_tier: Some(max_compute_tier),
    }))
}
