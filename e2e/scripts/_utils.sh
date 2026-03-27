#!/usr/bin/env bash

# wrapper for the shuttle command used in the tests
shuttle() {
    LAST_OUTPUT="$(.local/bin/shuttlelocal --admin -- --wd $SHUTTLE_WORKDIR $@)"
    LAST_EXITCODE=$?
    echo "$LAST_OUTPUT"
    return $LAST_EXITCODE
}

# local workaround for the deploy command
_shuttle_deploy() {
    # tag and push the build that should already be completed by the init step
    tag="000000000000.dkr.ecr.eu-west-2.localhost.localstack.cloud:4566/${project_id,,}:local"
    shuttle build --docker --tag "$tag"
    docker push "$tag"

    shuttle deploy
}

# helper for asserting json output from shuttle commands
assert_jq_eq() {
    query="$1"
    string="$2"

    value="$(echo "$LAST_OUTPUT" | jq -r "$query")"
    if [ "$value" != "$string" ]; then
        echo "Assertion FAILED ($query): Expected $string, got $value"
        exit 1
    else
        echo "Assertion passed ($query): $string"
    fi
}


# init and build user projects in a reusable way:

export axum_hello_project_name="e2e-axum-hello"
axum_hello_project_init() {
    axum_dir=$temp_dir/axum-hello
    if [ ! -d $axum_dir ]; then
        shuttle init --template axum --name $axum_hello_project_name $axum_dir
    fi
    SHUTTLE_WORKDIR=$axum_dir
    shuttle build --docker
}

export rama_files_project_name="e2e-rama-files"
rama_files_project_init() {
    rama_dir=$temp_dir/rama-files
    if [ ! -d $rama_dir ]; then
        shuttle init --from shuttle-hq/shuttle-examples --subfolder rama/static-files --name $rama_files_project_name $rama_dir
    fi
    SHUTTLE_WORKDIR=$rama_dir
    shuttle build --docker
}

# postgres and secrets
export rocket_postgres_project_name="e2e-rocket-postgres"
rocket_postgres_project_init() {
    rocket_dir=$temp_dir/rocket-postgres
    if [ ! -d $rocket_dir ]; then
        shuttle init --from shuttle-hq/shuttle-examples --subfolder rocket/postgres --name $rocket_postgres_project_name $rocket_dir
        echo 'TEST_SECRET = "asdf"' > $rocket_dir/Secrets.toml
    fi
    SHUTTLE_WORKDIR=$rocket_dir
    shuttle build --docker
}

export infra_project_name="e2e-infra"
infra_project_init() {
    infra_dir=$temp_dir/infra
    if [ ! -d $infra_dir ]; then
        shuttle init --template axum --name $infra_project_name $infra_dir
    fi
    echo '
use axum::{routing::get, Router};

#[shuttle_runtime::main(
    instance_size = "m",
)]
async fn main() -> shuttle_axum::ShuttleAxum {
    let router = Router::new().route("/", get("Hello, world!"));

    Ok(router.into())
}
    ' > $infra_dir/src/main.rs
    # TODO: remove this when macro parser is in released versions
    echo '
[package]
name = "e2e-infra"
version = "0.1.0"
edition = "2021"

[dependencies]
axum = "0.8.1"
shuttle-axum = { git = "https://github.com/shuttle-hq/shuttle", rev = "03fa327" }
shuttle-runtime = { git = "https://github.com/shuttle-hq/shuttle", rev = "03fa327" }
tokio = "1.28.2"
    ' > $infra_dir/Cargo.toml
    SHUTTLE_WORKDIR=$infra_dir
    shuttle build --docker
}
