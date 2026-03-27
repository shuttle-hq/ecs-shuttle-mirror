#!/usr/bin/env bash

set -euo pipefail

source e2e/scripts/_utils.sh

# clean up previous run if exists
if shuttle project status --name $rama_files_project_name; then
    shuttle project delete -y --name $rama_files_project_name
fi

shuttle project create --name $rama_files_project_name --output json
project_id="$(echo $LAST_OUTPUT | jq -r '.id')"

rama_files_project_init
shuttle project link --id "$project_id"

_shuttle_deploy

# TODO: fix local stack networking (host->proxy and ecs->control), then:
# shuttle deployment status --output json
# url=$(echo $LAST_OUTPUT | jq -r '.uris[0]')
# curl -f "$url"
# assert that the expected file content is returned

# cleanup
shuttle project delete -y --name $rama_files_project_name
