#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use std::{str::FromStr, time::Duration};

    use chrono::Utc;
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_common::models::deployment::BuildMeta;
    use shuttle_control::orchestrator::{
        events::codebuild::{
            AdditionalEventInformation, BuildPhase, BuildPhaseStatus, CodeBuildEvent,
            CodeBuildEventDetail,
        },
        workers::codebuild::process_codebuild_event,
    };
    use sqlx::{postgres::PgRow, Row};

    use crate::util::DbInstance;

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::new().await.unwrap()
    }

    /// Test the basic happy path for the CodeBuild SQS listener
    #[rstest]
    #[tokio::test]
    async fn updates_phase_and_status(#[future] database: DbInstance) -> anyhow::Result<()> {
        // resolve the database fixture (because it comes in as a future)
        // more info: https://docs.rs/rstest/latest/rstest/attr.fixture.html#async
        let app: DbInstance = database.await;

        let p = app.create_project("foo").await;
        let build_id = app
            .db
            .create_build(p.id.as_ref(), &BuildMeta::default())
            .await?;
        let codebuild_id = format!("{}:{}", &p.id, ulid::Ulid::new());

        app.db
            .update_code_build_id(&build_id, &codebuild_id)
            .await?;

        let (build_phase, build_status) =
            sqlx::query("SELECT phase, status FROM builds WHERE id = $1")
                .bind(build_id.as_ref())
                .try_map(|row: PgRow| {
                    Ok((
                        row.try_get("phase")
                            .ok()
                            .and_then(|s| BuildPhase::from_str(s).ok())
                            .unwrap(),
                        row.try_get("status")
                            .ok()
                            .and_then(|s| BuildPhaseStatus::from_str(s).ok())
                            .unwrap(),
                    ))
                })
                .fetch_one(app.pool())
                .await?;

        assert_eq!(build_phase, BuildPhase::Submitted);
        assert_eq!(build_status, BuildPhaseStatus::Pending);

        let phase_change = CodeBuildEvent {
            id: ulid::Ulid::new().to_string(),
            time: Utc::now(),
            ignored: Default::default(),
            detail: CodeBuildEventDetail::BuildPhaseChange {
                version: 1,
                build_id: codebuild_id.clone(),
                project_name: p.id.to_string(),
                completed_phase: BuildPhase::Queued,
                completed_phase_status: BuildPhaseStatus::Succeeded,
                completed_phase_end: Utc::now(),
                completed_phase_start: Utc::now(),
                completed_phase_duration: Duration::ZERO,
                additional_information: AdditionalEventInformation {
                    initiator: String::from("shuttle-control/testing"),
                    build_number: Some(1),
                    build_complete: false,
                    ..Default::default()
                },
            },
        };

        process_codebuild_event(&app.db, &phase_change).await?;

        let (build_phase, build_status) =
            sqlx::query("SELECT phase, status FROM builds WHERE id = $1")
                .bind(build_id.as_ref())
                .try_map(|row: PgRow| {
                    Ok((
                        row.try_get("phase")
                            .ok()
                            .and_then(|s| BuildPhase::from_str(s).ok())
                            .unwrap(),
                        row.try_get("status")
                            .ok()
                            .and_then(|s| BuildPhaseStatus::from_str(s).ok())
                            .unwrap(),
                    ))
                })
                .fetch_one(app.pool())
                .await?;

        assert_eq!(build_phase, BuildPhase::Queued);
        assert_eq!(build_status, BuildPhaseStatus::Pending);

        let state_change = CodeBuildEvent {
            id: ulid::Ulid::new().to_string(),
            time: Utc::now(),
            ignored: Default::default(),
            detail: CodeBuildEventDetail::BuildStateChange {
                version: 1,
                project_name: p.id.to_string(),
                build_id: codebuild_id,
                build_status: BuildPhaseStatus::Succeeded,
                additional_information: AdditionalEventInformation {
                    initiator: String::from("shuttle-control/testing"),
                    build_number: Some(1),
                    build_complete: false,
                    ..Default::default()
                },
                current_phase: Default::default(),
            },
        };

        process_codebuild_event(&app.db, &state_change).await?;

        let (build_phase, build_status) =
            sqlx::query("SELECT phase, status FROM builds WHERE id = $1")
                .bind(build_id.as_ref())
                .try_map(|row: PgRow| {
                    Ok((
                        row.try_get("phase")
                            .ok()
                            .and_then(|s| BuildPhase::from_str(s).ok())
                            .unwrap(),
                        row.try_get("status")
                            .ok()
                            .and_then(|s| BuildPhaseStatus::from_str(s).ok())
                            .unwrap(),
                    ))
                })
                .fetch_one(app.pool())
                .await?;

        assert_eq!(build_phase, BuildPhase::Queued);
        assert_eq!(build_status, BuildPhaseStatus::Succeeded);

        app.container.rm().await.map_err(anyhow::Error::from)
    }
}
