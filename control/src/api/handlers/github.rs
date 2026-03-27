use std::{sync::Arc, time::Duration};

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Redirect},
    Json,
};
use bytes::Bytes;
use futures_util::FutureExt;
use hmac::{Hmac, Mac};
use http::{HeaderMap, StatusCode};
use octocrab::models::{
    webhook_events::{
        payload::{
            InstallationRepositoriesWebhookEventAction, InstallationWebhookEventAction,
            PushWebhookEventPayload, RepositoryWebhookEventAction,
        },
        EventInstallation, WebhookEvent, WebhookEventPayload, WebhookEventType,
    },
    Repository, StatusState,
};
use serde::Deserialize;
use sha2::Sha256;
use shuttle_common::models::{
    deployment::DeploymentState,
    error::ApiError,
    github::{
        CreateDeploymentFromGithubRequest, GetGithubRepoBranchesResponse, GithubBranch,
        GithubDeployerDeployRequest, GithubInstallationGenerateRepoRequest,
        GithubInstallationsResponse, LinkGithubRepoRequest, UpdateGithubRepoBranchRequest,
    },
};
use subtle::ConstantTimeEq;
use tracing::{info_span, instrument, Instrument, Span};
use ulid::Ulid;

use crate::{
    api::{
        error::{Internal, PermissionError},
        extractors::UserAndProject,
        ApiState,
    },
    constants::DEPLOYMENT_CREATED_VIA_GITHUB,
    github::GitHubApi,
    orchestrator::BackgroundHandler,
    state::{users::User, Database},
};

#[derive(Deserialize)]
pub struct NewGithubConnectionQuery {
    from: Option<String>,
}

#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn new_connect_github_session(
    user: User,
    State(ApiState { db, github, .. }): State<ApiState>,
    Query(q): Query<NewGithubConnectionQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let token_id = Ulid::new().to_string();
    db.create_gh_connection(&token_id, &user.id, q.from.as_deref())
        .await?;

    let uri = format!(
        "https://github.com/apps/{}/installations/new?state={}",
        github.app_url_name, token_id,
    );
    Ok(Json(serde_json::json!({"location": uri})))
}

#[derive(Deserialize)]
pub struct CompleteGithubConnectionQuery {
    state: String,
    installation_id: i64,
    setup_action: String,
}

#[instrument(skip_all, fields())]
pub async fn complete_connect_github_session(
    State(ApiState {
        shuttle_env, db, ..
    }): State<ApiState>,
    Query(q): Query<CompleteGithubConnectionQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if q.setup_action != "install" {
        return Err(Internal("Unimplemented setup_action").into());
    }

    let from_url = db
        .connect_gh_connection(&q.state, q.installation_id)
        .await?;

    Ok(Redirect::temporary(from_url.as_deref().unwrap_or(
        &format!("{}/account/integrations", shuttle_env.console_base_url()),
    )))
}

