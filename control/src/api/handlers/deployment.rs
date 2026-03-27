use std::{str::FromStr, sync::Arc, time::Duration};

use futures_util::FutureExt;
use http::StatusCode;
use shuttle_common::models::{
    deployment::{
        BuildArgs, DeploymentRequestBuildArchive, DeploymentRequestImage, DeploymentState,
    },
    error::ApiError,
};
use tracing::{info_span, instrument, Instrument, Span};

use crate::{
    api::{
        error::{
            ImageNotFound, Internal, MissingField, OutdatedVersion, PermissionError,
            TooManyActiveDeployments,
        },
        handlers::infra::{apply_infra, plan_infra},
        MIN_SHUTTLE_RUNTIME_VERSION, MIN_SHUTTLE_RUNTIME_VERSION_SEMVER,
    },
    builder::BuilderApi,
    constants::PROJECT_CONCURRENT_BUILD_LIMIT,
    orchestrator::{deployment::Summary as EcsDeploymentSummary, BackgroundHandler, Orchestrator},
    provisioner::Provisioner,
    state::{
        models::{BuildArchitecture, BuildStatus, Deployment, Project},
        types::DeploymentId,
        users::User,
        Database,
    },
};

/// How often a pending deployment should check the build status in the db.
const BUILD_STATUS_POLL_SLEEP: Duration = Duration::from_millis(5000);
/// Max time for a pending deployment to wait for a build.
const BUILD_STATUS_TIMEOUT: Duration = Duration::from_secs(60 * 30);

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.deployment.id = %deployment.id,
    shuttle.deployment.image,
))]
async fn start_deployment(
    db: &Database,
    orchestrator: Arc<Orchestrator>,
    project: &Project,
    owner: &User,
    deployment: &Deployment,
    arch: BuildArchitecture,
) -> Result<(), ApiError> {
    let image_tag = deployment
        .image_tag
        .as_ref()
        .ok_or_else(|| ApiError::internal("deployment attempted without an image tag"))?;
    Span::current().record("shuttle.deployment.image", image_tag);

    let ecs_services = orchestrator
        .describe_services(&[&project.id], project.config.cluster_arn())
        .await?;

    // ECS will fail if there are more than 5 active deployments and we try starting one more:
    // * `Encountered an ECS error: InvalidParameterException: 5 active deployments exist, unable to create new deployment.`
    let active_deployments_count = ecs_services
        .first()
        .map(|s| s.deployments().len())
        .unwrap_or_default();
    if active_deployments_count >= 5 {
        return Err(TooManyActiveDeployments.into());
    }

    let secret = db.project_secret(&project.id).await?;
    let ecs_service = match orchestrator
        .start_or_update_service(
            project,
            owner,
            &secret,
            image_tag,
            deployment.id.as_ref(),
            arch,
        )
        .await
    {
        Ok(service) => service,
        err @ Err(_) => {
            db.set_deployment_state_internal(&deployment.id, &DeploymentState::Failed)
                .await?;
            err?
        }
    };

    let Some(deployments) = ecs_service.and_then(|s| s.deployments) else {
        return Err(ApiError::internal("missing ECS service deployments"));
    };

    // Make sure to link the ECS deployment to the newly created Shuttle deployment. If this fails
    // there is no way to update the deployment internally.
    let primary_ecs_deployment = EcsDeploymentSummary::primary_deployment(&deployments)?;
    db.set_ecs_deployment_id(&deployment.id, &primary_ecs_deployment.id)
        .await?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.deployment.id,
    shuttle.build.id,
    shuttle.runtime.version,
))]
pub async fn make_build_deployment(
    req: DeploymentRequestBuildArchive,
    db: Database,
    orchestrator: Arc<Orchestrator>,
    provisioner: Arc<Provisioner>,
    project: &Project,
    owner: &User,
    builder_api: Arc<BuilderApi>,
    bg: Arc<BackgroundHandler>,
    created_via: Option<&str>,
) -> Result<Deployment, ApiError> {
    let infra = req.infra;
    // "Plan" the infra (authorize the requested changes)
    if let Some(ref infra) = infra {
        plan_infra(project.clone(), owner, infra, db.clone()).await?;
    }

    let current_span = Span::current();

    // Check if deployment has a reason to be denied
    // 1. Check build args and runtime version
    let build_args = req.build_args.ok_or(MissingField)?;
    if let Some(actual_version) = match &build_args {
        BuildArgs::Rust(rust_args) => {
            rust_args
                .shuttle_runtime_version
                .as_ref()
                .and_then(|incoming_version| {
                    current_span.record("shuttle.runtime.version", incoming_version);
                    semver::Version::parse(incoming_version)
                        .is_ok_and(|ver| {
                            ver < *MIN_SHUTTLE_RUNTIME_VERSION_SEMVER.get_or_init(|| {
                                semver::Version::from_str(MIN_SHUTTLE_RUNTIME_VERSION).unwrap()
                            })
                        })
                        .then_some(incoming_version.clone())
                })
        }
    } {
        return Err(OutdatedVersion {
            what: "shuttle-runtime",
            r#where: "deployment request",
            minimum: MIN_SHUTTLE_RUNTIME_VERSION,
            actual: actual_version.as_str(),
        }
        .into());
    }
    // 2. Check number of ongoing builds
    let in_progress_builds = db.project_in_progress_build_count(&project.id).await?;
    if in_progress_builds >= PROJECT_CONCURRENT_BUILD_LIMIT as i64 {
        return Err(ApiError::new(
            format!(
                "The max limit for concurrent deployment builds per project is \
                {PROJECT_CONCURRENT_BUILD_LIMIT}, and you have {in_progress_builds} builds in \
                progress. Wait for one or more builds to finish before trying again."
            ),
            StatusCode::TOO_MANY_REQUESTS,
        ));
    }

    // Go on to create the deployment and build

    let repo_uri = project
        .repo_uri
        .as_ref()
        .ok_or(Internal("expected project to have a repo"))?;
    // TODO: here we create the deployment with the pending state, but the actual ECS deployment
    // hasn't started yet, it starts after the build is completed, and at the end of that it will go
    // back to the pending state. We should rather have a new initial state, like Created.
    let shuttle_deployment = db
        .create_deployment_with_build(
            &project.id,
            project.config.cluster_arn(),
            repo_uri,
            &req.build_meta.unwrap_or_default(),
            created_via,
        )
        .await?;
    current_span.record("shuttle.deployment.id", shuttle_deployment.id.as_ref());

    let db_build_id = shuttle_deployment
        .build
        .as_ref()
        .ok_or(Internal("expected deployment to have build"))?
        .id
        .clone();
    current_span.record("shuttle.build.id", db_build_id.as_ref());

    let codebuild_project_name = project.id.as_ref();
    let arch = project
        .config
        .architecture()
        .unwrap_or_else(|| owner.default_build_arch());

    let cb_build_id = match builder_api
        .create_cb_build(
            codebuild_project_name,
            project.id.as_ref(),
            shuttle_deployment.id.as_ref(),
            db_build_id.as_ref(),
            &req.archive_version_id,
            repo_uri,
            &build_args,
            arch,
        )
        .await
    {
        // Record build status before returning
        Ok(code_build_id) => {
            db.update_code_build_id(&db_build_id, &code_build_id)
                .await?;
            db.update_build_status(&db_build_id, BuildStatus::InProgress)
                .await?;
            code_build_id
        }
        Err(err) => {
            if cfg!(feature = "local") {
                // CodeBuild is not supported in LocalStack, so skip this part.
                // code_build_id needs to be unique in db, so use a random-ish string here.
                let mocked_id = format!("mocked_{}", ulid::Ulid::new());
                // Assume a build with a "local" tag has been pushed before deploying, and mark this build as complete
                db.update_build_status(&db_build_id, BuildStatus::Succeeded)
                    .await?;
                mocked_id
            } else {
                // XXX: Do we want failure_reason to be user facing or not ? If yes, then we should
                // return a fixed string here. If not, then we should return our own string.
                db.update_build_failure(&db_build_id, "couldn't create build")
                    .await?;
                return Err(err.into());
            }
        }
    };
    current_span.record("shuttle.build.code_build_id", &cb_build_id);

    // We don't want the handler span to encapsulate the entire build, so we create a new span just
    // for that, and set it to follow from the handler span, rather than it being a child of the
    // handler span.
    let build_span = info_span!(
        parent: None,
        "build_deployment",
        "shuttle.build.code_build_id" = &cb_build_id,
        "shuttle.build.id" = db_build_id.as_ref(),
        "shuttle.project.name" = %project.name,
        "shuttle.project.id" = %project.id,
    );
    build_span.follows_from(current_span);
    let build_fut = {
        let project_id = project.id.clone();
        let owner = owner.clone();
        let shuttle_deployment = shuttle_deployment.clone();
        tokio::time::timeout(BUILD_STATUS_TIMEOUT, async move {
            let mut error = false;
            loop {
                match db.get_build(&db_build_id).await {
                    Ok(build) => match build.status {
                        BuildStatus::Succeeded => {
                            // Record the secrets received in the deployment request.
                            // They will be combined with any previously recorded secrets.
                            // TODO: move to separate secrets saving action
                            if let Some(new_secrets) = req.secrets {
                                if let Err(err) = provisioner
                                    .update_and_record_secrets(project_id.clone(), new_secrets)
                                    .await
                                {
                                    tracing::error!(
                                        error = &err as &dyn std::error::Error,
                                        "failed to update and record new secrets"
                                    );
                                    error = true;
                                    break;
                                }
                            }

                            // The owner and project could have been updated by something while the build was happening, so refetch them
                            // (not be needed once builds and deployments are separate API actions.)
                            let mut project =
                                match db.project_by_id(&project_id).await.and_then(|o| {
                                    o.ok_or_else(|| {
                                        crate::state::error::Error::Api(
                                            Internal("expected project to still exist").into(),
                                        )
                                    })
                                }) {
                                    Ok(project) => project,
                                    Err(err) => {
                                        tracing::error!(
                                            error = &err as &dyn std::error::Error,
                                            "failed to fetch project"
                                        );
                                        error = true;
                                        break;
                                    }
                                };
                            // TODO: refresh owner in the same way. Needs usermanager

                            // Apply any pending infra changes attached to this deployment
                            if let Some(ref infra) = infra {
                                project =
                                    match apply_infra(project, &owner, infra, db.clone()).await {
                                        Ok(project) => project,
                                        Err(err) => {
                                            tracing::error!(
                                                error = &err as &dyn std::error::Error,
                                                "failed to apply new infra"
                                            );
                                            error = true;
                                            break;
                                        }
                                    };
                            }

                            if let Err(err) = start_deployment(
                                &db,
                                orchestrator,
                                &project,
                                &owner,
                                &shuttle_deployment,
                                arch,
                            )
                            .await
                            {
                                tracing::error!(
                                    error = &err as &dyn std::error::Error,
                                    "failed to deploy project"
                                );
                                error = true;
                            }
                            break;
                        }
                        BuildStatus::Failed => {
                            break;
                        }
                        status => {
                            tracing::trace!(build_status = ?status, "build not yet complete");
                        }
                    },
                    Err(err) => {
                        tracing::error!(
                            error = &err as &dyn std::error::Error,
                            "failed to check build"
                        );
                    }
                }
                tokio::time::sleep(BUILD_STATUS_POLL_SLEEP).await;
            }
            if error {
                if let Err(err) = db
                    .set_deployment_state_internal(&shuttle_deployment.id, &DeploymentState::Failed)
                    .await
                {
                    tracing::error!(
                        error = &err as &dyn std::error::Error,
                        "failed to update deployment after failure"
                    );
                }
            }
        })
        .map(|_| ())
        .instrument(build_span)
    };
    if let Err(err) = bg.try_start_task(build_fut).await {
        // Shouldn't happen since we shutdown the axum server first
        tracing::error!(error = %err, "couldn't start task");
    }

    Ok(shuttle_deployment)
}

