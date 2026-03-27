#!/usr/bin/env bash

set -euo pipefail

# install the referenced cli version locally for use in e2e tests. skips if already installed
cargo install cargo-shuttle \
    --git https://github.com/shuttle-hq/shuttle \
    --root e2e/cli \
    --profile dev \
    --branch builder # TODO: use "--branch main" or "--rev [hash]" or use a vanilla CLI when no extra features are needed anymore
# set the shuttlelocal wrapper to use this local cli install instead of the default install
export SHUTTLE_BINARY="./e2e/cli/bin/shuttle"

export temp_dir=$(mktemp -d)
export SHUTTLE_WORKDIR=$temp_dir
