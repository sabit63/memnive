#!/bin/sh
# Build and package one Linux target of this checkout in Docker.
set -eu
[ "$#" -eq 2 ] || { echo "usage: $0 <linux-arm64|linux-x64> <output directory>" >&2; exit 64; }
case "$1" in
  linux-arm64) ARCH=arm64 ;;
  linux-x64) ARCH=amd64 ;;
  *) echo "unsupported Linux target: $1" >&2; exit 64 ;;
esac
mkdir -p "$2"
OUTPUT=$(CDPATH= cd "$2" && pwd)
cd "$(dirname "$0")/.."
# Fetch private memnive-core and psynive-core on the host to keep Git credentials
# out of the container. Only Cargo runs offline. Both caches outlive this checkout.
export CARGO_HOME="$(dirname "$OUTPUT")/linux-release-cargo"
CARGO_TARGET="$(dirname "$OUTPUT")/linux-release-target/$ARCH"
mkdir -p "$CARGO_TARGET"
cargo fetch --locked
docker build --platform "linux/$ARCH" --tag "memnive-linux-release:$ARCH" - < scripts/linux-release.Dockerfile
docker run --rm --platform "linux/$ARCH" \
  -v "$PWD:/repo:ro" -v "$CARGO_HOME:/cargo" \
  -v "$CARGO_TARGET:/target" -v "$OUTPUT:/out" \
  "memnive-linux-release:$ARCH" sh -euxc '
    git clone --quiet /repo /work
    cd /work
    rustup toolchain install
    export CARGO_HOME=/cargo CARGO_TARGET_DIR=/target CARGO_NET_OFFLINE=true
    pnpm install --frozen-lockfile
    pnpm run build:desktop
    cargo build --locked --release -p memnive --features cli,dashboard-http,mcp-http --bin memnive
    cargo build --locked --release -p memnive-desktop
    MEMNIVE_RUST_TEST_BINARY=/target/release/memnive \
      node --test --test-concurrency=1 test/release/installer.test.mjs test/release/rust-release.test.mjs
    node scripts/package-release.mjs --binary /target/release/memnive \
      --desktop /target/release/memnive-desktop --output /out
  '
