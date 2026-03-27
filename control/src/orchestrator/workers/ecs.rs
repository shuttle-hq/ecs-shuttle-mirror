use std::sync::Arc;

use octocrab::models::StatusState;
use shuttle_common::models::{deployment::DeploymentState, error::ApiError};
use tracing::Instrument;

use crate::{
    constants::DEPLOYMENT_CREATED_VIA_GITHUB,
    email::ShuttleEmailData,
    github::GitHubApi,
    orchestrator::{
        events::ecs::{extract, EcsEvent, EcsEventDetail},
        workers::{
            async_trait, mailer::MailerSqsEvent, Database, Error, HandleSqsMessage,
            HandlerDirective, SqsListener,
        },
    },
    state::{
        types::EcsDeploymentId,
        users::{SqsMailerClient, User},
        OutOfOrder,
    },
};

pub type EcsEventsWorker = SqsListener<EcsEvent, EcsWorkerCtx>;

#[async_trait]
impl HandleSqsMessage<EcsEvent> for EcsEventsWorker {
    async fn pre_process_event(&self, event: &serde_json::Value) -> Result<(), Error> {
        pre_process_event(&self.db, event).await
    }
    async fn process_event(&self, event: &EcsEvent) -> Result<HandlerDirective, Error> {
        process_ecs_event(&self.db, event, &self.ctx).await
    }
}

async fn pre_process_event(db: &Database, event: &serde_json::Value) -> Result<(), Error> {
    db.persist_ecs_event(event).await?;
    Ok(())
}

pub type EcsWorkerCtx = (SqsMailerClient, Arc<GitHubApi>);

/// Inspect the supplied `EcsEvent`, and update
/// `control`'s internal state appropriately / as needed
#[tracing::instrument(
    skip_all,
    fields(
        // Already computed
        ecs.event.id = event.id,
        ecs.event_ts = %event.time,
        ecs.event_type = event.detail_type().as_ref(),

        shuttle.project.id,
        ecs.deployment.id,

        // Deployment state change
        ecs.deployment.reason,
        ecs.deployment.event_name,
        ecs.deployment.event_type,
        ecs.deployment.updated_at,

        // Task state change
        ecs.task.arn,
        ecs.task.version,
        ecs.task.last_status,
        ecs.task.desired_status,
        ecs.task.stopped_reason,
        ecs.task.stop_code,
    ))]
