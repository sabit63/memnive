#!/bin/sh
# A released copy embeds the GitHub repository used for downloads.
set -eu
REPOSITORY='@MEMNIVE_RELEASE_REPOSITORY@'
VERSION=
RELEASE_DIRECTORY=
MEMNIVE_HOME=${HOME:-}
EXPLICIT_HOME=
DRY_RUN=
YES=
JSON=
LOCAL=
LOCAL_CHECKOUT=
fail() { printf '%s\n' "memnive installer: $1" >&2; exit "${2:-70}"; }
progress() { [ -n "$JSON" ] || printf '%s\n' "$1" >&2; }
while [ "$#" -gt 0 ]; do
  case "$1" in
    --version|--release-directory|--local-checkout|--home)
      [ "$#" -ge 2 ] && [ -n "$2" ] || fail "$1 requires a value" 64
      case "$2" in --*) fail "$1 requires a value" 64 ;; esac
      case "$1" in
        --version) VERSION=$2 ;;
        --release-directory) RELEASE_DIRECTORY=$2 ;;
        --local-checkout) LOCAL_CHECKOUT=$2 ;;
        --home) MEMNIVE_HOME=$2; EXPLICIT_HOME=1 ;;
      esac
      shift 2 ;;
    --dry-run) DRY_RUN=--dry-run; shift ;;
    --yes) YES=--yes; shift ;;
    --json) JSON=--json; shift ;;
    --local) LOCAL=1; shift ;;
    --help|-h) printf '%s\n' 'install.sh [--local | --version <version>] [--release-directory <asset directory>] [--home <absolute home>] [--dry-run|--yes] [--json]' 'Remote installs default to the latest stable release. Local assets require --version.' 'Release directories are checked against their SHA256SUMS and manifest hashes; trust their contents.' '--local builds this checkout and installs it in the same place as a release.'; exit 0 ;;
    *) fail "unknown option: $1" 64 ;;
  esac
