#!/usr/bin/env bash
# Capture ordinary commands on the installed app's generated CI node. Review
# retained output; command completion and JSON syntax do not establish correctness.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ "${GITHUB_ACTIONS:-}" != "true" ] || [ "${LASTDB_APP:-}" != "papercuts" ]; then
  echo "operation capture requires CI and the native Papercuts app context" >&2
  exit 1
fi
bin="${PAPERCUT_BIN:-target/release/papercut}"
output="${PAPERCUT_OPERATION_CAPTURE:?workflow must provide the runner-temporary capture directory}"
case "$output" in
  "$RUNNER_TEMP"/*) ;;
  *) echo "operation capture must stay under RUNNER_TEMP" >&2; exit 1 ;;
esac
mkdir -p "$output"
export PAPERCUT_REPORTER=ci
nonce="${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"
first="ci-delivery-$nonce"
second="ci-archive-$nonce"
third="ci-workflow-$nonce"
states="open,partial,fixed,verified,wontfix,retired,duplicate"

capture() {
  local label="$1"
  shift
  "$bin" "$@" >"$output/$label.stdout" 2>"$output/$label.stderr"
  echo "Captured operation: $label"
}
capture_json() {
  local label="$1"
  shift
  capture "$label" "$@"
  jq -e . "$output/$label.stdout" >/dev/null
}

capture version --version
capture ping ping
# Ordinary first filing must work without a maintenance recount.
capture_json file-first file --title "Review interrupted delivery" --symptom "Delivery interrupted $nonce" --component "$first" --repo EdgeVector/papercuts --severity p1 --slug "$first" --json
capture_json census-first census --json
capture_json file-known file --title "Delivery interrupted again" --symptom "DELIVERY interrupted $nonce" --component "$first" --json
capture_json file-second file --title "Review archive handoff" --symptom "Archive handoff incomplete $nonce" --component "$second" --severity p2 --slug "$second" --json
capture_json file-third file --title "Review workflow interruption" --symptom "Workflow stopped $nonce" --component "$third" --severity p0 --slug "$third" --json
capture_json see see "$second" --text "Observed during ordinary workflow review" --json
capture_json list-open list --json
capture_json list-priority list --severity p0,p1 --json
capture_json list-component list --component "$first" --json
capture_json close close "$first" --state fixed --evidence "Recorded workflow completion" --fixed-by "CI operational capture" --json
capture_json list-all-states list --state "$states" --limit 1000 --json
capture list-seven-column-tsv list --state "$states" --limit 1000
capture_json census census --json
capture_json count-priority count --state open --severity p0,p1 --json
capture_json count-fixed count --state fixed --json
capture_json sightings sightings "$first" --json
capture_json show show "$first" --json
capture_json see-after-fix see "$first" --text "Observed again after the recorded fix" --json
# Explicit maintenance remains a public operation; it is never the initial bootstrap here.
capture_json recount recount --json

echo "Operation captures completed; inspect the artifact before qualifying behavior."