#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn get_github_installations(
    user: User,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<GithubInstallationsResponse>, ApiError> {
    let accs = db.gh_installation_accounts(&user.id).await?;
    let repos = db.gh_installation_repos(&user.id).await?;

    Ok(Json(GithubInstallationsResponse {
        accounts: accs.into_iter().map(|i| i.into_response()).collect(),
        repos: repos.into_iter().map(|i| i.into_response()).collect(),
    }))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn post_project_github_repo(
    UserAndProject {
        project,
        user,
        is_owner,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Json(req): Json<LinkGithubRepoRequest>,
) -> Result<Json<String>, ApiError> {
    // only the owner can link a repo from the owner's installation
    if !user.is_admin()
        && !is_owner
        && !db
            .check_user_gh_installation(&user.id, req.installation_id as i64)
            .await?
    {
        return Err(
            PermissionError("Only project owners can link a github repo".to_owned()).into(),
        );
    }

    // better error message if linking to a repo which is already linked elsewhere
    if let Some((_, link)) = db
        .find_project_gh_repo_by_ids(req.installation_id as i64, req.repo_id as i64)
        .await?
    {
        // linking again to same project is not disallowed, error when linking to other project
        if link.project_id != project.id {
            return Err(ApiError::forbidden(format!(
                "Repository is already linked to {}",
                link.project_id
            )));
        }
    }

    db.set_project_gh_repo(req.installation_id as i64, req.repo_id as i64, &project.id)
        .await?;

    Ok(Json("Updated project's linked GitHub repo".to_owned()))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project_github_repo(
    UserAndProject {
        project,
        user,
        is_owner,
        ..
    }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    // only the owner can unlink a repo
    if !user.is_admin() && !is_owner {
        return Err(
            PermissionError("Only project owners can unlink github repo".to_owned()).into(),
        );
    }

    db.delete_project_gh_repo(&project.id, true).await?;

    Ok(Json("Unlinked project's linked GitHub repo".to_owned()))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn put_project_github_repo_branch(
    UserAndProject { project, user, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
    Json(req): Json<UpdateGithubRepoBranchRequest>,
) -> Result<Json<String>, ApiError> {
    // Anyone with project access can modify the auto-deployments branch

    db.set_project_gh_repo_branch(&project.id, &req.branch)
        .await?;

    Ok(Json("Updated project's linked GitHub branch".to_owned()))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_project_github_repo_branch(
    UserAndProject { project, user, .. }: UserAndProject,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    // Anyone with project access can modify the auto-deployments branch

    db.delete_project_gh_repo_branch(&project.id).await?;

    Ok(Json("Deleted project's linked GitHub branch".to_owned()))
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
))]
pub async fn get_project_github_repo_branches(
    UserAndProject { project, user, .. }: UserAndProject,
    State(ApiState { db, github, .. }): State<ApiState>,
) -> Result<Json<GetGithubRepoBranchesResponse>, ApiError> {
    let Some((repo, _)) = db.get_project_gh_repo(&project.id).await? else {
        return Err(ApiError::bad_request("No repository linked to project"));
    };
    let (client, _) = github
        .get_installation_client((repo.installation_id as u64).into(), None)
        .await?;
    let branches = github
        .list_branches(&client, &repo.owner, &repo.name)
        .await?
        .into_iter()
        .map(|b| GithubBranch {
            name: b.name,
            protected: b.protected,
        })
        .collect();

    Ok(Json(GetGithubRepoBranchesResponse { branches }))
}

#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn post_generate_repo(
    user: User,
    State(ApiState { db, github, .. }): State<ApiState>,
    Json(req): Json<GithubInstallationGenerateRepoRequest>,
) -> Result<Json<u64>, ApiError> {
    if !user.is_admin()
        && !db
            .check_user_gh_installation(&user.id, req.installation_id as i64)
            .await?
    {
        return Err(PermissionError(
            "Only installation owners can generate a github repo".to_owned(),
        )
        .into());
    }

    let client = github
        .get_installation_client((req.installation_id as u64).into(), None)
        .await?
        .0;
    let id = github.generate_repo_from_template(&client, &req).await?.id;

    Ok(Json(id.0))
}

fn hmac_sha256_signature(secret: &[u8], payload: &[u8]) -> Result<String, ApiError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret)
        .map_err(|_| ApiError::internal("invalid hmac key"))?;
    mac.update(payload);
    let result = mac.finalize();

    Ok(hex::encode(result.into_bytes()))
}

#[instrument(skip_all, fields(
    payload.length = payload.len(),
))]
fn verify_github_signature(
    secret: &[u8],
    payload: &[u8],
    expected_signature: &str,
) -> Result<(), ApiError> {
    let hex = hmac_sha256_signature(secret, payload)?;
    let signature = format!("sha256={}", hex);
    // constant-time equality check
    if signature
        .as_bytes()
        .ct_ne(expected_signature.as_bytes())
        .into()
    {
        return Err(ApiError::bad_request("invalid github signature"));
    }

    Ok(())
}

