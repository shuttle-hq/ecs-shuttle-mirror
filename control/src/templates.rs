use askama::Template;
use shuttle_common::models::{
    deployment::BuildArgsRust,
    telemetry::{
        BetterstackConfig, DatadogConfig, GenericOtelConfig, GrafanaCloudConfig, LogfireConfig,
        TelemetrySinkConfig,
    },
};

// TODO: Shell injections are possible, but fixing them is not urgent since they run in CodeBuild.
// Later: Check for possibility of yaml & dockerfile injections if it matters
#[derive(Template)]
#[template(path = "builder/rust.Dockerfile", escape = "none")]
pub struct BuildSpecTemplateRust<'a> {
    /// The ecr host for the SharedServices account, where the chef,
    /// runtime, and buildkit images are pulled from
    pub shared_services_ecr_host: &'a str,
    pub chef_image: &'a str,
    pub runtime_image: &'a str,
    pub buildkit_image: &'a str,
    pub build_args: &'a BuildArgsRust,
    pub deployment_id: &'a str,
    pub build_id: &'a str,
    /// The ECR host for the current env's account, where the user build image is stored
    pub repository_ecr_host: &'a str,
    pub repository_uri: &'a str,
}

#[cfg(test)]
mod builder_tests {
    use super::*;

    #[test]
    fn rust_template() {
        let t = BuildSpecTemplateRust {
            shared_services_ecr_host: "12341234.ecr.aws.com",
            chef_image: "chef",
            runtime_image: "rt",
            buildkit_image: "bk",
            build_args: &BuildArgsRust {
                package_name: Some("hello".into()),
                features: Some("asdf".into()),
                ..Default::default()
            },
            deployment_id: "deployment_id",
            build_id: "build_id",
            repository_ecr_host: "12341234.ecr.aws.com",
            repository_uri: "repository_uri",
        };

        let s = t.render().unwrap();

        assert!(s.contains("RUN cargo chef cook --release --package hello --features asdf\n"));
        assert!(s.contains("mv /app/target/release/hello"));
        // correct indentation
        assert!(s.contains("\n        ENTRYPOINT"));
    }
}

