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

# check that these don't error before deploying
shuttle deployment list --output json
assert_jq_eq '.deployments | length' "0"
shuttle logs # no deployments found
shuttle resource list --output json
assert_jq_eq '.resources | length' "0"

_shuttle_deploy

shuttle deployment status --output json
assert_jq_eq '.state' "running"

# TODO: fix local stack networking (host->proxy and ecs->control), then:
# shuttle deployment status --output json
# url=$(echo $LAST_OUTPUT | jq -r '.uris[0]')
# curl -f "$url"

shuttle deployment list --output json
assert_jq_eq '.deployments | length' "1"
shuttle logs --output json
assert_jq_eq 'if .logs | length > 0 then true else false end' "true"
shuttle resource list --output json
assert_jq_eq '.resources | length' "0"

# cleanup
shuttle project delete -y --name $axum_hello_project_name
