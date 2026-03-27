#!/usr/bin/env bash

set -euo pipefail

source e2e/scripts/_utils.sh

# clean up previous run if exists
if shuttle project status --name $rocket_postgres_project_name; then
    shuttle project delete -y --name $rocket_postgres_project_name
fi

shuttle project create --name $rocket_postgres_project_name --output json
project_id="$(echo $LAST_OUTPUT | jq -r '.id')"

rocket_postgres_project_init
shuttle project link --id "$project_id"

shuttle resource list --output json
assert_jq_eq '.resources | length' "0"

_shuttle_deploy

shuttle resource list --output json
# TODO: assert that the postgres resource is also here when launching the service in ecs is working correctly
assert_jq_eq '.resources | length' "1"
assert_jq_eq '.resources[0].type' "secrets"

# cleanup
shuttle project delete -y --name $rocket_postgres_project_name
