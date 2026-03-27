#! /usr/bin/env bash

REPO_URL="https://github.com/shuttle-hq/shuttle"
LATEST_RELEASE=$(curl -L -s -H 'Accept: application/json' "$REPO_URL/releases/latest")
# shellcheck disable=SC2001
LATEST_VERSION=$(echo "$LATEST_RELEASE" | sed -e 's/.*"tag_name":"\([^"]*\)".*/\1/')

target="x86_64-unknown-linux-musl"

temp_dir=$(mktemp -d)

pushd "$temp_dir" >/dev/null || exit 1
curl -LO "$REPO_URL/releases/download/$LATEST_VERSION/cargo-shuttle-$LATEST_VERSION-$target.tar.gz"
tar -xzf "cargo-shuttle-$LATEST_VERSION-$target.tar.gz"
echo "Installing to /usr/local/cargo/bin/shuttle"
mv "cargo-shuttle-$target-$LATEST_VERSION/shuttle" "/usr/local/cargo/bin/"
popd >/dev/null || exit 1
