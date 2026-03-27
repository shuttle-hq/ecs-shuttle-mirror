# The commands below build from the AWS config described in docs/AWS_CLI.md

sso:
    aws sso login --sso-session shuttle-sso

# example: just db dev 55433
db env port='':
    AWS_PROFILE=shuttle-{{env}} ./scripts/connect-to-rds.sh control {{port}}

db-local:
    psql postgres://shuttle:shuttle@localhost:4515/control-rds

# example: just shared-db dev 55433
shared-db env port='':
    AWS_PROFILE=shuttle-{{env}} ./scripts/connect-to-rds.sh shared-db {{port}}

# example: just deploy dev control somefeature
deploy env service tag:
    AWS_PROFILE=shuttle-{{env}} ./scripts/deploy-local-build.sh {{service}} {{tag}}

up:
    docker compose up -d --build
