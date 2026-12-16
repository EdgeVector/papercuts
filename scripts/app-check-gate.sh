#!/usr/bin/env bash
# Product gate: run Papercuts on the LastDB channel app-lastdb-gates prepared.
# Expects lastdb on PATH, RELEASE_DIR with papercut-darwin-arm64, and
# LASTDB_CHANNEL / LASTDB_VERSION / LASTDB_REVISION from the shared workflow.
set -euo pipefail

cd "$(dirname "$0")/.."

test -n "${RELEASE_DIR:-}"
chmod +x "$RELEASE_DIR/papercut-darwin-arm64"

node_deleted=0

stop_node() {
  if [[ "$node_deleted" -eq 1 ]]; then
    return 0
  fi
  node_deleted=1
  lastdb dev down --delete || true
}

trap stop_node EXIT

printf 'app-check: app `%s` on LastDB %s `%s` (`%s`), a fresh `lastdb dev` node.\n' \
  "$GITHUB_SHA" "${LASTDB_CHANNEL:-}" "${LASTDB_VERSION:-}" "${LASTDB_REVISION:-}" >>"$GITHUB_STEP_SUMMARY"

lastdb dev up --json
lastdb dev install owner "$PWD"

mkdir -p "$RUNNER_TEMP/lastdb-captures"
export PAPERCUT_OPERATION_CAPTURE="$RUNNER_TEMP/lastdb-captures/papercuts-operations"
PAPERCUT_BIN="$RELEASE_DIR/papercut-darwin-arm64" \
  lastdb dev exec --as-app papercuts owner -- bash scripts/app-check.sh

python3 scripts/capture-upgrade.py \
  --candidate-binary "$RELEASE_DIR/papercut-darwin-arm64" \
  --output-dir "$RUNNER_TEMP/lastdb-captures/papercuts-compatibility"

start="$(date +%s)"
lastdb dev exec --as-app papercuts owner -- bash scripts/run-manifest-steps.sh prepare probe
printf 'Manifest prepare and probe on LastDB %s (release binary, no registry asset yet): %s s.\n' \
  "${LASTDB_CHANNEL:-}" "$(( $(date +%s) - start ))" >>"$GITHUB_STEP_SUMMARY"

stop_node
trap - EXIT
