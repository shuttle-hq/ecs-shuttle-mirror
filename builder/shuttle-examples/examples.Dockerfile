ARG CHEF_BASE="shuttle-cargo-chef:local"
ARG RUNTIME_BASE="shuttle-runtime-base:local"
ARG PROJECT_NAME="hello-world"
FROM ${CHEF_BASE} AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
ARG PACKAGE
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release

FROM ${RUNTIME_BASE} AS runtime
ARG PROJECT_NAME
WORKDIR /app
COPY --from=builder /app/target/release/${PROJECT_NAME} /usr/local/bin/project
ENTRYPOINT ["/usr/local/bin/project", "--run"]