#[allow(clippy::too_many_arguments)]
#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = %project.id,
    shuttle.deployment.id,
))]
pub async fn make_image_deployment(
    req: DeploymentRequestImage,
    db: Database,
    orchestrator: Arc<Orchestrator>,
    provisioner: Arc<Provisioner>,
    builder_api: Arc<BuilderApi>,
    project: &Project,
    owner: &User,
    redeployment_of: Option<&DeploymentId>,
) -> Result<Deployment, ApiError> {
    let arch = get_deployable_arch(project.id.as_ref(), owner, &req.image, builder_api).await?;

    let deployment = db
        .create_deployment_with_image(
            &project.id,
            project.config.cluster_arn(),
            Some(req.image),
            redeployment_of,
        )
        .await?;
    Span::current().record("shuttle.deployment.id", deployment.id.as_ref());

    // TODO: move to separate secrets saving action
    if let Some(new_secrets) = req.secrets {
        provisioner
            .update_and_record_secrets(project.id.clone(), new_secrets)
            .await?;
    }

    start_deployment(&db, orchestrator, project, owner, &deployment, arch).await?;

    Ok(deployment)
}

/// Checks if the image in ECR is valid to be deployed (it exists and is built for an allowed cpu arch)
pub async fn get_deployable_arch(
    project_id: &str,
    owner: &User,
    image_tag: &str,
    builder_api: Arc<BuilderApi>,
) -> Result<BuildArchitecture, ApiError> {
    let archs = builder_api
        .find_ecr_image_archs(project_id, image_tag)
        .await?;
    // look through the user's allowed archs in the order of preference and pick the
    // first one that is allowed and found in the image index.
    let selected_arch = owner
        .default_allowed_deployment_archs()
        .iter()
        .find(|a| archs.contains(a));
    let Some(selected_arch) = selected_arch.cloned() else {
        return Err(PermissionError(
            format!("\
                Not authorized to deploy image since it is not built for any of your allowed architectures: {}. \
                Please rebuild your deployment for a supported architecture with 'shuttle deploy'.",
                owner.default_allowed_deployment_archs().iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", ")
            )
        )
        .into());
    };

    Ok(selected_arch)
}

#[instrument(skip_all, fields(
    shuttle.project.name = %project.name,
    shuttle.project.id = project.id.as_ref(),
    shuttle.deployment.id = deployment.id.as_ref(),
))]
pub async fn make_redeployment(
    db: Database,
    orchestrator: Arc<Orchestrator>,
    provisioner: Arc<Provisioner>,
    builder_api: Arc<BuilderApi>,
    project: &Project,
    owner: &User,
    deployment: Deployment,
) -> Result<Deployment, ApiError> {
    let tag = deployment.image_tag.ok_or(ImageNotFound)?;

    let req = DeploymentRequestImage {
        image: tag,
        ..Default::default()
    };

    let new_deployment = make_image_deployment(
        req,
        db.clone(),
        orchestrator,
        provisioner,
        builder_api,
        project,
        owner,
        Some(&deployment.id),
    )
    .await?;

    Ok(new_deployment)
}