#[instrument(skip_all, fields(
    github.delivery.id,
    github.event,
))]
pub async fn github_webhook_handler(
    headers: HeaderMap,
    State(ApiState { db, github, bg, .. }): State<ApiState>,
    body: Bytes,
) -> Result<&'static str, ApiError> {
    // verify github signature https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries
    let Some(signature) = headers
        .get("X-Hub-Signature-256")
        .and_then(|v| v.to_str().ok())
    else {
        return Err(ApiError::bad_request("invalid github signature header"));
    };
    verify_github_signature(github.webhook_secret.as_bytes(), &body, signature)?;

    let Some(delivery) = headers
        .get("X-GitHub-Delivery")
        .and_then(|v| v.to_str().ok())
    else {
        return Err(ApiError::bad_request("invalid github delivery header"));
    };
    Span::current().record("github.delivery.id", delivery);
    let Some(event_type) = headers.get("X-GitHub-Event").and_then(|v| v.to_str().ok()) else {
        return Err(ApiError::bad_request("invalid github event header"));
    };
    Span::current().record("github.event", event_type);

    let event = WebhookEvent::try_from_header_and_body(event_type, &body)
        .map_err(|e| ApiError::internal_safe("event deser error", e))?;
    match (&event.kind, event.specific) {
        (WebhookEventType::Ping, WebhookEventPayload::Ping(_)) => (), // noop
        (WebhookEventType::Push, WebhookEventPayload::Push(payload)) => {
            let Some(installation) = event.installation else {
                return Err(ApiError::bad_request("no installation in event"));
            };
            let Some(repository) = event.repository else {
                return Err(ApiError::bad_request("no repository in event"));
            };

            return handle_push_event(db, github, bg, payload, installation, repository).await;
        }
        (WebhookEventType::Installation, WebhookEventPayload::Installation(payload)) => {
            let Some(EventInstallation::Full(installation)) = event.installation else {
                return Err(ApiError::bad_request("no full installation in event"));
            };
            match payload.action {
                InstallationWebhookEventAction::Created => {
                    db.create_gh_installation(
                        installation.id.0 as i64,
                        installation.account.id.0 as i64,
                        &installation.account.login,
                        &installation.account.r#type,
                    )
                    .await?;
                    // add initial repos
                    if let Some(ref repos) = payload.repositories {
                        if !repos.is_empty() {
                            db.add_gh_installation_repos(
                                installation.id.0 as i64,
                                repos.iter().map(|r| {
                                    let (owner, name) = r
                                        .full_name
                                        .split_once('/')
                                        .expect("repo full name to have slash");
                                    (r.id.0 as i64, owner, name)
                                }),
                            )
                            .await?;
                        }
                    }
                }
                InstallationWebhookEventAction::Deleted => {
                    db.delete_gh_installation(installation.id.0 as i64).await?;
                }
                _ => {
                    return Err(ApiError::new("Unimplemented", StatusCode::ACCEPTED));
                }
            }
        }
        (
            WebhookEventType::InstallationRepositories,
            WebhookEventPayload::InstallationRepositories(payload),
        ) => {
            let Some(installation) = event.installation else {
                return Err(ApiError::bad_request("no installation in event"));
            };
            match payload.action {
                InstallationRepositoriesWebhookEventAction::Added => {
                    if !payload.repositories_added.is_empty() {
                        db.add_gh_installation_repos(
                            installation.id().0 as i64,
                            payload.repositories_added.iter().map(|r| {
                                let (owner, name) = r
                                    .full_name
                                    .split_once('/')
                                    .expect("repo full name to have slash");
                                (r.id.0 as i64, owner, name)
                            }),
                        )
                        .await?;
                    }
                }
                InstallationRepositoriesWebhookEventAction::Removed => {
                    if !payload.repositories_removed.is_empty() {
                        db.delete_gh_installation_repos(
                            installation.id().0 as i64,
                            payload.repositories_removed.iter().map(|r| r.id.0 as i64),
                        )
                        .await?;
                    }
                }
                _ => return Err(ApiError::new("Unimplemented", StatusCode::ACCEPTED)),
            }
        }
        (
            WebhookEventType::InstallationTarget,
            WebhookEventPayload::InstallationTarget(_payload),
        ) => {
            return Err(ApiError::new("Unimplemented", StatusCode::ACCEPTED));
        }
        (WebhookEventType::Repository, WebhookEventPayload::Repository(payload)) => {
            let Some(installation) = event.installation else {
                return Err(ApiError::bad_request("no installation in event"));
            };
            let Some(repository) = event.repository else {
                return Err(ApiError::bad_request("no repository in event"));
            };
            match payload.action {
                // Only the Renamed event is handled.
                // Repositories created and added to the installation triggers InstallationRepositories Added events,
                // so the Added event here should not be needed for anything.
                RepositoryWebhookEventAction::Renamed => {
                    if payload
                        .changes
                        .is_some_and(|c| c.repository.is_some_and(|r| r.name.is_some()))
                    {
                        db.rename_gh_installation_repo(
                            installation.id().0 as i64,
                            repository.id.0 as i64,
                            &repository.name,
                        )
                        .await?;
                    }
                }
                _ => return Err(ApiError::new("Unimplemented", StatusCode::ACCEPTED)),
            }
        }
        _ => {
            return Err(ApiError::internal(
                "Ignored event due to unexpected type/payload",
            ));
        }
    };

    Ok("Processed event")
}

