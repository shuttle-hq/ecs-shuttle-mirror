use std::time::Instant;

use chrono::Utc;

use crate::{
    metrics::UNFINISHED_BUILDS,
    orchestrator::{
        events::codebuild::{
            AdditionalEventInformation, BuildPhase, BuildPhaseStatus, CodeBuildEnvironment,
            CodeBuildEnvironmentVariable, CodeBuildEvent, CodeBuildEventDetail,
        },
        workers::{
            async_trait, BeforeReceiveDirective, Database, Error, HandleSqsMessage,
            HandlerDirective, SqsListener,
        },
    },
};

pub type CodeBuildStatusWorker = SqsListener<CodeBuildEvent>;

#[async_trait]
impl HandleSqsMessage<CodeBuildEvent> for CodeBuildStatusWorker {
    async fn pre_process_event(&self, _event: &serde_json::Value) -> Result<(), Error> {
        // Do nothing, we just want to store raw ECS events for now.
        Ok(())
    }

    async fn process_event(&self, event: &CodeBuildEvent) -> Result<HandlerDirective, Error> {
        process_codebuild_event(&self.db, event).await
    }

    #[allow(clippy::unit_arg)]
    async fn before_receive_messages(
        &self,
        last_received_at: &Instant,
    ) -> Result<BeforeReceiveDirective, (Error, String)> {
        // Don't flood the DB w/ queries
        if last_received_at.elapsed().as_secs() < 60 {
            Ok(BeforeReceiveDirective::RetainCurrentValue)
        } else {
            // Update the unfinished builds count metric
            match self.db.unfinished_build_count().await {
                Ok(count) => {
                    UNFINISHED_BUILDS.set(count);
                    Ok(BeforeReceiveDirective::SetNextValue)
                }
                Err(error) => Err((
                    error.into(),
                    "could not update unfinished build count metric".into(),
                )),
            }
        }
    }
}

/// Inspect the supplied `CodeBuildEvent`, and update
/// `control`'s internal state appropriately / as needed
#[tracing::instrument(
    skip_all,
    fields(
      // Already computed
      codebuild.event.id = event.id,
      codebuild.event.time = %event.time,
      codebuild.event_type = event.detail_type().as_ref(),

      // Need to be set per-event-type
      shuttle.project.id = tracing::field::Empty,

      codebuild.build.id = tracing::field::Empty,
      codebuild.build.shuttle_project_id = tracing::field::Empty,
      codebuild.build.project_name = tracing::field::Empty,
      codebuild.build.number = tracing::field::Empty,
      codebuild.build.complete = tracing::field::Empty,
      codebuild.build.initiator = tracing::field::Empty,

      codebuild.build.phase.name = tracing::field::Empty,
      codebuild.build.phase.status = tracing::field::Empty,
      codebuild.build.phase.start = tracing::field::Empty,
      codebuild.build.phase.end = tracing::field::Empty,
      codebuild.build.phase.duration = tracing::field::Empty,
))]
pub async fn process_codebuild_event(
    db: &Database,
    event: &CodeBuildEvent,
) -> Result<HandlerDirective, Error> {
    let span = tracing::Span::current();

    match &event.detail {
        CodeBuildEventDetail::Unknown { .. } => {
            // the event will be logged as part of the main handler loop in `SqsListener::handle_events`
            Err(Error::UnknownEventType(
                event.detail_type().to_string(),
                Box::new(event.clone()),
            ))
        }

        CodeBuildEventDetail::BuildStateChange {
            build_id,
            build_status,
            project_name,
            current_phase,
            additional_information:
                AdditionalEventInformation {
                    initiator,
                    build_number,
                    build_complete,
                    start_time,
                    environment:
                        CodeBuildEnvironment {
                            environment_variables,
                            ..
                        },
                    ..
                },
            ..
        } => {
            // The 'actual' project_id may not be the name of the codebuild project
            // We populate the job's environment variables on build creation,
            // and fetch the real project_id.
            match environment_variables.as_slice() {
                [CodeBuildEnvironmentVariable {
                    ref name, value, ..
                }, ..]
                    if name == "PROJECT_ID" =>
                {
                    span.record("shuttle.project.id", value);
                }
                _ => (),
            };

            span.record("codebuild.build.id", build_id);
            span.record("codebuild.build.project_name", project_name);
            span.record("codebuild.build.initiator", initiator);
            span.record("codebuild.build.complete", build_complete);
            span.record("codebuild.build.phase.name", current_phase.as_ref());
            span.record("codebuild.build.phase.status", build_status.as_ref());
            span.record("codebuild.build.phase.start", start_time.to_rfc3339());

            if let Some(number) = build_number {
                span.record("codebuild.build.number", number);
            }

            let ended = matches!(
                build_status,
                // Only these variants are the realistically possible end states for a build status change.
                BuildPhaseStatus::Failed
                | BuildPhaseStatus::Succeeded
                // These are not expected to happen but are covered here for safety.
                | BuildPhaseStatus::Stopped
                | BuildPhaseStatus::Fault
                | BuildPhaseStatus::TimedOut
            );

            db.update_build_status_from_codebuild_event(
                build_id,
                build_status,
                // TODO: Deserialize the correct timestamp from the completion event and insert that instead
                ended.then(Utc::now),
            )
            .await?;

            Ok(HandlerDirective::RemoveFromQueue)
        }

        CodeBuildEventDetail::BuildPhaseChange {
            build_id,
            project_name,
            completed_phase,
            completed_phase_status,
            completed_phase_start,
            completed_phase_end,
            completed_phase_duration,
            additional_information:
                AdditionalEventInformation {
                    initiator,
                    build_number,
                    build_complete,
                    environment:
                        CodeBuildEnvironment {
                            environment_variables,
                            ..
                        },
                    ..
                },
            ..
        } => {
            // The 'actual' project_id may not be the name of the codebuild project
            // We populate the job's environment variables on build creation,
            // and fetch the real project_id.
            match environment_variables.as_slice() {
                [CodeBuildEnvironmentVariable {
                    ref name, value, ..
                }, ..]
                    if name == "PROJECT_ID" =>
                {
                    span.record("shuttle.project.id", value);
                }
                _ => (),
            };

            span.record("codebuild.build.id", build_id);
            span.record("codebuild.build.project_name", project_name);
            span.record("codebuild.build.initiator", initiator);
            span.record("codebuild.build.complete", build_complete);
            span.record("codebuild.build.phase.name", completed_phase.as_ref());
            span.record(
                "codebuild.build.phase.end",
                completed_phase_end.to_rfc3339(),
            );
            span.record(
                "codebuild.build.phase.start",
                completed_phase_start.to_rfc3339(),
            );
            span.record(
                "codebuild.build.phase.status",
                completed_phase_status.as_ref(),
            );
            span.record(
                "codebuild.build.phase.duration",
                format!("{completed_phase_duration:?}"),
            );

            if let Some(number) = build_number {
                span.record("codebuild.build.number", number);
            }

            // We count the start of the provisioning phase as the start of the build.
            // https://docs.aws.amazon.com/codebuild/latest/userguide/view-build-details-phases.html
            let started_at = matches!(completed_phase, BuildPhase::Provisioning)
                .then(|| completed_phase_start.to_owned());

            db.update_build_phase_from_codebuild_event(build_id, completed_phase, started_at)
                .await?;

            Ok(HandlerDirective::RemoveFromQueue)
        }
    }
}
