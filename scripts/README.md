# Utility scripts

## Connect to Control RDS

Set up aws profiles according to [AWS_CLI.md](../docs/AWS_CLI.md)

```sh
# dev (default)
./scripts/control-db.sh

# prod
AWS_PROFILE=shuttle-prod ./scripts/control-db.sh

# use non-default port
./scripts/control-db.sh 55433
```
