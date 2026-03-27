use std::sync::LazyLock;

use axum::{
    body::{Body, Bytes},
    response::Response,
};
use http::StatusCode;
use http_body_util::Full;
use prometheus::{register_int_gauge, Encoder, IntGauge, TextEncoder};
use tracing::instrument;

pub(crate) static UNFINISHED_BUILDS: LazyLock<IntGauge> = LazyLock::new(|| {
    register_int_gauge!(
        "shuttle_builder_unfinished_builds",
        "number of unfinished builds the codebuild status worker is tracking"
    )
    .unwrap()
});

pub(crate) static RUNNING_SHUTTLINGS_DEPLOYMENTS: LazyLock<IntGauge> = LazyLock::new(|| {
    register_int_gauge!(
        "shuttle_running_shuttlings_deployments",
        "number of running shuttlings deployments tracked in the control db"
    )
    .unwrap()
});

/// Gather all static prometheus metrics and encode them before returning.
#[instrument]
pub async fn gather_metrics() -> Result<Response, StatusCode> {
    let encoder = TextEncoder::new();
    let metric_families = prometheus::gather();
    let mut buffer = vec![];

    if let Err(err) = encoder.encode(&metric_families, &mut buffer) {
        tracing::error!(
            error = &err as &dyn std::error::Error,
            "failed to encode metrics"
        );
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    };

    Ok(Response::builder()
        .status(200)
        .header(http::header::CONTENT_TYPE, encoder.format_type())
        .header(http::header::CONTENT_LENGTH, buffer.len())
        .body(Body::new(Full::new(Bytes::from(buffer))))
        .unwrap())
}
