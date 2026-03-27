#!/usr/bin/env bash

set -e

source e2e/scripts/_setup.sh

bash e2e/scripts/axum-hello.sh
bash e2e/scripts/infra.sh
bash e2e/scripts/rama-static-files.sh
bash e2e/scripts/redeploy.sh
bash e2e/scripts/resources.sh

bash e2e/scripts/_cleanup.sh
