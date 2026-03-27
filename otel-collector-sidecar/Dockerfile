# syntax=docker/dockerfile:1.4

# The version of the upstream OTEL distribution
ARG OTEL_VERSION=0.118.0
# The version of this distribution (to be added to some metrics)
ARG OTEL_COLLECTOR_VERSION=latest

# -----------------------------------------------------------------------------
# Cross-platform helper scripts
FROM --platform=${BUILDPLATFORM} tonistiigi/xx AS xx

# -----------------------------------------------------------------------------
# Use AWS public ECR mirror of the official image.
# Build on the host platform and cross-compile.
FROM --platform=${BUILDPLATFORM} public.ecr.aws/docker/library/golang:1.22 AS build

ARG OTEL_VERSION
ENV CGO_ENABLED=0
SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]
WORKDIR /app
COPY --link --from=xx / /

RUN xx-verify --setup

# Install the builder binary for the build platform
RUN --mount=type=cache,target=/go/pkg/mod <<EOT
go install go.opentelemetry.io/collector/cmd/builder@v${OTEL_VERSION}
EOT

COPY manifest.yaml ./

# Switch to the target platform and set up the cross-compile environment
ARG TARGETPLATFORM
RUN xx-go --wrap

# Cross-compile the target binary
RUN --mount=type=cache,target=/go/pkg/mod <<EOT
builder --config=manifest.yaml
xx-verify otelcol-custom
EOT

# -----------------------------------------------------------------------------
# Upstream image does not provide a standalone healthcheck, source it from ADOT
FROM public.ecr.aws/aws-observability/aws-otel-collector:latest AS adot

# -----------------------------------------------------------------------------
FROM cgr.dev/chainguard/static:latest AS distro
ARG OTEL_COLLECTOR_VERSION
COPY --link --from=build /app/otelcol-custom /
COPY --link --from=adot /healthcheck /
COPY --link config/*.yaml /config/
ENV OTEL_COLLECTOR_VERSION=${OTEL_COLLECTOR_VERSION}
ENTRYPOINT [ \
    "/otelcol-custom", \
    "--config=/config/common.yaml", \
    "--config=/config/internal.yaml", \
    "--config=/config/user-telemetry.yaml", \
    "--feature-gates=+datadog.EnableReceiveResourceSpansV2,+datadog.EnableOperationAndResourceNameV2" \
]
HEALTHCHECK --interval=5s --timeout=2s --retries=5 CMD ["/healthcheck"]

# -----------------------------------------------------------------------------
# Use the distro image to validate the bundled configuration
FROM distro AS test
ENV AWS_REGION=eu-west-2 \
    SHUTTLE_CONTAINER_METRICS_BUCKET=test \
    SHUTTLE_ENV=local
# Self-test the configuration as part of the build
RUN  [ \
    "/otelcol-custom", \
    "validate", \
    "--config=/config/common.yaml", \
    "--config=/config/internal.yaml", \
    "--config=/config/user-telemetry.yaml", \
    "--feature-gates=+datadog.EnableReceiveResourceSpansV2,+datadog.EnableOperationAndResourceNameV2" \
]

# -----------------------------------------------------------------------------
# The default target (the release image)
FROM distro AS release
