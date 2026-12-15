#!/usr/bin/env bash
# Product gate: run Papercuts on the LastDB channel app-lastdb-gates prepared.
# Expects lastdb on PATH, RELEASE_DIR with papercut-darwin-arm64, and
# LASTDB_CHANNEL / LASTDB_VERSION / LASTDB_REVISION from the shared workflow.
set -euo pipefail

cd "$(dirname "$0")/.."

test -n "${RELEASE_DIR:-}"
test -x "$RELEASE_DIR/papercut-darwin-arm64"

printf 'app-check: app `%s` on LastDB %s `%s` (`%s`), a fresh `lastdb dev` node.\n' \
  "$GITHUB_SHA" "${LASTDB_CHANNEL:-}" "${LASTDB_VERSION:-}" "${LASTDB_REVISION:-}" >>"$GITHUB_STEP_SUMMARY"

lastdb dev up --json
lastdb dev install owner "$PWD"

chmod +x "$RELEASE_DIR/papercut-darwin-arm64"
export PAPERCUT_OPERATION_CAPTURE="${RUNNER_TEMP}/papercuts-operations"
PAPERCUT_BIN="$RELEASE_DIR/papercut-darwin-arm64" \
  lastdb dev exec --as-app papercuts owner -- bash scripts/app-check.sh

python3 scripts/capture-upgrade.py \
  --candidate-binary "$RELEASE_DIR/papercut-darwin-arm64" \
  --output-dir "$RUNNER_TEMP/papercuts-compatibility"

start="$(date +%s)"
lastdb dev exec --as-app papercuts owner -- bash scripts/run-manifest-steps.sh prepare probe
printf 'Manifest prepare and probe on LastDB %s (release binary, no registry asset yet): %s s.\n' \
  "${LASTDB_CHANNEL:-}" "$(( $(date +%s) - start ))" >>"$GITHUB_STEP_SUMMARY"

capture_name="papercuts-operations-${LASTDB_CHANNEL}-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}"
gh artifact upload "$capture_name" \
  "$PAPERCUT_OPERATION_CAPTURE" \
  "$RUNNER_TEMP/papercuts-compatibility" \
  --clobber

lastdb dev down --delete