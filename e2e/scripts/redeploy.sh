#!/usr/bin/env bash

set -euo pipefail

source e2e/scripts/_utils.sh

# clean up previous run if exists
if shuttle project status --name $axum_hello_project_name; then
    shuttle project delete -y --name $axum_hello_project_name
fi

shuttle project create --name $axum_hello_project_name --output json
project_id="$(echo $LAST_OUTPUT | jq -r '.id')"

axum_hello_project_init
shuttle project link --id "$project_id"

_shuttle_deploy

shuttle depl ls --output json
assert_jq_eq '.deployments | length' "1"

# TODO: Redeploy does not work locally due to localstack ecs not creating a new deployment id. If that is fixed, this test and assertion can be added.
# shuttle deployment redeploy
# shuttle depl ls --output json
# assert_jq_eq '.deployments | length' "2"

# cleanup
shuttle project delete -y --name $axum_hello_project_name
