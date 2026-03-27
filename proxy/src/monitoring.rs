use std::{boxed::Box, sync::LazyLock};

use prometheus::{
    opts, register_histogram, register_histogram_vec, register_int_counter,
    register_int_counter_vec, Histogram, HistogramVec, IntCounter, IntCounterVec,
};

pub(crate) static TOTAL_REQUESTS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "shuttle_proxy_total_requests",
        "total number of requests the proxy has handled"
    )
    .unwrap()
});

// Note: the difference between a failed and an errored request is
// that failed requests effectively never "happened" whereas errored
// requests did "happened", but encountered an error *while* they were
// being handled.
//
// For example, if a request comes in and CloudMap just straight up
// doesn't respond because every AWS datacenter west of Greenwich is
// somehow on fire - that request failed. If, however, a request comes in,
// gets properly resolved, the proxy has started through its post-`request_filter`
// code path and for some reason unknowable to both gods and man pingora
// simply chooses violence - that request errored.
//
// The difference is effectively in how far into the `pingora` [phase chart](
// https://github.com/cloudflare/pingora/blob/main/docs/user_guide/phase_chart.md)
// we've gotten. If the problem occurs in `request_filter` or `upstream_peer` it
// would generally be a failed request (because we never made it to the IO part
// of things). If the problem occurs *after* `upstream_peer`, it would generally
// be an errored request.
pub(crate) static ERRORED_REQUESTS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        opts!(
            "shuttle_proxy_errored_requests",
            "total number of requests the proxy encountered an error while handling"
        ),
        &["status_code", "error_type"]
    )
    .unwrap()
});

pub(crate) static FAILED_CONNECTIONS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "shuttle_proxy_failed_connections",
        "total number of connections the proxy failed to handle"
    )
    .unwrap()
});

/// Latency histogram following the proxy's internal latency, including ECS Host resolution, database
/// lookups and caching, and cuts off at the end of the upstream request handling. Does not include
/// latency around the response handling.
pub(crate) static PROXY_LATENCY: LazyLock<Histogram> = LazyLock::new(|| {
    register_histogram!(
        "shuttle_proxy_latency_seconds",
        "histogram of proxy internal latency in seconds",
        vec![
            0.005, 0.01, 0.015, 0.03, 0.05, 0.07, 0.09, 0.1, 0.25, 0.5, 1.0, 5.0, 10.0, 15.0, 20.0,
            30.0, 60.0
        ]
    )
    .unwrap()
});

/// Histogram that records the size of proxied request bodies via the content-length header.
pub(crate) static REQUEST_CONTENT_LENGTH: LazyLock<Histogram> = LazyLock::new(|| {
    register_histogram!(
        "shuttle_proxy_request_content_length",
        "Histogram of proxy requests content length (bytes)",
        vec![
            0.0,   // catch empty/zero payloads
            100.0, // very small requests
            500.0,
            1_000.0, // ~1 KB
            5_000.0,
            10_000.0, // ~10 KB
            50_000.0,
            100_000.0, // ~100 KB
            500_000.0,
            1_000_000.0, // ~1 MB
            5_000_000.0,
            10_000_000.0, // ~10 MB
            50_000_000.0,
            100_000_000.0 // ~100 MB
        ]
    )
    .unwrap()
});

/// Latency histogram including a `project_id` dimension follows the Request/Response timing of a
/// project, excluding proxy related latency.
pub(crate) static REQUEST_DURATION: LazyLock<HistogramVec> = LazyLock::new(|| {
    register_histogram_vec!(
        "shuttle_proxy_request_duration_seconds",
        "histogram of proxy request handling durations in seconds",
        &[],
        vec![
            0.005, 0.01, 0.015, 0.03, 0.05, 0.07, 0.09, 0.1, 0.25, 0.5, 1.0, 5.0, 10.0, 15.0, 20.0,
            30.0, 60.0
        ]
    )
    .unwrap()
});

pub(crate) static TOTAL_REQUESTS_BY_PROJECT: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "shuttle_proxy_total_requests_by_project",
        "the total number requests the proxy has handled targeting a given project",
        &["project_id"]
    )
    .unwrap()
});
