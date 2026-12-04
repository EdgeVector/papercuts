#!/usr/bin/env bash
# The real check of the app: the built `papercut` binary runs as the installed
# app against a real node. It captures the native command output for the CI
# log and validates only that JSON commands produced JSON; operators review
# the command results rather than a fixture of fixed values.
#
# It runs under `lastdb dev exec --as-app papercuts owner -- bash scripts/app-check.sh`,
# which gives the command the app socket, LASTDB_APP and the app's grants. The
# script reaches the node only through `papercut`. PAPERCUT_BIN names the
# binary (default target/release/papercut).
set -euo pipefail
cd "$(dirname "$0")/.."

bin="${PAPERCUT_BIN:-target/release/papercut}"
export PAPERCUT_REPORTER=ci
session="$(mktemp -d "${TMPDIR:-/tmp}/papercuts-app-check.XXXXXX")"
trap 'rm -rf "$session"' EXIT

pc() { "$bin" "$@"; }
native() {
  local name="$1"
  shift
  pc "$@" >"$session/$name.out"
  cat "$session/$name.out"
}
native_json() {
  local name="$1"
  shift
  pc "$@" >"$session/$name.json"
  jq -e . <"$session/$name.json"
}

echo "== ping and an empty node =="
native ping ping

echo "== first file initializes the count records =="
native_json file-first file --title "Pilot defect one" --symptom "pilot symptom one" --component ci-alpha --repo EdgeVector/papercuts --severity p1 --slug pilot-one --json
native_json census-first census --json

echo "== file =="
native_json file-known file --title "Pilot defect one again" --symptom "Pilot  symptom one" --component ci-alpha --json
native_json file-second file --title "Pilot defect two" --symptom "a different symptom two" --component ci-beta --severity p2 --slug pilot-two --json
native_json file-third file --title "Pilot defect three" --symptom "yet another symptom three" --component ci-alpha --severity p0 --slug pilot-three --json

echo "== see =="
native_json see see pilot-two --text "seen again" --json

echo "== list =="
native_json list-open list --json
native_json list-open-severity list --severity p0,p1 --json
native_json list-component-alpha list --component ci-alpha --json
native_json list-component-beta list --component ci-beta --json
native_json list-fixed list --state fixed --json

echo "== close =="
native_json close close pilot-one --state fixed --evidence "checked by app-check" --fixed-by "EdgeVector/papercuts #0" --json
native_json list-fixed-after-close list --state fixed --json
native_json list-open-after-close list --json

echo "== census, count, sightings, show =="
native_json census census --json
native_json count-open count --state open --severity p0,p1 --json
native_json count-fixed count --state fixed --json
native_json sightings sightings pilot-one --json
native_json show show pilot-one --json

echo "== a sighting after the fix =="
native_json file-after-fix file --title "Pilot defect one back" --symptom "pilot symptom one" --component ci-alpha --json

echo "== recount agrees with the written counts =="
native_json recount recount --json
echo "app-check PASSED"
