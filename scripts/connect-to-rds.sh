#!/usr/bin/env bash
#
# Connects to control or shared RDS in configured AWS env.
# Handles:
# - SSO login if not done yet
# - Connection with local psql to the RDS instance through SSM proxy
# - Termination of SSM session when exiting
#
# Dependencies:
# - aws cli with correct shuttle config
# - psql 16+
# - netcat
# - jq 1.7+

for cmd in aws psql netcat jq; do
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

declare -A account_to_env
account_to_env['111122223333']='dev'
account_to_env['111122223333']='production'

env="${account_to_env[${account}]}"
if [ -z "$env" ]; then
    echo "Invalid AWS environment"
    exit 1
fi
echo "Targetting env: $env"

DB_TYPE="$1"
if [ "$DB_TYPE" != "control" ] && [ "$DB_TYPE" != "shared-db" ]; then
    echo "Specify control or shared-db"
    exit 1
fi
PORT="${2:-55432}"

echo "Using port $PORT"
if netcat -z localhost "$PORT" > /dev/null 2>&1; then
    echo "Port already in use: $PORT"
    echo "Try 'killall session-manager-plugin' if previous session did not exit correctly"
    exit 1
fi

# get the postgres password
declare -A secret_name
secret_name['control']='rds!cluster-'
secret_name['shared-db']='rds!db-'
pass="$(
    aws secretsmanager get-secret-value \
        --secret-id "$(
            aws secretsmanager list-secrets \
                --filters Key="owning-service",Values="rds" Key=name,Values="${secret_name[${DB_TYPE}]}" \
                --query 'SecretList[].Name' \
                --output text
        )" \
        --query 'SecretString' \
        --output text \
        | jq -r '.password'
)"

tmp=$(mktemp)
cleanup() {
    # when the psql session exits, kill the ssm session
    session_id="$(grep "with SessionId:" "$tmp" | sed -e 's/.*with SessionId: //')"
    rm -f "$tmp"
    if [ -n "$session_id" ]; then
        aws ssm terminate-session --session-id "$session_id" > /dev/null
    else
        echo "Failed to find session to terminate"
    fi
}
# Run cleanup on exit
trap "cleanup" EXIT

if [ "$DB_TYPE" = "control" ]; then
    host="$(
        aws rds describe-db-proxies \
            --output text \
            --query 'DBProxies[?(DBProxyName==`control-rds-proxy`)].Endpoint | [0]'
    )"
elif [ "$DB_TYPE" = "shared-db" ]; then
    host="$(
        aws rds describe-db-instances \
            --output text \
            --query 'DBInstances[?(DBInstanceIdentifier==`sharedpg-rds`)].Endpoint.Address | [0]'
    )"
fi

aws ssm start-session \
    --target="$(
        aws ec2 describe-instances \
            --output text \
            --query 'Reservations[].Instances[?starts_with(KeyName, `bastion`)].InstanceId[] | [0]'
    )" \
    --document-name 'AWS-StartPortForwardingSessionToRemoteHost' \
    --reason "Manually connected with script in ecs-shuttle" \
    --parameters "host=$host,portNumber=5432,localPortNumber=$PORT" \
    | tee $tmp &
# aws cli spawns a separate process for session-manager, so checking $! will not work

# wait until ssm session opens on the port
while ! netcat -z localhost "$PORT" > /dev/null 2>&1; do
    echo "Waiting for ssm session to open..."
    sleep 1
done

declare -A db_name
db_name['control']='shuttle'
db_name['shared-db']='postgres'

PGPASSWORD="$pass" \
    psql -v "PROMPT1=$DB_TYPE($env)%R%# " "postgres://postgres@localhost:$PORT/${db_name[$DB_TYPE]}"
