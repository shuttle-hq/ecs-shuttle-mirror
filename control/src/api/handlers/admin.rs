use std::str::FromStr;

use axum::{
    extract::{Path, Query, State},
    http::Method,
    Json,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::Value;
use shuttle_common::models::{
    error::{ApiError, ErrorContext},
    user::{
        AccountTier, CreateAccountRequest, SubscriptionRequest, UpdateAccountTierRequest,
        UserResponse,
    },
};
use stripe::SubscriptionId;
use tracing::{instrument, Span};

use crate::{
    api::{
        error::{NotFound, PermissionError, ProjectNotFound},
        extractors::{AdminUser, EmployeeUser, OrConsoleSystemUser, OrJanitorSystemUser},
        ApiState,
    },
    constants::flags::FF_ALB,
    email::ShuttleEmailData,
    state::{
        models::{Project, ProjectConfig},
        types::{CertId, ProjectId, UserId},
    },
};

use super::{delete_project_inner, deployment::make_redeployment};

#[instrument(skip_all, fields(
    shuttle.user.id = %user_id,
))]
pub async fn get_user(
    _: AdminUser<OrConsoleSystemUser>,
    State(ApiState { users, .. }): State<ApiState>,
    Path(user_id): Path<UserId>,
) -> Result<Json<UserResponse>, ApiError> {
    let user = users.get_user_by_id(&user_id).await?;

    Ok(Json(user.into_response()))
}

#[instrument(skip_all, fields(
    shuttle.user.auth0_id = %auth0_id,
    shuttle.user.id,
))]
pub async fn get_user_by_auth0_id(
    _: AdminUser<OrConsoleSystemUser>,
    State(ApiState { users, .. }): State<ApiState>,
    Path(auth0_id): Path<String>,
) -> Result<Json<UserResponse>, ApiError> {
    let user = users.get_user_by_auth0_id(&auth0_id).await?;
    Span::current().record("shuttle.user.id", user.id.as_ref());

    Ok(Json(user.into_response()))
}

#[utoipa::path(
    post,
    path = "/admin/account",
    request_body(content = CreateAccountRequest),
    responses(
        (status = OK, body = UserResponse, links(
            ("update_tier" = (
                operation_id = "put_account_tier",
                parameters(("user_id" = "$response.body#/id"))
            ))
        )),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.auth0_id = %req.auth0_id,
    shuttle.user.tier = %req.account_tier,
    shuttle.user.id,
))]
pub async fn post_account(
    _: AdminUser<OrConsoleSystemUser>,
    State(ApiState { db, users, .. }): State<ApiState>,
    Json(req): Json<CreateAccountRequest>,
) -> Result<Json<UserResponse>, ApiError> {
    let user = db.create_user(&req.auth0_id, req.account_tier).await?;
    Span::current().record("shuttle.user.id", user.id.as_ref());

    if let Err(e) = users.send_email(&user, ShuttleEmailData::Welcome).await {
        tracing::error!(
            error = &e as &dyn std::error::Error,
            "Failed to send welcome email"
        );
        // Don't fail the request if email sending fails
    }

    Ok(Json(user.into_response()))
}

#[instrument(skip_all, fields(
    shuttle.user.subscription.id = %payload.id,
    shuttle.user.id = %user_id,
))]
pub async fn post_subscription(
    _: AdminUser<OrConsoleSystemUser>,
    State(ApiState { users, .. }): State<ApiState>,
    Path(user_id): Path<UserId>,
    payload: Json<SubscriptionRequest>,
) -> Result<(), ApiError> {
    users
        .insert_subscription(&user_id, &payload.id, &payload.r#type, payload.quantity)
        .await?;

    Ok(())
}

#[instrument(skip_all, fields(
    shuttle.user.subscription.id = %subscription_id,
    shuttle.user.id = %user_id,
))]
pub async fn delete_subscription(
    _: AdminUser<OrConsoleSystemUser>,
    State(ApiState { users, .. }): State<ApiState>,
    Path((user_id, subscription_id)): Path<(UserId, String)>,
) -> Result<(), ApiError> {
    users
        .delete_subscription(&user_id, &subscription_id)
        .await?;

    Ok(())
}

#[instrument(skip_all)]
pub async fn put_or_delete_feature_flag(
    _: EmployeeUser,
    State(ApiState { db, .. }): State<ApiState>,
    Path((entity, flag)): Path<(String, String)>,
    method: Method,
) -> Result<(), ApiError> {
    match method {
        Method::PUT => db.set_feature_flag(&entity, &flag).await?,
        Method::DELETE => db.unset_feature_flag(&entity, &flag).await?,
        _ => unreachable!("https://music.youtube.com/watch?v=gDCRrvtY78g"),
    };

    Ok(())
}

