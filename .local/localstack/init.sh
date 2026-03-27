#!/usr/bin/env bash

set -e

log() {
  printf "$(date +'%Y-%m-%dT%H:%M:%S.000') %5.5s --- [  init-hooks] %-26.26s : ${3}\n" "${1}" "${2}"
}

if [[ -n "$(ls -A /usr/local/share/ca-certificates)" ]]; then
  update-ca-certificates 2>&1 | while read -r line; do
    log 'INFO' 'update-ca-certificates' "${line}"
  done
fi

if [[ -z "$(ls -A /var/lib/localstack/state)" ]]; then
  log 'INFO' 'localstack.lifecycle.hooks' 'No previous LocalStack state found, proceeding with normal start up'
else
  log 'INFO' 'localstack.lifecycle.hooks' 'Restoring previous LocalStack state ...' \
  && curl -fsSLX POST localhost:4566/_localstack/state/load > /dev/null \
  && log 'INFO' 'localstack.lifecycle.hooks' 'Previous LocalStack state successfully restored'
fi

echo "::: Start AppConfig Setup :::"

if [[ ! -f /var/lib/appconfig/appconfig.env ]]; then 

  APP_ID=$(awslocal appconfig create-application --name "control" --description "Control Shuttle Internal Configuration" --query 'Id' --output text)
  CONF_ID=$(awslocal appconfig create-configuration-profile --application-id $APP_ID --name "control-config-profile" --description "Control Configuration Profile" --location-uri "hosted" --query 'Id' --output text)
  ENV_ID=$(awslocal appconfig create-environment --application-id $APP_ID --name "control" --description "Control Local Environment" --query 'Id' --output text)
  HOSTED_CONF_VERSION=$(awslocal appconfig create-hosted-configuration-version --application-id $APP_ID --configuration-profile-id $CONF_ID --content-type "application/json" --content "file:///tmp/hosted-config.json" --query 'VersionNumber' --output text /tmp/output)
  DEPLOY_ID=$(awslocal appconfig create-deployment-strategy --name immediate --description "Immediate rollout with zero bake time" --deployment-duration-in-minutes 0 --growth-factor 100 --growth-type LINEAR --replicate-to NONE --final-bake-time-in-minutes 0 --query 'Id' --output text)
  awslocal appconfig start-deployment --application-id $APP_ID --environment-id $ENV_ID --deployment-strategy-id $DEPLOY_ID --configuration-profile-id $CONF_ID --configuration-version $HOSTED_CONF_VERSION

  echo "APPCONFIG_APPLICATION_ID=$APP_ID" > /var/lib/appconfig/appconfig.env
  echo "APPCONFIG_ENVIRONMENT_ID=$ENV_ID" >> /var/lib/appconfig/appconfig.env
  echo "APPCONFIG_CONFIG_CONFIGURATION_PROFILE_ID=$CONF_ID" >> /var/lib/appconfig/appconfig.env

  CONF_ID=$(awslocal appconfig create-configuration-profile --application-id $APP_ID --name "control-secret-profile" --description "Control Secret Profile" --location-uri "hosted" --query 'Id' --output text)
  HOSTED_CONF_VERSION=$(awslocal appconfig create-hosted-configuration-version --application-id $APP_ID --configuration-profile-id $CONF_ID --content-type "application/json" --content "file:///tmp/secret-config.json" --query 'VersionNumber' --output text /tmp/output)
  awslocal appconfig start-deployment --application-id $APP_ID --environment-id $ENV_ID --deployment-strategy-id $DEPLOY_ID --configuration-profile-id $CONF_ID --configuration-version $HOSTED_CONF_VERSION

  echo "APPCONFIG_SECRET_CONFIGURATION_PROFILE_ID=$CONF_ID" >> /var/lib/appconfig/appconfig.env

  CONF_ID=$(awslocal appconfig create-configuration-profile --application-id $APP_ID --name "control-shared-pg-secret-profile" --description "Control Shared PG Secret Profile" --location-uri "hosted" --query 'Id' --output text)
  HOSTED_CONF_VERSION=$(awslocal appconfig create-hosted-configuration-version --application-id $APP_ID --configuration-profile-id $CONF_ID --content-type "application/json" --content '{"username":"shuttle","password":"shuttle"}' --query 'VersionNumber' --output text /tmp/output)
  awslocal appconfig start-deployment --application-id $APP_ID --environment-id $ENV_ID --deployment-strategy-id $DEPLOY_ID --configuration-profile-id $CONF_ID --configuration-version $HOSTED_CONF_VERSION

  echo "APPCONFIG_SHARED_PG_SECRET_CONFIGURATION_PROFILE_ID=$CONF_ID" >> /var/lib/appconfig/appconfig.env

  CONF_ID=$(awslocal appconfig create-configuration-profile --application-id $APP_ID --name "control-rds-secret-profile" --description "Control RDS Secret Profile" --location-uri "hosted" --query 'Id' --output text)
  HOSTED_CONF_VERSION=$(awslocal appconfig create-hosted-configuration-version --application-id $APP_ID --configuration-profile-id $CONF_ID --content-type "application/json" --content '{"username":"shuttle","password":"shuttle"}' --query 'VersionNumber' --output text /tmp/output)
  awslocal appconfig start-deployment --application-id $APP_ID --environment-id $ENV_ID --deployment-strategy-id $DEPLOY_ID --configuration-profile-id $CONF_ID --configuration-version $HOSTED_CONF_VERSION

  echo "APPCONFIG_RDS_SECRET_CONFIGURATION_PROFILE_ID=$CONF_ID" >> /var/lib/appconfig/appconfig.env

  echo "AppConfig configuration created:"

else

  echo "AppConfig configuration already exists, skipping creation:"

fi

cat /var/lib/appconfig/appconfig.env
