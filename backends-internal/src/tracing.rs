use opentelemetry::{global, trace::TracerProvider as _, InstrumentationScope, KeyValue};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{propagation::TraceContextPropagator, runtime, Resource};
use tracing::Subscriber;
use tracing_subscriber::{fmt, prelude::*, registry::LookupSpan, EnvFilter};

use super::otlp_tracing_bridge::{self, ErrorTracingLayer};
use crate::Backend;

const OTLP_ADDRESS: &str = "http://otel-collector:4318";

pub fn setup_tracing<S>(subscriber: S, backend: Backend)
where
    S: Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    global::set_text_map_propagator(TraceContextPropagator::new());

    let shuttle_env = std::env::var("SHUTTLE_ENV").unwrap_or_default();
    let filter_layer = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new("info"))
        .unwrap();

    let fmt_layer = fmt::layer().compact();

    // The OTLP_ADDRESS env var is useful for setting a localhost address when running locally.
    let otlp_address = std::env::var("OTLP_ADDRESS").unwrap_or(OTLP_ADDRESS.into());

    let resources = {
        let mut resources = vec![
            KeyValue::new("service.name", backend.as_str()),
            KeyValue::new("deployment.environment.name", shuttle_env.clone()),
        ];
        if let Ok(service_version) = std::env::var("SHUTTLE_SERVICE_VERSION") {
            resources.push(KeyValue::new("service.version", service_version));
        }
        resources
    };

    // Traces
    let otlp_exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(format!("{otlp_address}/v1/traces"))
        .build()
        .unwrap();
    let provider = opentelemetry_sdk::trace::TracerProvider::builder()
        .with_batch_exporter(otlp_exporter, runtime::Tokio)
        .with_resource(Resource::new(resources.clone()))
        .build();
    let tracer_scope = InstrumentationScope::builder(backend.as_str())
        .with_version(
            std::env::var("SHUTTLE_SERVICE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION").into()),
        )
        .with_schema_url("https://opentelemetry.io/schemas/1.27.0")
        .build();
    let tracer = provider.tracer_with_scope(tracer_scope);
    let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

    // Logs
    let otlp_exporter = opentelemetry_otlp::LogExporter::builder()
        .with_http()
        .with_endpoint(format!("{otlp_address}/v1/logs"))
        .build()
        .unwrap();
    let provider = opentelemetry_sdk::logs::LoggerProvider::builder()
        .with_batch_exporter(otlp_exporter, runtime::Tokio)
        .with_resource(Resource::new(resources.clone()))
        .build();
    let appender_tracing_layer = otlp_tracing_bridge::OpenTelemetryTracingBridge::new(&provider);

    subscriber
        .with(filter_layer)
        .with(fmt_layer)
        .with(appender_tracing_layer)
        .with(otel_layer)
        // The error layer needs to go after the otel_layer, because it needs access to the
        // otel_data extension that is set on the span in the otel_layer.
        .with(ErrorTracingLayer::default())
        .init();
}
