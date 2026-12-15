#!/usr/bin/env bash
# Download the darwin-arm64 release binary from this workflow run (app-lastdb-gates setup-command).
# Expects GITHUB_TOKEN/GH_TOKEN from the shared workflow step environment.
set -euo pipefail

export GH_TOKEN="${GITHUB_TOKEN:?workflow token required for artifact download}"
mkdir -p "$RUNNER_TEMP/release"
gh run download "$GITHUB_RUN_ID" -n "papercut-darwin-arm64-$GITHUB_SHA" -D "$RUNNER_TEMP/release"
chmod +x "$RUNNER_TEMP/release/papercut-darwin-arm64"
test -f "$RUNNER_TEMP/release/papercut-darwin-arm64"
printf 'RELEASE_DIR=%s\n' "$RUNNER_TEMP/release" >> "$GITHUB_ENV"