#!/usr/bin/env bash

# shellcheck disable=SC2028

pgsql=('psql' '--port' '4515' '--dbname' "${POSTGRES_DB}" '--host' "${POSTGRES_HOST}" '--username' "${POSTGRES_USER}")

while ! "${pgsql[@]}" --command='SELECT true FROM users LIMIT 1;' > /dev/null 2>&1; do
  printf "%s \e[0;34mDEBUG\e[0m local::init_user: ⏳ waiting for db migrations to finish ...\n" "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/1
  sleep 1
done;

printf "%s  \e[0;32mINFO\e[0m local::init_user: 🌱 seeding local shuttle users ...\n" "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/1

if ! "${pgsql[@]}" --file=/run/init/init-users.sql 2> /proc/1/fd/2; then
  printf "%s \e[1;91mERROR\e[0m local::init_user: 💥 failed to seed local shuttle users"'!\n' "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/2
fi

printf "%s  \e[0;32mINFO\e[0m local::init_user: 🎉 local shuttle users seeded successfully"'!\n' "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/1

# Seems this is needed on CircleCI for some reason...
sleep 3

printf "%s  \e[0;32mINFO\e[0m local::init_project: 🌱 seeding local shuttle projects ...\n" "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/1

if ! "${pgsql[@]}" --file=/run/init/init-projects.sql 2> /proc/1/fd/2; then
  printf "%s \e[1;91mERROR\e[0m local::init_project: 💥 failed to seed local shuttle projects"'!\n' "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/2
fi

printf "%s  \e[0;32mINFO\e[0m local::init_project: 🎉 local shuttle projects seeded successfully"'!\n' "$(date +'%Y-%m-%dT%H:%M:%S.%6NZ')" > /proc/1/fd/1

exit 0
