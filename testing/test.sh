#!/usr/bin/env bash

set -euo pipefail

if [[ -z "${CODEBUILD_BUILD_ID:-}" ]]; then
    # This script must only be run inside CodeBuild environment
    exit 1
fi

cd "${HOME}/${PROJECT_NAME}"

if cargo-shuttle project status 2> /dev/null; then
    # The project already exists
    echo "🧹 Making sure the previous deployments for '${PROJECT_NAME}' are stopped..."
    cargo-shuttle deployment stop
else
    echo "🛠 Creating a new project '${PROJECT_NAME}'..."
    cargo-shuttle project start
fi

echo "🚀 Creating a new deployment for '${PROJECT_NAME}'"
cargo-shuttle deploy --image "${CONTAINER_IMAGE}"

echo "⏳ Waiting for the deployment to complete..."

deployment_status='unknown'
deployment_url='unknown'
timeout=60
while [[ "${timeout}" -gt 0 ]]; do
    output="$(cargo-shuttle deployment status 2> /dev/null)"
    deployment_status="$(echo "${output}" | grep 'Deployment' | sed 's|.* - \(.*\)|\1|')"
    if [[ "${deployment_status}" =~ running ]]; then
        deployment_url="$(echo "${output}" | tail -1)"
        break
    fi
    sleep 1
    timeout=$((timeout - 1))
done

if [[ "${timeout}" -le 0 ]]; then
    echo "⌛ Timed out waiting for deployment to complete"
    cargo-shuttle deployment stop
    exit 1
fi

cargo-shuttle deployment list

echo "🔍 Probing the endpoint..."

timeout=60
while [[ "${timeout}" -gt 0 ]]; do
    if output="$(curl -fsSLi "${deployment_url}" 2>&1)"; then
        break
    fi
    sleep 1
    timeout=$((timeout - 1))
done
echo "${output}"

if [[ "${timeout}" -le 0 ]]; then
    echo "⌛ Timed out waiting for OK response from the endpoint"
    cargo-shuttle deployment stop
    exit 1
fi

echo "✨ Endpoint probe succeeded"

cargo-shuttle deployment stop
