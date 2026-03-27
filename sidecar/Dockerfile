#syntax=docker/dockerfile:1.4

ARG RUST_VERSION=1.89.0

# -----------------------------------------------------------------------------
FROM docker.io/lukemathwalker/cargo-chef:latest-rust-${RUST_VERSION}-trixie AS chef

WORKDIR /app

# -----------------------------------------------------------------------------
FROM chef AS planner
COPY --link . .
RUN cargo chef prepare --recipe-path recipe.json

# -----------------------------------------------------------------------------
FROM chef AS builder
COPY --link --from=planner /app/recipe.json recipe.json
# Build dependencies - this is the caching Docker layer!
RUN cargo chef cook --release --recipe-path recipe.json
# Build application
COPY --link . .
RUN cargo build --release

# -----------------------------------------------------------------------------
# We do not need the Rust toolchain to run the binary!
FROM debian:trixie-slim AS sidecar

SHELL ["/bin/bash", "-e", "-o", "pipefail", "-c"]

# ca-certificates for native-tls, netcat for health checks
RUN <<EOT
apt-get update

DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates \
    netcat-openbsd

apt-get clean
rm -rf /var/lib/apt/lists/*
EOT

WORKDIR /app
COPY --link --from=builder /app/target/release/shuttle-sidecar /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/shuttle-sidecar"]