/// The yaml-formatted configuration needed to instruct an
/// [OpenTelemetry Collector](https://opentelemetry.io/docs/collector/configuration/)
/// instance to send collected telemetry data to the relevant external sink
pub fn to_otel_config(config: &TelemetrySinkConfig, upgraded: bool) -> String {
    #[derive(Template)]
    #[template(path = "telemetry/betterstack.yml")]
    struct BetterstackYaml<'a> {
        host: &'a str,
        source_token: &'a str,
        upgraded: bool,
    }
    #[derive(Template)]
    #[template(path = "telemetry/datadog.yml")]
    struct DatadogYaml<'a> {
        api_key: &'a str,
        upgraded: bool,
    }
    #[derive(Template)]
    #[template(path = "telemetry/grafana-cloud.yml")]
    struct GrafanaCloudYaml<'a> {
        key: &'a str,
        endpoint: &'a str,
        upgraded: bool,
    }

    #[derive(Template)]
    #[template(path = "telemetry/logfire.yml")]
    struct LogfireYaml<'a> {
        endpoint: &'a str,
        write_token: &'a str,
        upgraded: bool,
    }

    #[derive(Template)]
    #[template(path = "telemetry/generic-otel.yml")]
    struct GenericOtelYaml<'a> {
        exporter_name: &'a str,
        endpoint: &'a str,
        authorization: Option<&'a str>,
        bearer_token: Option<&'a str>,
        compression: Option<&'a str>,
        logs: bool,
        traces: bool,
        metrics: bool,
        upgraded: bool,
    }

    #[derive(Template)]
    #[template(path = "telemetry/debug.yml")]
    struct DebugYaml<'a> {
        host: &'a str,
    }

    match config {
        TelemetrySinkConfig::Debug(config) => {
            if let Some(host) = config
                .as_object()
                .and_then(|object| {
                    if object.len() != 1 {
                        None
                    } else {
                        object.get("host")
                    }
                })
                .and_then(|value| value.as_str())
            {
                DebugYaml { host }.render()
            } else {
                serde_yaml::to_string(config)
                    .map(|config| ["---", config.as_str()].join("\n"))
                    .map_err(|error| askama::Error::Custom(error.into()))
            }
        }
        TelemetrySinkConfig::Betterstack(BetterstackConfig {
            source_token,
            ingesting_host: host,
        }) => BetterstackYaml {
            host,
            source_token,
            upgraded,
        }
        .render(),
        TelemetrySinkConfig::Datadog(DatadogConfig { api_key }) => {
            DatadogYaml { api_key, upgraded }.render()
        }
        TelemetrySinkConfig::GrafanaCloud(GrafanaCloudConfig {
            token,
            endpoint,
            instance_id,
        }) => {
            use base64::prelude::*;
            GrafanaCloudYaml {
                endpoint,
                key: &BASE64_STANDARD.encode(format!("{instance_id}:{token}")),
                upgraded,
            }
            .render()
        }
        TelemetrySinkConfig::Logfire(LogfireConfig {
            endpoint,
            write_token,
        }) => LogfireYaml {
            endpoint,
            write_token,
            upgraded,
        }
        .render(),
        TelemetrySinkConfig::GenericOtel(GenericOtelConfig {
            endpoint,
            authorization,
            bearer_token,
            compression,
            grpc,
            logs,
            traces,
            metrics,
        }) => GenericOtelYaml {
            endpoint,
            authorization: authorization.as_deref(),
            bearer_token: bearer_token.as_deref(),
            compression: compression.as_deref(),
            exporter_name: if *grpc { "otlp" } else { "otlphttp" },
            logs: *logs,
            traces: *traces,
            metrics: *metrics,
            upgraded,
        }
        .render(),
    }
    .expect("to render yaml template")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use anyhow::Context;
    use itertools::Itertools;
    use rstest::rstest;

    use super::*;

    fn validate_yaml_doc_separator(yaml: &str) {
        if yaml.is_empty() {
            panic!("rendered yaml should never be empty")
        }

        let mut lines = yaml.split("\n");

        lines
            .take_while_ref(|line| line.starts_with("#"))
            .for_each(|_| ());

        match lines.next() {
            Some(line) if line.starts_with("---") => {}
            None => panic!("rendered yaml appears to contain no uncommented lines"),
            Some(line) => panic!(
                "rendered yaml should always start with a YAML document separator, got: {line}"
            ),
        }
    }

    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct OtelPipeline {
        #[serde(default)]
        pub receivers: Vec<String>,

        #[serde(default)]
        pub processors: Vec<String>,

        #[serde(default)]
        pub exporters: Vec<String>,
    }

    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Service {
        pub pipelines: HashMap<String, OtelPipeline>,
    }

    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct OtelCollectorConfig {
        pub service: Service,
    }

    impl OtelCollectorConfig {
        /// Validates that the collector configuration is valid for the specified account tier
        ///
        /// > Note: this function is explicitly designed to be updated as the "rules" for
        /// > User M&O evolve. It *should* effectively serve as the sole source of truth for
        /// > whether the rendered collector configuration is "correct" with respect to a given
        /// > *account tier*. It should **not** be regarded as any kind of authority on whether
        /// > a rendered configuration is valid *from the otel collector's perspective*, or if
        /// > the configuration behaves as expected when applied by an otel collector instance.
        ///
        /// For `basic` users:
        ///   - the "nop" exporter should be the only enabled exporter for all non-`metrics` elements
        ///   - the only enabled `metrics` receiver should be the `forward` receiver for ECS container metrics
        ///
        /// For non-`basic` (e.g. `pro` and "up"):
        ///   - both the "forward/user-metrics" and "forward/ecs-user-container-metrics"
        ///     metrics receivers should be enabled
        #[cfg(feature = "integration-tests")]
        fn valid_for_tier(&self, upgraded: bool) -> Result<(), Vec<String>> {
            let mut errors = Vec::new();

            for (key, pipeline) in &self.service.pipelines {
                if !upgraded && !key.starts_with("metrics/") && pipeline.exporters != ["nop"] {
                    errors.push(format!(
                        r#"non-"nop" exporter found in {:?} pipeline: {:?}"#,
                        key, &pipeline.exporters
                    ));
                }

                if !upgraded
                    && key.starts_with("metrics/")
                    && pipeline.receivers != ["forward/ecs-user-container-metrics"]
                {
                    errors.push(format!(
                        r#"non-"forward/ecs-user-container-metrics" receiver found in {:?} pipeline: {:?}"#,
                        key, &pipeline.receivers
                    ));
                }

                if upgraded && key.starts_with("metrics/") {
                    if !pipeline
                        .receivers
                        .contains(&String::from("forward/user-metrics"))
                    {
                        errors.push(format!(
                            r#""forward/user-metrics" receiver missing from {:?} pipeline: {:?}"#,
                            key, &pipeline.receivers
                        ));
                    }

                    if !pipeline
                        .receivers
                        .contains(&String::from("forward/ecs-user-container-metrics"))
                    {
                        errors.push(format!(
                        r#""forward/ecs-user-container-metrics" receiver missing from {:?} pipeline: {:?}"#,
                        key, &pipeline.receivers
                    ));
                    }
                }
            }

            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors)
            }
        }
    }

    /// Test that the telemetry configuration templates are rendered properly
    #[cfg(feature = "integration-tests")]
    #[rstest]
    #[case::datadog(r#"{"api_key": "some-api-key"}"#)]
    #[case::betterstack(r#"{"source_token": "some-source-token"}"#)]
    #[case::grafana_cloud(
        r#"{"token": "some-access-token", "instance_id": "some-instance-id", "endpoint": "https://prometheus.grafana.net/api/prom/push"}"#
    )]
    #[case::logfire(r#"{"write_token": "some-write-token", "endpoint": "https://something"}"#)]
    #[case::generic(
        r#"{"endpoint": "https://something", "bearer_token": "BEARER", "grpc": true, "logs": true, "traces": false, "metrics": true}"#
    )]
    #[cfg_attr(feature = "logging-in-tests", test_log::test)]
    fn roundtrip(#[values(false, true)] upgraded: bool, #[case] config: TelemetrySinkConfig) {
        let yaml = to_otel_config(&config, upgraded);

        validate_yaml_doc_separator(&yaml);

        match &config {
            TelemetrySinkConfig::Debug(_) => {}
            TelemetrySinkConfig::Datadog(DatadogConfig { api_key }) => assert!(
                yaml.contains(api_key),
                "rendered yaml should contain a non-obfuscated DataDog API key"
            ),
            TelemetrySinkConfig::Betterstack(BetterstackConfig {
                source_token,
                ingesting_host,
            }) => {
                assert!(
                    yaml.contains(source_token),
                    "rendered yaml should contain a non-obfuscated Betterstack source token"
                );
                assert!(
                    yaml.contains(ingesting_host.as_ref()),
                    "rendered yaml should contain a non-obfuscated Betterstack ingestion host"
                );
            }
            TelemetrySinkConfig::GrafanaCloud(GrafanaCloudConfig {
                token,
                endpoint,
                instance_id,
            }) => {
                assert!(
                    yaml.contains(endpoint),
                    "rendered yaml should contain a target Grafana Cloud endpoint"
                );
                assert!(
                    !yaml.contains(token),
                    "rendered yaml should not contain a plain-text Grafana Cloud auth token",
                );
                assert!(
                    !yaml.contains(instance_id),
                    "rendered yaml should not contain a plain-text Grafana Cloud instance id",
                );
            }
            TelemetrySinkConfig::Logfire(LogfireConfig {
                endpoint,
                write_token,
            }) => {
                assert!(
                    yaml.contains(write_token),
                    "rendered yaml should contain a non-obfuscated Logfire write token"
                );
                assert!(
                    yaml.contains(endpoint.as_ref()),
                    "rendered yaml should contain a non-obfuscated Logfire endpoint"
                );
            }
            TelemetrySinkConfig::GenericOtel(GenericOtelConfig {
                endpoint,
                bearer_token,
                ..
            }) => {
                assert!(
                    yaml.contains(endpoint),
                    "rendered yaml should contain a non-obfuscated endpoint"
                );
                assert!(
                    yaml.contains(bearer_token.as_ref().unwrap()),
                    "rendered yaml should contain a non-obfuscated bearer"
                );
                assert!(
                    yaml.contains("otlp/generic-otel"),
                    "rendered yaml should contain grpc exporter"
                );
            }
        };

        let otel_config = serde_path_to_error::deserialize::<_, OtelCollectorConfig>(
            serde_yaml::Deserializer::from_str(&yaml),
        )
        .context(format!("otel config yaml: {}", &yaml))
        .expect("serialized collector config should be deserializable");

        if let Err(errors) = otel_config.valid_for_tier(upgraded) {
            panic!(
                "{} errors found in rendered collector configuration:\n  - upgraded: {}\n  - config: {}\n  - errors:\n    - {}\n",
                errors.len(),
                upgraded,
                serde_json::to_string(&config).unwrap(),
                errors.join("\n    - ")
            );
        }
    }

    /// Test that debug telemetry configurations are rendered properly
    #[rstest]
    #[case::host(r#"{"host": "debug.shuttle.local"}"#)]
    #[case::custom(
        r#"{
          "exporters": {
            "otlp/debug": {
              "endpoint": "debug.shuttle.local"
            }
          },
          "service": {
            "pipelines": {
              "logs/debug": {
                "receivers": [
                  "otlp/debug"
                ],
                "exporters": [
                  "otlp/debug"
                ]
              }
            }
          }
        }"#
    )]
    #[should_panic(expected = "should be a valid otel collector configuration")]
    #[case::not_a_collector_config(
        r#"{
          "welcome": "to",
          "the": "dollar",
          "snakes": "land",
          "of": "the",
          "thief": "home",
          "slave": "the",
          "grand": "imperial",
          "guard": "where",
          "is": "god",
          "and": "power"
        }"#
    )]
    #[cfg_attr(feature = "logging-in-tests", test_log::test)]
    fn debugging(#[values(false, true)] upgraded: bool, #[case] config: serde_json::Value) {
        let config = TelemetrySinkConfig::Debug(config);

        let yaml = to_otel_config(&config, upgraded);

        validate_yaml_doc_separator(&yaml);

        let _otel_config = serde_path_to_error::deserialize::<_, OtelCollectorConfig>(
            serde_yaml::Deserializer::from_str(&yaml),
        )
        .context(format!("\n{}", &yaml))
        .expect("serialized collector config should be a valid otel collector configuration");
    }
}
