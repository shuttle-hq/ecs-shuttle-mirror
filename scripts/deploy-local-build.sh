#!/usr/bin/env bash
#
# Handles:
# - Build and push service to shared-services with specified tag
# - Create new task definition and deploy in the targetted env
#
# Dependencies:
# - aws cli with correct shuttle config
# - docker
# - jq 1.7+

for cmd in aws docker jq; do
    if ! which $cmd > /dev/null; then echo "$cmd not found"; exit 1; fi
done

# check that aws cli is logged in
caller="$(aws sts get-caller-identity)"
account="$(echo "$caller" | jq -r '.Account')"

set -euo pipefail

if [ -z "$account" ]; then
    echo
    echo "AWS CLI not logged in? Try 'just sso'."
    exit 1
fi

SERVICE="${1:-}"
if [ -z "$SERVICE" ]; then
    echo "Provide a service: control or proxy"
    exit 1
fi

TAG="${2:-}"
if [ -z "$TAG" ]; then
    echo "Provide a tag for the docker image"
    exit 1
fi

ECR_HOST="111122223333.dkr.ecr.eu-west-2.amazonaws.com"
IMAGE_URI="$ECR_HOST/$SERVICE:$TAG"

echo "Logging in to shared-services ECR"
# this is the only command that needs to target shared-services
AWS_PROFILE=shuttle-shared-services \
    aws ecr get-login-password \
    | docker login --username AWS --password-stdin "$ECR_HOST"

echo "Building and pushing $IMAGE_URI"
docker buildx build . \
    --platform linux/amd64 \
    --target "shuttle-$SERVICE" \
    --progress plain \
    -t "$IMAGE_URI" \
    --push

echo "Getting previous task definition"
PREV_TASK_DEF="$(aws ecs describe-task-definition --task-definition "$SERVICE" | jq '.taskDefinition')"
PREV_TASK_DEF_ARN="$(echo "$PREV_TASK_DEF" | jq -r '.taskDefinitionArn')"

echo "Creating new task definition based on $PREV_TASK_DEF_ARN"

PREV_TASK_DEF_TAGS="$(aws ecs list-tags-for-resource --resource-arn "$PREV_TASK_DEF_ARN" --no-cli-pager)"
NEW_TASK_DEF="$(
    echo "$PREV_TASK_DEF" \
    | jq 'del(
        .taskDefinitionArn,
        .revision,
        .status,
        .requiresAttributes,
        .compatibilities,
        .registeredAt,
        .registeredBy
    )'
)"
NEW_TASK_DEF="$(jq -s 'add' <(echo "$NEW_TASK_DEF") <(echo "$PREV_TASK_DEF_TAGS") )"
NEW_TASK_DEF="$(echo "$NEW_TASK_DEF" | jq '.containerDefinitions = (.containerDefinitions | map(if .name == "'"$SERVICE"'" then .image = "'"$IMAGE_URI"'" else . end))')"

echo "Registering new task definition"
REGISTERED_TASK_DEF="$(aws ecs register-task-definition --cli-input-json "$NEW_TASK_DEF")"
REGISTERED_TASK_DEF_ARN="$(echo "$REGISTERED_TASK_DEF" | jq -r '.taskDefinition.taskDefinitionArn')"

echo "Updating service to use $REGISTERED_TASK_DEF_ARN"
INTERNAL_CLUSTER_ARN="$(aws ecs list-clusters | jq -r '.clusterArns.[] | select(endswith("-internal"))')"
aws ecs update-service \
    --cluster "$INTERNAL_CLUSTER_ARN" \
    --service "$SERVICE" \
    --task-definition "$REGISTERED_TASK_DEF_ARN" \
    --force-new-deployment \
    > /dev/null
echo "Done at $(date)"
