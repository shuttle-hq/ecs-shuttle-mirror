use aws_sdk_cloudwatchlogs::types::LogStream;
use chrono::{DateTime, Utc};
use shuttle_common::models::{error::ApiError, log::LogItem};
use tracing::{debug, error, instrument, Instrument};

use crate::{
    config::aws_config_defaults,
    constants::tags,
    state::{models::Project, types::ProjectId, Database},
};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("State error: {0}")]
    State(#[from] crate::state::error::Error),
    #[error(transparent)]
    CloudWatchLogs(aws_sdk_cloudwatchlogs::Error),
    #[error("Pagination error: {0}")]
    Pagination(String),
}

impl Error {
    pub fn from_cloudwatchlogs(err: impl Into<aws_sdk_cloudwatchlogs::Error>) -> Self {
        Self::CloudWatchLogs(err.into())
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::State(err) => {
                error!(error = &err as &dyn std::error::Error, "state error");

                err.into()
            }
            Error::CloudWatchLogs(err) => {
                ApiError::internal_safe("Failed to interact with logs", err)
            }
            Error::Pagination(_) => ApiError::bad_request(error),
        }
    }
}

#[derive(Debug, PartialEq)]
enum LogSource {
    CodeBuild,
    EcsTaskContainer,
}

#[derive(Clone)]
pub struct LogsApi {
    db: Database,
    cwlogs: aws_sdk_cloudwatchlogs::Client,
}

