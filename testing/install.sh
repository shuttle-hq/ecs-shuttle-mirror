#!/usr/bin/env bash

set -euo pipefail

if [[ -z "${CODEBUILD_BUILD_ID:-}" ]]; then
    # This script must only be run inside CodeBuild environment
    exit 1
fi

cd "${HOME}"

echo "⏩ Installing Cargo..."
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o rustup-init.sh
chmod +x rustup-init.sh
./rustup-init.sh -y --no-modify-path --profile minimal
rm rustup-init.sh

source "${HOME}/.cargo/env"
cargo --version

echo "⏩ Installing cargo-shuttle..."

github_repo='https://github.com/shuttle-hq/shuttle'

# Determine the latest version
redirect_url="$(curl -sI "${github_repo}/releases/latest" | sed -n -e "s|^location: *||p" | sed -n -e "s|\r||p")"
version="$(printf "%s\n" "${redirect_url}" | sed 's|.*/tag/v\{0,1\}||')"

declare platform="unknown-linux-musl"
declare architecture
case "$(uname -m)" in
    x86_64*) architecture="x86_64" ;;
    aarch64 | arm64) architecture="aarch64" ;;
    *) fail "Unsupported architecture" ;;
esac

# Examples of download URLs:
# https://github.com/shuttle-hq/shuttle/releases/download/v0.47.0/cargo-shuttle-v0.47.0-x86_64-apple-darwin.tar.gz
# https://github.com/shuttle-hq/shuttle/releases/download/v0.47.0/cargo-shuttle-v0.47.0-x86_64-unknown-linux-musl.tar.gz
download_url="${github_repo}/releases/download/v${version}/cargo-shuttle-v${version}-${architecture}-${platform}.tar.gz"
release_file="cargo-shuttle.tar.gz"

echo "⏩ Downloading cargo-shuttle release ${version}..."
curl -fsSL -o "${release_file}" "${download_url}"

echo "⏩ Unpacking cargo-shuttle..."
tar -xzf "${release_file}" -C "${HOME}/.cargo/bin/" --strip-components=1 --wildcards "**/cargo-shuttle"
rm "${release_file}"

cargo-shuttle --version