done
case "$MEMNIVE_HOME" in /*) ;; *) fail "HOME or --home must be an absolute path: $MEMNIVE_HOME" 64 ;; esac
[ -z "$LOCAL_CHECKOUT" ] || [ -n "$RELEASE_DIRECTORY" ] || fail '--local-checkout requires --release-directory' 64
if [ -n "$LOCAL" ]; then
  [ -z "$VERSION$RELEASE_DIRECTORY" ] || fail '--local cannot be combined with --version or --release-directory' 64
  SOURCE=$(CDPATH= cd "$(dirname "$0")" && pwd) || fail 'could not locate the local checkout'
  [ -f "$SOURCE/package.json" ] && [ -f "$SOURCE/crates/memnive/Cargo.toml" ] || fail '--local requires install.sh from a Memnive checkout' 64
  if [ -n "$DRY_RUN" ]; then
    if [ -n "$JSON" ]; then
      printf '%s\n' '{"status":"ok","data":{"outcome":"planned","source":"local"}}'
    else
      printf 'Build %s and install it in the same place as a release.\n' "$SOURCE"
    fi
    exit 0
  fi
  for TOOL in node pnpm cargo; do
    command -v "$TOOL" >/dev/null 2>&1 || fail "$TOOL is required for --local"
  done
  progress 'Building the local checkout...'
  set --
  [ -z "$EXPLICIT_HOME" ] || set -- "$@" --home "$MEMNIVE_HOME"
  [ -z "$YES" ] || set -- "$@" "$YES"
  [ -z "$JSON" ] || set -- "$@" "$JSON"
  exec node "$SOURCE/scripts/install-local.mjs" "$@"
fi
[ -z "$RELEASE_DIRECTORY" ] || [ -n "$VERSION" ] || fail '--version is required with --release-directory' 64
command -v awk >/dev/null 2>&1 || fail 'awk is required'
validate_version() {
  VERSION=${VERSION#v}
  printf '%s\n' "$VERSION" | awk 'NR==1 && /^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$/ {ok=1} END {exit !(NR==1 && ok)}' || fail 'invalid release version; use X.Y.Z or vX.Y.Z' 64
}
[ -z "$VERSION" ] || validate_version
case "$REPOSITORY" in ''|*@*) fail 'use a released installer with a configured repository' 78 ;; esac
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) TARGET=darwin-arm64 ;;
  Linux:aarch64|Linux:arm64) TARGET=linux-arm64 ;;
  Linux:x86_64) TARGET=linux-x64 ;;
  MINGW*:*|MSYS*:*|CYGWIN*:*) printf '%s\n' "Use PowerShell: irm https://github.com/$REPOSITORY/releases/latest/download/install.ps1 | iex" >&2; exit 78 ;;
  *) fail 'unsupported OS or CPU' 78 ;;
esac
if command -v sha256sum >/dev/null 2>&1; then
  digest() { sha256sum "$1" | awk '{print $1}'; }
else
  command -v shasum >/dev/null 2>&1 || fail 'SHA-256 utility is required'
  digest() { shasum -a 256 "$1" | awk '{print $1}'; }
fi
if [ -z "$RELEASE_DIRECTORY" ]; then
  command -v curl >/dev/null 2>&1 || fail 'curl is required for remote installs; install curl or use --release-directory with --version'
  if [ -z "$VERSION" ]; then
    progress 'Resolving the latest stable release...'
    HEADERS=$(curl --proto '=https' --tlsv1.2 -fsSI --connect-timeout 15 --max-time 30 "https://github.com/$REPOSITORY/releases/latest") || fail 'could not resolve the latest release; retry or specify --version'
    LOCATION=$(printf '%s\n' "$HEADERS" | awk 'tolower($0) ~ /^location:/ {sub(/^[^:]*:[[:space:]]*/, ""); sub(/\r$/, ""); print; exit}')
    case "$LOCATION" in "https://github.com/$REPOSITORY/releases/tag/v"*) VERSION=${LOCATION#"https://github.com/$REPOSITORY/releases/tag/v"} ;; *) fail 'invalid latest release redirect; expected a GitHub release tag' 64 ;; esac
    validate_version
  fi
fi
progress "Downloading Memnive $VERSION ($TARGET)..."
umask 077
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/memnive-binary.XXXXXXXX") || fail 'could not create a temporary directory'
trap 'rm -rf "$STAGE"' EXIT HUP INT TERM
MAX_ASSET_BYTES=268435456
check_asset() {
  [ -f "$1" ] || fail "could not find release asset: $1"
  [ ! -L "$1" ] || fail "release asset must be a regular file: $1"
  [ "$(wc -c < "$1")" -le "$MAX_ASSET_BYTES" ] || fail "release asset exceeds the size limit: $1"
}
fetch() {
  if [ -n "$RELEASE_DIRECTORY" ]; then
    command -v wc >/dev/null 2>&1 || fail 'wc is required for --release-directory'
    check_asset "$RELEASE_DIRECTORY/$1"
    cp "$RELEASE_DIRECTORY/$1" "$STAGE/$1" || fail "could not copy release asset: $1"
    check_asset "$STAGE/$1"
  else
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --connect-timeout 15 --max-time 300 --max-filesize "$MAX_ASSET_BYTES" --output "$STAGE/$1" "https://github.com/$REPOSITORY/releases/download/v$VERSION/$1" || fail "could not download release asset: $1; check the version and network, then retry"
  fi
}
fetch SHA256SUMS
progress 'Verifying release checksums...'
BINARY="memnive-$VERSION-$TARGET"
asset="$BINARY.tar.gz"
fetch "$asset"
EXPECTED=$(awk -v file="$asset" '$2==file {value=$1; count++} END {if(count==1) print value; else exit 1}' "$STAGE/SHA256SUMS") || fail "missing or duplicate checksum: $asset" 78
[ "$(digest "$STAGE/$asset")" = "$EXPECTED" ] || fail "checksum failed: $asset" 78
command -v tar >/dev/null 2>&1 || fail 'tar is required to extract the release archive'
tar -xzf "$STAGE/$asset" -C "$STAGE" || fail "could not extract release archive: $asset"
progress 'Verifying and activating the runtime (preserving settings and memory)...'
chmod 700 "$STAGE/$BINARY" || fail 'could not prepare the verified executable'
set -- __install-runtime --release "$STAGE" --repository "$REPOSITORY"
[ -z "$LOCAL_CHECKOUT" ] || set -- "$@" --local-checkout "$LOCAL_CHECKOUT"
[ -z "$EXPLICIT_HOME" ] || set -- "$@" --home "$MEMNIVE_HOME"
[ -z "$DRY_RUN" ] || set -- "$@" "$DRY_RUN"
[ -z "$YES" ] || set -- "$@" "$YES"
if [ -z "$DRY_RUN$YES" ] && [ ! -t 0 ]; then
  case "${0##*/}" in
    sh|dash|ash|bash|zsh|ksh|-sh|-bash|-zsh)
      progress 'Non-interactive shell detected; automatically confirming installation.'
      set -- "$@" --yes ;;
  esac
fi
[ -z "$JSON" ] || set -- "$@" "$JSON"
"$STAGE/$BINARY" "$@"