impl LogsApi {
    pub async fn new(db: Database) -> Self {
        let sdk_config = aws_config_defaults().await;
        Self {
            db,
            cwlogs: aws_sdk_cloudwatchlogs::Client::new(&sdk_config),
        }
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
    ))]
    pub async fn create_project_log_group_if_not_exists(&self, project: &Project) -> Result<()> {
        let log_group_name = project.id.as_ref();
        match self
            .cwlogs
            .create_log_group()
            .log_group_name(log_group_name)
            .set_tags(Some(
                [
                    (tags::USER_PROJECT.to_string(), project.id.to_string()),
                    (tags::OWNER.to_string(), project.user_id.to_string()),
                ]
                .into(),
            ))
            .send()
            .await
        {
            Ok(_) => {}
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_resource_already_exists_exception()) => {}
            Err(e) => {
                return Err(Error::from_cloudwatchlogs(e));
            }
        }

        // log group retention policy is not set here due to a LZA lambda modifying it for new log groups.
        // it is instead set by an async job retrospectively

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project.id,
    ))]
    pub async fn set_log_group_retention_policy(&self, project: &Project) -> Result<()> {
        let log_group_name = project.id.as_ref();
        self.cwlogs
            .put_retention_policy()
            .log_group_name(log_group_name)
            .retention_in_days(7) // TODO: different for account tiers?
            .send()
            .await
            .map_err(Error::from_cloudwatchlogs)?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = %project_id,
    ))]
    pub async fn delete_project_log_group_if_exists(&self, project_id: &ProjectId) -> Result<()> {
        let log_group_name = project_id.as_ref();
        match self
            .cwlogs
            .delete_log_group()
            .log_group_name(log_group_name)
            .send()
            .await
        {
            Ok(_) => {}
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_resource_not_found_exception()) => {}
            Err(e) => {
                return Err(Error::from_cloudwatchlogs(e));
            }
        }

        Ok(())
    }

    /// Fetch logs from CloudWatch.
    ///
    /// Errors if the range between start and end time is greater than 7 days.
    #[instrument(skip(self), fields(
        shuttle.project.id = project_id.as_ref(),
    ))]
    pub async fn get_logs(
        &self,
        project_id: &ProjectId,
        deployment_id: Option<String>, // Some -> filter to just one deployment, None -> all project logs
        start_time: Option<i64>,       // unix millis
        end_time: Option<i64>,         // unix millis
    ) -> Result<Vec<LogItem>> {
        let now = Utc::now();
        let one_day_ago = (now - chrono::Duration::days(1)).timestamp_millis();

        let start_time = start_time.unwrap_or(one_day_ago);
        let end_time = end_time.unwrap_or(now.timestamp_millis());

        // Allow fetching logs from the last 7 days or less.
        let seven_days_ago = (now - chrono::Duration::days(7)).timestamp_millis();
        if start_time < seven_days_ago {
            return Err(Error::Pagination(
                "logs start time must be within the last 7 days".to_string(),
            ));
        }

        if end_time > now.timestamp_millis() {
            return Err(Error::Pagination(
                "logs end time cannot be in the future".to_string(),
            ));
        }

        if start_time > end_time {
            return Err(Error::Pagination(
                "logs start time must be before end time".to_string(),
            ));
        }

        // The log group that has this project's logs
        let log_group_name = project_id.as_ref();

        // start with all ecs streams, optionally filtered down to one deployment
        let ecs_streams = match self
            .cwlogs
            .describe_log_streams()
            .log_group_name(log_group_name)
            // if no deployment specified, get all deployment streams
            // TODO: rather get latest deployment from DB?
            .log_stream_name_prefix(deployment_id.clone().unwrap_or_else(|| "depl_".to_owned()))
            .send()
            .await
        {
            Ok(r) => r.log_streams.unwrap_or_default(),
            Err(e) => {
                // if the ecs task has not started, the stream will not be found. ignore the error in that case
                if e.as_service_error()
                    .is_some_and(|e| e.is_resource_not_found_exception())
                {
                    Vec::new()
                } else {
                    return Err(Error::from_cloudwatchlogs(e));
                }
            }
        }
        .into_iter()
        .map(|s| (s, LogSource::EcsTaskContainer))
        .collect::<Vec<_>>();
        debug!(streams = ?ecs_streams, "got ecs log streams");

        // then, add build logs, optionally filtered down to one deployment
        let build_id_prefix = if let Some(id) = deployment_id {
            self.db
                .deployment_with_optional_build(&id.parse().expect("valid depl id"))
                .await?
                .and_then(|d| d.build)
                .map(|b| b.id.to_string())
        } else {
            // if no deployment specified, get all build streams
            Some("bld_".to_owned())
        };
        // ignore the case where no linked build was found
        let build_streams = if build_id_prefix.is_some() {
            self.cwlogs
                .describe_log_streams()
                .log_group_name(log_group_name)
                .set_log_stream_name_prefix(build_id_prefix)
                .send()
                .instrument(tracing::info_span!(
                    "fetching_log_streams",
                    "shuttle.logs.group" = log_group_name,
                ))
                .await
                .map_err(Error::from_cloudwatchlogs)?
                .log_streams
                .unwrap_or_default()
                .into_iter()
                .map(|s| (s, LogSource::CodeBuild))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        debug!(streams = ?build_streams, "got build log streams");

        // combine the lists of streams to get logs from
        let mut log_streams = build_streams;
        log_streams.extend(ecs_streams.into_iter());

        self.get_stream_log_events(log_group_name, &log_streams, start_time, end_time)
            .await
    }

    #[instrument(skip(self, streams, log_group_name), fields(
        shuttle.logs.total_events_fetched,
        shuttle.logs.total_events_returned,
        shuttle.logs.stream_count = streams.len(),
        shuttle.logs.group = log_group_name
    ))]
    async fn get_stream_log_events(
        &self,
        log_group_name: &str,
        streams: &[(LogStream, LogSource)],
        start_time: i64, // unix millis
        end_time: i64,   // unix millis
    ) -> Result<Vec<LogItem>> {
        let mut lines = Vec::with_capacity(1024);
        let mut total_fetched = 0;
        for (stream, log_source) in streams {
            if stream
                .first_event_timestamp
                .is_some_and(|first| first > end_time)
                || stream
                    .last_event_timestamp
                    .is_some_and(|last| last < start_time)
            {
                continue;
            }

            let stream_name = stream
                .log_stream_name
                .as_ref()
                .expect("stream to have a name");
            let source = match log_source {
                LogSource::CodeBuild => {
                    // the stream name should now be a Uuid v4 codebuild build id
                    "builder".to_owned()
                }
                LogSource::EcsTaskContainer => {
                    // ECS stream names look like:
                    // depl_01HY0K9SP6402KDCZGEQF2YVG2/runtime/14ce4438e1214df696254c8206336a27
                    // depl_01HY0K9SP6402KDCZGEQF2YVG2/sidecar/14ce4438e1214df696254c8206336a27
                    let container_name = stream_name
                        .split('/')
                        .nth(1)
                        .expect("second section of stream name");
                    // ignore logs from our sidecar since they are mainly internal debug info not related to the user app
                    if container_name == "sidecar" {
                        continue;
                    }
                    // "app" is shorter and less confusing than "runtime",
                    // other container names (if we add them) stay the same
                    container_name.replace("runtime", "app")
                }
            };

            debug!(%log_group_name, %stream_name, "getting logs from stream");
            let mut logs = Vec::new();

            let mut pager = self
                .cwlogs
                .get_log_events()
                .log_group_name(log_group_name)
                .log_stream_name(stream_name)
                .start_time(start_time)
                .end_time(end_time)
                .start_from_head(true)
                .into_paginator()
                .send();
            let span = tracing::info_span!(
                "get_log_events",
                "shuttle.logs.group" = log_group_name,
                "shuttle.logs.stream.name" = stream_name,
                "shuttle.logs.stream.first_event" = stream.first_event_timestamp(),
                "shuttle.logs.stream.last_event" = stream.last_event_timestamp(),
                "shuttle.logs.stream.last_ingestion" = stream.last_ingestion_time(),
                "shuttle.logs.stream.created_at" = stream.creation_time(),
                "event_count" = tracing::field::Empty,
            );
            let fetch_pages = async || loop {
                let page_span = tracing::info_span!(
                    "get_log_events_page",
                    "event_count" = tracing::field::Empty,
                );
                let res = pager
                    .try_next()
                    .instrument(page_span.clone())
                    .await
                    .map_err(Error::from_cloudwatchlogs)?;
                let Some(events) = res else {
                    return Result::Ok(logs);
                };
                page_span.record("event_count", events.events().len());
                total_fetched += events.events().len();
                logs.extend_from_slice(events.events());
            };
            let logs = fetch_pages().instrument(span.clone()).await?;
            span.record("event_count", logs.len());

            debug!(lines = logs.len(), stream = %stream_name, "got logs");
            let mut build_logs_started = false;
            for log in logs {
                let mut line = log.message.unwrap_or_default();
                #[allow(clippy::assigning_clones)]
                if *log_source == LogSource::CodeBuild {
                    // codebuild logs have trailing newlines inside them, therefore trim them
                    line = line.trim_end().to_owned();
                    if line.is_empty() {
                        continue;
                    }

                    // Trim the logs to only the section we want to show (initial echo and docker build command)

                    // there should be just one line like this near the top
                    if line == "Build starting..." {
                        lines.push(LogItem {
                            timestamp: DateTime::from_timestamp_millis(
                                log.timestamp.unwrap_or_default(),
                            )
                            .expect("CW log to have valid timestamp"),
                            source: source.clone(),
                            line,
                        });
                        continue;
                    }
                    if line.contains("==== BUILD START ====") {
                        build_logs_started = true;
                        continue;
                    }
                    if !build_logs_started {
                        continue;
                    }
                    if line.contains("==== BUILD END ====") {
                        break;
                    }
                }
                lines.push(LogItem {
                    timestamp: DateTime::from_timestamp_millis(log.timestamp.unwrap_or_default())
                        .expect("CW log to have valid timestamp"),
                    source: source.clone(),
                    line,
                });
            }
        }

        tracing::info_span!("sort_log_lines").in_scope(|| {
            lines.sort_by_key(|l| l.timestamp);
        });

        tracing::Span::current().record("shuttle.logs.total_events_fetched", total_fetched);
        tracing::Span::current().record("shuttle.logs.total_events_returned", lines.len());

        Ok(lines)
    }
}