#[instrument(skip_all, fields(
    shuttle.gh_installation.id = installation.id().0,
    shuttle.gh_installation_repo.id = repository.id.0,
    shuttle.project.id,
))]
async fn handle_push_event(
    db: Database,
    github: Arc<GitHubApi>,
    bg: Arc<BackgroundHandler>,
    payload: Box<PushWebhookEventPayload>,
    installation: EventInstallation,
    repository: Repository,
) -> Result<&'static str, ApiError> {
    let commit_ref = payload.after;
    let branch_ref = payload.r#ref;
    let owner = repository
        .owner
        .and_then(|a| a.name)
        .ok_or(Internal("repository without an owner"))?;
    let repo = repository.name;
    let repo_id = repository.id;
    let installation_id = installation.id();
    let commit_msg = payload.head_commit.map(|c| c.message);

    let (branch, project_id) =
        db.find_project_gh_repo_by_ids(
            installation_id.0 as i64,
            repo_id.0 as i64
        )
        .await?
        .and_then(|(_, rl)| rl.branch.map(|b| (b, rl.project_id)))
        .ok_or_else(|| ApiError::new(
            "No configured Shuttle Project and git branch found for this GitHub App installation + repo",
            StatusCode::ACCEPTED,
        ))?;
    let current_span = Span::current();
    current_span.record("shuttle.project.id", project_id.as_ref());
    if branch_ref != format!("refs/heads/{branch}") {
        return Ok("Push ref did not match configured branch, ignoring");
    }
    tracing::info!("proceeding to deploy from push event");

    let (client, token) = github
        .get_installation_client(installation_id, Some(&repo))
        .await?;

    let fut_span = info_span!("push_deploy_repo");
    fut_span.follows_from(current_span);
    // github webhook delivery has a 10s timeout, so move this to a background job as deploy_repo might take a few seconds
    let fut = tokio::time::timeout(Duration::from_secs(30), async move {
        // try to start the deployment and send an update to github best-effort
        match github
            .deploy_repo(GithubDeployerDeployRequest {
                personal_token: token.token,
                owner: owner.clone(),
                repo: repo.clone(),
                commit_ref: commit_ref.clone(),
                commit_msg,
                branch,
                project_id: project_id.to_string(),
            })
            .await
            .map_err(ApiError::from)
        {
            Ok(depl_id) => {
                let _ = github
                    .update_github_commit_status(
                        &client,
                        &owner,
                        &repo,
                        &commit_ref,
                        StatusState::Pending,
                        "Started deployment",
                        &github.make_console_status_url(&project_id, Some(&depl_id)),
                    )
                    .await
                    .map_err(ApiError::from);
            }
            Err(e) => {
                // Try best-effort to create a symbolic failed deployment with the error
                // and update github status
                let depl = db
                    .create_deployment_symbolic(
                        &project_id,
                        DeploymentState::Failed,
                        Some(e.message()),
                        Some(DEPLOYMENT_CREATED_VIA_GITHUB),
                    )
                    .await
                    .map_err(ApiError::from);
                let _ = github
                    .update_github_commit_status(
                        &client,
                        &owner,
                        &repo,
                        &commit_ref,
                        StatusState::Failure,
                        "Starting deployment failed",
                        &github
                            .make_console_status_url(&project_id, depl.ok().map(|d| d.id).as_ref()),
                    )
                    .await
                    .map_err(ApiError::from);
            }
        }
    })
    .map(|_| ())
    .instrument(fut_span);

    if let Err(err) = bg.try_start_task(fut).await {
        // Shouldn't happen since we shutdown the axum server first
        tracing::error!(error = %err, "couldn't start task");
    }

    return Ok("Attempting to start deployment");
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.user.id = %user.id,
    shuttle.deployment.id,
))]
pub async fn post_create_deployment_from_github(
    UserAndProject { user, project, .. }: UserAndProject,
    State(ApiState { db, github, .. }): State<ApiState>,
    Json(req): Json<CreateDeploymentFromGithubRequest>,
) -> Result<Json<String>, ApiError> {
    let Some((repo, _)) = db.get_project_gh_repo(&project.id).await? else {
        return Err(ApiError::bad_request("No repository linked to project"));
    };
    let (client, token) = github
        .get_installation_client((repo.installation_id as u64).into(), None)
        .await?;
    let commit = github
        .get_commit_info(&client, &repo.owner, &repo.name, &req.branch)
        .await?;
    let depl_id = match github
        .deploy_repo(GithubDeployerDeployRequest {
            personal_token: token.token,
            owner: repo.owner,
            repo: repo.name,
            commit_ref: commit.sha,
            commit_msg: Some(commit.commit.message),
            branch: req.branch,
            project_id: project.id.to_string(),
        })
        .await
        .map_err(ApiError::from)
    {
        Ok(depl_id) => depl_id,
        Err(e) => {
            db.create_deployment_symbolic(
                &project.id,
                DeploymentState::Failed,
                Some(e.message()),
                Some(DEPLOYMENT_CREATED_VIA_GITHUB),
            )
            .await?
            .id
        }
    };
    Span::current().record("shuttle.deployment.id", depl_id.as_ref());

    Ok(Json(depl_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature() {
        // example values from https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries#testing-the-webhook-payload-validation
        assert_eq!(
            hmac_sha256_signature(b"It's a Secret to Everybody", b"Hello, World!").unwrap(),
            "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
        );
        verify_github_signature(
            b"It's a Secret to Everybody",
            b"Hello, World!",
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17",
        )
        .unwrap();
    }
}