#[utoipa::path(
    put,
    path = "/admin/users/{user_id}/account_tier",
    request_body(content = UpdateAccountTierRequest),
    params(("user_id" = UserId, Path)),
    responses(
        (status = OK),
        (status = NOT_FOUND),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all)]
pub async fn put_account_tier(
    _: AdminUser,
    State(ApiState { users, .. }): State<ApiState>,
    Path(user_id): Path<UserId>,
    Json(req): Json<UpdateAccountTierRequest>,
) -> Result<(), ApiError> {
    users.update_tier(&user_id, &req.account_tier).await?;

    Ok(())
}

#[instrument(skip_all)]
pub async fn suspend_user(
    _: AdminUser,
    State(ApiState { users, .. }): State<ApiState>,
    Path(user_id): Path<UserId>,
) -> Result<(), ApiError> {
    users.suspend_user(&user_id).await?;

    Ok(())
}

#[instrument(skip_all)]
pub async fn unsuspend_user(
    _: AdminUser,
    State(ApiState { users, .. }): State<ApiState>,
    Path(user_id): Path<UserId>,
) -> Result<(), ApiError> {
    users.unsuspend_user(&user_id).await?;

    Ok(())
}

#[allow(clippy::type_complexity)]
#[instrument(skip_all)]
pub async fn get_old_certificates(
    _: AdminUser,
    State(ApiState { db, .. }): State<ApiState>,
    // TODO: rather make a separate endpoint for acm certs? They may need to be handled differently,
    // to avoid ACM rate limiting.
) -> Result<Json<Vec<(CertId, String, Option<String>)>>, ApiError> {
    Ok(Json(db.get_old_certificates().await?))
}

#[instrument(skip_all, fields(
    shuttle.certificate.id = %cert_id,
))]
pub async fn put_renew_old_certificate(
    _: AdminUser,
    State(ApiState {
        acme,
        db,
        orchestrator,
        ..
    }): State<ApiState>,
    Path(cert_id): Path<CertId>,
) -> Result<Json<String>, ApiError> {
    let certificate = db.get_cert_by_id(&cert_id).await?;

    // We need to get the project and project owner user ID for ACM certs, since the orchestrator
    // needs those for creating a listener rule with the correct tags, on the correct listener.
    let (_, _, project_id) = db
        .get_domain_by_fqdn(&certificate.subject)
        .await?
        .ok_or(NotFound("domain record found for certificate subject"))?;

    let project = db
        .project_by_id(&project_id)
        .await?
        .ok_or(NotFound("project this domain relates to"))?;

    // If the old cert had an ACM cert arn, prompt the ACME client to use the ALB/ACM cert flow to
    // provision the new cert.
    let cpk = acme
        .request_new_cert(
            &certificate.subject,
            &project_id,
            &project.user_id,
            certificate.acm_cert_arn.is_some(),
        )
        .await?;
    tracing::info!("Renewed certificate for {}", certificate.subject);

    // The existing cert had an ACM arn, so we upsert the renewed cert into ACM by passing the arn
    // to the ACM import call.
    if let Some(acm_cert_arn) = certificate.acm_cert_arn {
        // NOTE: the import certificate ACM API call has a quota of 1 RPS, so renewal requests
        // should be spaced out.
        orchestrator
            .upsert_cert_and_register_listener(
                &project.id,
                &project.user_id,
                &cpk,
                Some(acm_cert_arn),
            )
            .await?;
    } else {
        db.create_or_update_cert(&cert_id, &cpk).await?;
    }

    Ok(Json(format!(
        "Renewed certificate for {}, {}",
        certificate.id, certificate.subject,
    )))
}

#[instrument(skip_all)]
pub async fn get_gc_free_tier(
    _: AdminUser<OrJanitorSystemUser>,
    State(ApiState { db, .. }): State<ApiState>,
    Path(days): Path<i64>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(
        db.get_free_tier_projects_for_gc(days)
            .await?
            .into_iter()
            .map(|p| p.id.to_string())
            .collect(),
    ))
}