pub async fn process_ecs_event(
    db: &Database,
    event: &EcsEvent,
    ctx: &EcsWorkerCtx,
) -> Result<HandlerDirective, Error> {
    let span = tracing::Span::current();

    match &event.detail {
        EcsEventDetail::Unknown { .. } => {
            // the event will be logged as part of the main handler loop in `SqsListener::handle_events`
            Err(Error::UnknownEventType(
                event.detail_type().to_string(),
                Box::new(event.clone()),
            ))
        }

        EcsEventDetail::DeploymentStateChange {
            reason,
            event_name,
            event_type,
            updated_at,
            deployment_id,
        } => {
            // We don't currently update project deployment state
            // based on ECS deployment rollout state since this state
            // is harder to interpret, and the task state change is
            // enough to know what is going on. We do capture the
            // event details in the current tracing span though, for
            // observability and in-case-of-debugging purposes.
            span.record("ecs.deployment.id", deployment_id.as_ref());
            span.record("ecs.deployment.reason", reason);
            span.record("ecs.deployment.event_name", event_name.as_ref());
            span.record("ecs.deployment.event_type", event_type.as_ref());
            span.record("ecs.deployment.updated_at", updated_at.to_string());

            let Some(project_id) =
                extract::project_id_from_resources_array(event.ignored.get("resources"))
            else {
                return Err(Error::UnresolvedEventTarget(deployment_id.to_string()));
            };

            span.record("shuttle.project.id", project_id);

            Ok(HandlerDirective::RemoveFromQueue)
        }

        EcsEventDetail::TaskStateChange(task_detail) => {
            span.record("shuttle.project.id", task_detail.project_id.as_ref());
            span.record("ecs.deployment.id", task_detail.deployment_id.as_ref());

            span.record("ecs.task.arn", &task_detail.task_arn);
            span.record("ecs.task.version", task_detail.version);
            span.record("ecs.task.last_status", task_detail.last_status.as_ref());
            span.record(
                "ecs.task.desired_status",
                task_detail.desired_status.as_ref(),
            );

            if let Some(ref stop_code) = task_detail.stop_code {
                span.record("ecs.task.stop_code", stop_code);
            }
            if let Some(ref stopped_reason) = task_detail.stopped_reason {
                span.record("ecs.task.stopped_reason", stopped_reason);
            }

            if crate::orchestrator::events::ecs::EcsTaskState::Stopped == task_detail.last_status
                && Some("SpotInterruption") == task_detail.stop_code.as_deref()
            {
                if let Some(project) = db.project_by_id(&task_detail.project_id).await? {
                    match db.get_bare_user_by_id(&project.user_id).await? {
                        Some(User {
                            auth0_id: Some(auth0_id),
                            ..
                        }) => {
                            let mailer_payload = MailerSqsEvent {
                                auth0_id: auth0_id.to_owned(),
                                parameters: ShuttleEmailData::SpotInterruption {
                                    project_name: project.name,
                                    project_id: project.id,
                                    stop_time: event.time,
                                },
                            };
                            tracing::debug!(
                                "ECS event handler posting event to mail SQS queue '{}': {:?}",
                                &ctx.0.internal_service_mailer_queue_name,
                                &mailer_payload
                            );
                            let span = tracing::info_span!("spot.mail_sqs_send");
                            ctx.0.sqs
                                .send_message()
                                .queue_url(&ctx.0.internal_service_mailer_queue_name)
                                .message_group_id(project.user_id.as_ref())
                                .message_deduplication_id(&event.id)
                                .message_body(serde_json::to_string(&mailer_payload)?)
                                .send()
                                .instrument(span)
                                .await
                                .map_err(Error::from_sqs)?;
                        }
                        Some(User { auth0_id: None, .. }) =>
                            tracing::error!("Skipping mail SQS event in ECS event handler for '{}': missing auth0 id for user", &project.user_id),
                        _ => (),
                    }
                }
            }

            match db
                .upsert_task_state_and_update_deployment_state(task_detail)
                .await
                .map_err(Error::from)
            {
                Err(error) => Err(error),
                Ok((None, state)) => {
                    if let Some(state) = state {
                        let span = tracing::info_span!("update_github_commit_status_if_relevant");
                        span.follows_from(tracing::Span::current());
                        // let github state update run best-effort in background, to not block this task with non-critical work
                        let db = db.clone();
                        let gh = ctx.1.clone();
                        let ecs_id = task_detail.deployment_id.clone();
                        tokio::spawn(async {
                            if let Err(err) =
                                update_github_commit_status_if_relevant(db, gh, ecs_id, state)
                                    .instrument(span)
                                    .await
                            {
                                tracing::error!(
                                    error = &err as &dyn std::error::Error,
                                    "updating github commit status failed"
                                );
                            }
                        });
                    };
                    Ok(HandlerDirective::RemoveFromQueue)
                }
                Ok((Some(OutOfOrder), _)) => Ok(HandlerDirective::Requeue),
            }
        }
    }
}

async fn update_github_commit_status_if_relevant(
    db: Database,
    gh: Arc<GitHubApi>,
    ecs_deployment_id: EcsDeploymentId,
    state: DeploymentState,
) -> Result<(), ApiError> {
    let (github_status, message) = match state {
        DeploymentState::Pending | DeploymentState::Building | DeploymentState::InProgress => {
            (StatusState::Pending, "Deployment in progress")
        }
        DeploymentState::Running => (StatusState::Success, "Deployment started"),
        DeploymentState::Failed => (StatusState::Failure, "Deployment failed"),
        // Don't update status on Stopping/Stopped, since that happens when a deployment is being replaced by a newer one.
        DeploymentState::Stopping | DeploymentState::Stopped => return Ok(()),
    };
    if let Some((depl, commit_id)) = db
        .deployment_by_ecs_depl_id_with_optional_build(&ecs_deployment_id)
        .await?
        .and_then(|depl| {
            // check if the deployment was created via github integration and if there is a commit id (there should be)
            if depl
                .created_via
                .as_ref()
                .is_some_and(|via| via == DEPLOYMENT_CREATED_VIA_GITHUB)
            {
                if let Some(commit_id) = depl.build.as_ref().and_then(|b| b.git_commit_id.clone()) {
                    return Some((depl, commit_id));
                }
            }
            None
        })
    {
        let project_id = depl.project_id;
        let depl_id = depl.id;
        if let Some((repo, _)) = db.get_project_gh_repo(&project_id).await? {
            let client = gh
                .get_installation_client((repo.installation_id as u64).into(), Some(&repo.name))
                .await?
                .0;
            gh.update_github_commit_status(
                &client,
                &repo.owner,
                &repo.name,
                &commit_id,
                github_status,
                message,
                &gh.make_console_status_url(&project_id, Some(&depl_id)),
            )
            .await?;
        }
    }

    Ok(())
}
