#!/usr/bin/env bash
# Put dist/papercut in place for an app registry install.
#
# First choice: the binary that CI built from this exact commit and published
# as a release asset (tag build-<commit>), checked against its SHA256SUMS.
# Otherwise: a locked release build from this checkout.
set -euo pipefail
cd "$(dirname "$0")/.."

repo="EdgeVector/papercuts"
asset="papercut-darwin-arm64"
commit="$(git rev-parse HEAD)"
want_version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
mkdir -p dist

fetch_release() {
  local scratch="$1"
  # A stale token in the environment makes gh fail although the keyring login
  # works, so the second attempt drops the token variables.
  gh release download "build-$commit" -R "$repo" -D "$scratch" -p "$asset" -p SHA256SUMS 2>/dev/null ||
    env -u GH_TOKEN -u GITHUB_TOKEN gh release download "build-$commit" -R "$repo" -D "$scratch" --clobber -p "$asset" -p SHA256SUMS 2>/dev/null
}

prepared=""
if [ "$(uname -s)-$(uname -m)" = "Darwin-arm64" ] && command -v gh >/dev/null 2>&1; then
  scratch="$(mktemp -d "${TMPDIR:-/tmp}/papercut-prepare.XXXXXX")"
  if fetch_release "$scratch" && (cd "$scratch" && shasum -a 256 -c SHA256SUMS >/dev/null); then
    install -m 755 "$scratch/$asset" dist/papercut
    prepared="the CI release asset build-$commit"
  fi
  rm -r -- "$scratch"
fi

if [ -z "$prepared" ]; then
  echo "registry-prepare: no verified release asset for $commit; building from source"
  # A restricted install can write only LASTDB_APP_DATA and the source tree.
  # Cargo's default home is outside both, so the profile would refuse the build.
  if [ -n "${LASTDB_APP_DATA:-}" ]; then
    mkdir -p "$LASTDB_APP_DATA/cargo-home" "$LASTDB_APP_DATA/cargo-target"
    export CARGO_HOME="$LASTDB_APP_DATA/cargo-home"
    export CARGO_TARGET_DIR="$LASTDB_APP_DATA/cargo-target"
  fi
  cargo build --locked --release
  install -m 755 "${CARGO_TARGET_DIR:-target}/release/papercut" dist/papercut
  prepared="a locked source build"
fi

got_version="$(./dist/papercut --version)"
if [ "$got_version" != "papercut $want_version" ]; then
  echo "registry-prepare: dist/papercut printed '$got_version', want 'papercut $want_version'" >&2
  exit 1
fi
echo "registry-prepare: dist/papercut is $prepared"