#[instrument(skip_all)]
pub async fn get_gc_shuttlings(
    _: AdminUser<OrJanitorSystemUser>,
    State(ApiState { db, .. }): State<ApiState>,
    Path(minutes): Path<i64>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(
        db.get_shuttlings_projects_for_gc(minutes)
            .await?
            .into_iter()
            .map(|p| p.id.to_string())
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct StopProjectQuery {
    notify: Option<bool>,
}

#[instrument(skip_all, fields(
    shuttle.project.id = %project_id,
))]
pub async fn stop_inactive_project(
    _: AdminUser<OrJanitorSystemUser>,
    State(ApiState {
        db,
        orchestrator,
        users,
        ..
    }): State<ApiState>,
    Path(project_id): Path<ProjectId>,
    Query(query): Query<StopProjectQuery>,
) -> Result<Json<String>, ApiError> {
    let project = db
        .project_by_id(&project_id)
        .await?
        .ok_or(NotFound("project"))?;
    let user = users.get_user_by_id(&project.user_id).await?;

    let s = orchestrator
        .stop_service_if_exists(&project)
        .await
        .context_internal_error("Failed to stop service")?;
    // NOTE: this is Some regardless of if the service was already scaled to 0 before the call,
    // so this endpoint should be called under the condition that the service is running.
    let sent = if s.is_some() && query.notify.is_some_and(|t| t) {
        users
            .send_email(
                &user,
                ShuttleEmailData::InactiveProjectCleanup {
                    project_name: project.name,
                    project_id,
                    stop_time: Utc::now(),
                },
            )
            .await?
    } else {
        false
    };

    Ok(Json(format!(
        "Stopping running deployment(s) in {} {}",
        project.id,
        if sent { "and emailed user" } else { "" },
    )))
}

#[instrument(skip_all, fields(
    shuttle.user.id,
))]
pub async fn get_user_everything(
    _: AdminUser,
    State(ApiState { db, users, .. }): State<ApiState>,
    // takes query in body instead of path since it might contain email address
    Json(query): Json<String>,
) -> Result<Json<Value>, ApiError> {
    let uid = if let Ok(uid) = UserId::from_str(&query) {
        uid
    } else if let Ok(pid) = ProjectId::from_str(&query) {
        db.project_by_id(&pid)
            .await?
            .ok_or(ProjectNotFound(query))?
            .user_id
    } else if let Ok(sub_id) = SubscriptionId::from_str(&query) {
        db.get_subscription(&sub_id)
            .await?
            .ok_or(NotFound("subscription"))?
            .user_id
    } else if query.contains('@') {
        let users = users.get_bare_users_by_email(&query).await?;
        match users.len() {
            0 => return Ok(Json(serde_json::json!("no user found"))),
            1 => users.into_iter().next().unwrap().id,
            _ => {
                let uids = users
                    .into_iter()
                    .map(|u| u.id.to_string())
                    .collect::<Vec<_>>();
                return Ok(Json(
                    serde_json::json!({"message": "multiple users found", "users": uids}),
                ));
            }
        }
        // todo project name lookup
    } else {
        return Ok(Json(serde_json::json!("unknown identifier / not found")));
    };
    Span::current().record("shuttle.user.id", uid.as_ref());
    let user = users.get_user_by_id(&uid).await?;
    let projects = db.get_projects_user_owns(&uid).await?;
    let auth0_user = users.get_auth0_user(&user).await?;

    let mut response_list = Vec::new();
    for project in projects {
        let state = db
            .current_deployment_with_optional_build(&project.id)
            .await?
            .map(|depl| depl.state());
        let uris = db
            .get_all_project_domains(&project.id)
            .await?
            .into_iter()
            .map(|(fqdn, _)| format!("https://{fqdn}"))
            .collect::<Vec<_>>();
        let repo = db.get_project_gh_repo(&project.id).await?;

        response_list.push(project.into_response(
            state,
            uris,
            repo.map(|(r, l)| l.into_response(r)),
            project.user_id == user.id,
        ));
    }

    Ok(Json(serde_json::json!({
        "user": user.into_response(),
        "auth0_user": auth0_user,
        "project_count": response_list.len(),
        "projects": response_list,
    })))
}

/// Return all data for a given project, including full project config.
#[instrument(skip_all, fields(
    shuttle.project.id = %project_id
))]
pub async fn get_all_project_data(
    _: AdminUser,
    State(ApiState { db, .. }): State<ApiState>,
    Path(project_id): Path<ProjectId>,
) -> Result<Json<Project>, ApiError> {
    let project = db
        .project_by_id(&project_id)
        .await?
        .ok_or(NotFound("project"))?;

    Ok(Json(project))
}

