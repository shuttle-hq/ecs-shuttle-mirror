# AWS CLI

How to set up AWS CLI for interacting with the Shuttle AWS accounts.

## Install

<https://aws.amazon.com/cli/>

## Configure

Put the following in `~/.aws/config`.

```conf
[sso-session shuttle-sso]
sso_start_url = 111122223333
sso_region = eu-west-2
sso_registration_scopes = sso:account:access

[profile shuttle-prod]
sso_session = shuttle-sso
sso_account_id = 111122223333
sso_role_name = AdministratorAccess
region = eu-west-2
output = json

[profile shuttle-shared-services]
sso_session = shuttle-sso
sso_account_id = (redacted)
sso_role_name = AdministratorAccess
region = eu-west-2
output = json
```

Then, use `aws --profile shuttle-dev [cmd...]` or `AWS_PROFILE=shuttle-dev` etc, to pick which env is targetted.

## SSO

To issue commands, you'll need a valid SSO session. Get one with:

```sh
aws sso login --sso-session shuttle-sso
```
