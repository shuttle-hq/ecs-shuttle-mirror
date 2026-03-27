#!/usr/bin/env bash

set -euo pipefail

source e2e/scripts/_utils.sh

# clean up previous run if exists
if shuttle project status --name $infra_project_name; then
    shuttle project delete -y --name $infra_project_name
fi

shuttle project create --name $infra_project_name --output json
project_id="$(echo $LAST_OUTPUT | jq -r '.id')"

infra_project_init
shuttle project link --id "$project_id"

shuttle project status --output json
assert_jq_eq '.compute_tier' "xs"

_shuttle_deploy

shuttle project status --output json
assert_jq_eq '.compute_tier' "m"

# cleanup
shuttle project delete -y --name $infra_project_name