/// Update a project to use an ALB, then re-deploy it if there has been a deployment, and if there
/// was a cloudmap service, start a task to delete it.
#[instrument(skip_all, fields(
    shuttle.project.id = project_id.as_ref(),
))]
pub async fn upgrade_project_to_alb_and_redeploy(
    _: AdminUser,
    State(ApiState {
        db,
        builder_api,
        orchestrator,
        provisioner,
        users,
        ..
    }): State<ApiState>,
    Path(project_id): Path<ProjectId>,
) -> Result<Json<Project>, ApiError> {
    let project = db
        .project_by_id(&project_id)
        .await?
        .ok_or(NotFound("project"))?;

    if project.config.is_alb() {
        return Err(ApiError::bad_request(
            "this project is already configured to use an ALB",
        ));
    }

    let owner = users.get_user_by_id(&project.user_id).await?;
    if !owner.has_flag(FF_ALB)? {
        return Err(ApiError::forbidden(
            "the owner of this project does not have the ALB feature flag enabled",
        ));
    }

    // Extract the cloudmap service id and cluster arn from the existing config, so we can delete
    // the cloudmap service after re-deploying the service with an ALB.
    let cloudmap_service_id = project.config.cloudmap_service_id();
    let cluster_arn = project.config.cluster_arn();

    let alb_config = ProjectConfig::ALB {
        cluster_arn: project.config.cluster_arn().to_string(),
        compute_tier: project.config.compute_tier().clone(),
        replicas: ProjectConfig::DEFAULT_REPLICAS,
        architecture: None,
    };

    db.set_project_config(&project.id, &alb_config).await?;

    // Update the project struct as well, not just the state, it's what will be used for the
    // re-deployment.
    let mut project = project.clone();
    project.config = alb_config;

    if let Some(deployment) = db
        .current_deployment_with_optional_build(&project.id)
        .await?
    {
        // The config has been updated, initiate a re-deployment, which will run in the background.
        make_redeployment(
            db.clone(),
            orchestrator.clone(),
            provisioner,
            builder_api,
            &project,
            &owner,
            deployment,
        )
        .await?;
    };

    // Initiate deletion of the cloudmap service as a background task, if one existed.
    // NOTE: there is a risk of this service not being deleted, due to e.g. the control service
    // shutting down ungracefully, with the background task not completing.
    if let Some(cloudmap_service_id) = cloudmap_service_id {
        orchestrator
            .start_cloudmap_service_deletion(&project.id, cloudmap_service_id, cluster_arn)
            .await?;
    }

    // Retrieve the full project after the update to confirm the new config to the caller.
    let project = db
        .project_by_id(&project.id)
        .await?
        .ok_or(NotFound("project"))?;

    Ok(Json(project))
}

#[instrument(skip_all, fields(
    shuttle.user.id = %user_id,
))]
pub async fn delete_user(
    _: AdminUser,
    State(state): State<ApiState>,
    Path(user_id): Path<UserId>,
) -> Result<Json<String>, ApiError> {
    let user = state.users.get_user_by_id(&user_id).await?;
    // Deny deleting users who are Pro+ or have existing subscriptions.
    // This is mainly a safe-guard, and not a rule.
    // If a user denied by this check needs to be deleted anyways, take manual action.
    if (user.is_pro() && user.account_tier != AccountTier::CancelledPro)
        || user.subscriptions.as_ref().is_some_and(|s| !s.is_empty())
    {
        return Err(PermissionError(String::from(
            "User appears to be Pro+ or have active subscriptions",
        ))
        .into());
    }

    for project in state.db.get_projects_user_owns(&user_id).await? {
        delete_project_inner(state.clone(), project).await?;
        // try avoiding aws ratelimits
        tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
    }

    let msg = format!("Deleted user {}", user.id);
    state.users.delete_user(user).await?;

    Ok(Json(msg))
}

#[instrument(skip_all)]
pub async fn users_for_protrial_downgrade(
    _: AdminUser<OrJanitorSystemUser>,
    State(state): State<ApiState>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(state.db.users_for_protrial_downgrade().await?))
}

#[instrument(skip_all, fields(
    shuttle.user.id = %user_id,
))]
pub async fn downgrade_user_to_community(
    _: AdminUser<OrJanitorSystemUser>,
    State(state): State<ApiState>,
    Path(user_id): Path<UserId>,
) -> Result<Json<String>, ApiError> {
    let user = state.users.get_user_by_id(&user_id).await?;
    if user.account_tier != AccountTier::ProTrial {
        return Err(ApiError::internal(
            "Only ProTrial users can be downgraded currently",
        ));
    }

    let projects = state.db.get_projects_user_owns(&user_id).await?;
    for p in &projects {
        state.orchestrator.stop_service_if_exists(p).await?;
    }
    let tier = AccountTier::Basic;
    state.users.update_tier(&user_id, &tier).await?;

    Ok(Json(format!(
        "Set {} to {}. Stopped services in {} projects.",
        user.id,
        tier,
        projects.len()
    )))
}

#[instrument(skip_all)]
pub async fn get_projects_for_retention_policy(
    _: AdminUser<OrJanitorSystemUser>,
    State(state): State<ApiState>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(state.db.new_projects(7).await?))
}

#[instrument(skip_all, fields(
    shuttle.project.id = %project_id,
))]
pub async fn put_log_retention_policy(
    _: AdminUser<OrJanitorSystemUser>,
    State(state): State<ApiState>,
    Path(project_id): Path<ProjectId>,
) -> Result<Json<String>, ApiError> {
    let project = state
        .db
        .project_by_id(&project_id)
        .await?
        .ok_or(NotFound("project"))?;
    state
        .logs_api
        .set_log_group_retention_policy(&project)
        .await?;

    Ok(Json(format!("Set log retention policy for {project_id}.")))
}
