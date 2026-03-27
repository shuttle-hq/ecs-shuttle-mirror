#syntax=docker/dockerfile:1.4

# Shared dockerfile for control and proxy.
# Re-uses the same 'cargo chef cook' layer by building the dependencies of both.

ARG RUST_VERSION=1.89.0
ARG BUILD_ENV=prod

# -----------------------------------------------------------------------------
# Base image for builds and cache
FROM docker.io/lukemathwalker/cargo-chef:latest-rust-${RUST_VERSION}-trixie as chef

ENV CARGO_TERM_COLOR=always
ENV RUSTC_ICE=0
WORKDIR /build
SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]

RUN <<EOT
apt-get update

DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    cmake

apt-get clean
rm -rf /var/cache/apt/archives /var/lib/apt/lists/*
EOT

# -----------------------------------------------------------------------------
# Stores source cache and cargo chef recipe
FROM chef as planner

WORKDIR /src
COPY --link . .

RUN find . \( \
    -name "*.rs" -or \
    -name "*.toml" -or \
    -name "*.yml" -or \
    -name "*.yaml" -or \
    -name "*.Dockerfile" -or \
    -name "Cargo.lock" -or \
    -name "*.sql" \
    \) -type f -exec install -D \{\} /build/\{\} \;

WORKDIR /build
RUN cargo chef prepare --recipe-path /recipe.json

# -----------------------------------------------------------------------------
# Builds crate according to cargo chef recipe.
# This step is skipped if the recipe is unchanged from previous build (no dependencies changed).
FROM chef AS cooker

SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]

COPY --link --from=planner /recipe.json .

ARG BUILD_ENV

RUN <<EOT
cargo chef cook --recipe-path recipe.json \
    --bin shuttle-control \
    --bin shuttle-proxy \
    $(if [ "${BUILD_ENV}" = "local" ]; then echo "--profile dev --features local"; else echo "--release"; fi)
EOT

# -----------------------------------------------------------------------------
# Build and cache the binaries
FROM cooker AS builder

SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]

COPY --link --from=planner /build .

ARG BUILD_ENV

RUN <<EOT
cargo build \
    --bin shuttle-control \
    --bin shuttle-proxy \
    $(if [ "${BUILD_ENV}" = "local" ]; then echo "--profile dev --features local"; else echo "--release"; fi)
EOT

# -----------------------------------------------------------------------------
# Prepare the base runtime image
FROM docker.io/library/debian:trixie-slim AS base

WORKDIR /app
SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]

ARG BUILD_ENV

RUN <<EOT
apt-get update

DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates \
    curl

apt-get clean
rm -rf /var/cache/apt/archives /var/lib/apt/lists/*
EOT

# -----------------------------------------------------------------------------
#### shuttle-control
FROM base AS shuttle-control
SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]
# dependency of the provisioner to dump databases (pg_dump)
# installed according to https://www.postgresql.org/download/linux/debian/
# psql 16 is used since the shared RDS instance is Postgres 16
RUN <<EOT
curl -o /usr/share/keyrings/pgdg-archive.asc -fsSL https://www.postgresql.org/media/keys/ACCC4CF8.asc
(
  . /etc/os-release
  echo "deb [signed-by=/usr/share/keyrings/pgdg-archive.asc] https://apt.postgresql.org/pub/repos/apt ${VERSION_CODENAME}-pgdg main" > /etc/apt/sources.list.d/pgdg.list
)
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install --no-install-recommends -y postgresql-client-16
apt-get clean
rm -rf /var/cache/apt/archives /var/lib/apt/lists/*
EOT
COPY --link --from=builder /build/target/*/shuttle-control /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/shuttle-control"]

# -----------------------------------------------------------------------------
#### shuttle-proxy
FROM base AS shuttle-proxy
COPY --link proxy/conf.yaml /app/conf.yaml
COPY --link --from=builder /build/target/*/shuttle-proxy /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/shuttle-proxy"]
