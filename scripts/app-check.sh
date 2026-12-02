#!/usr/bin/env bash
# The real check of the app: the built `papercut` binary runs as the installed
# app against a real node and its output is compared with expected values.
#
# It runs under `lastdb dev exec --as-app papercuts owner -- bash scripts/app-check.sh`,
# which gives the command the app socket, LASTDB_APP and the app's grants. The
# script reaches the node only through `papercut`. PAPERCUT_BIN names the
# binary (default target/release/papercut).
set -euo pipefail
cd "$(dirname "$0")/.."

bin="${PAPERCUT_BIN:-target/release/papercut}"
export PAPERCUT_REPORTER=ci
failures=0

expect() { # name actual expected
  if [ "$2" = "$3" ]; then
    echo "ok   $1"
  else
    echo "FAIL $1" >&2
    echo "  want: $3" >&2
    echo "  got:  $2" >&2
    failures=$((failures + 1))
  fi
}

pc() { "$bin" "$@"; }
slugs() { jq -c '[.papercuts[].slug]'; }

echo "== ping and an empty node =="
ping_out="$(pc ping)"
expect "ping answers ok on the app socket" "${ping_out%% *}" "ok"
# The count records are missing until the first recount.
if pc census >/dev/null 2>&1; then
  expect "census refuses before the count records exist" "succeeded" "failed"
else
  expect "census refuses before the count records exist" "failed" "failed"
fi
expect "recount writes seven zero counts" \
  "$(pc recount --json | jq -c '[.result, .total, ([.counts[]] | add)]')" '["recounted",0,0]'
expect "census of an empty node" "$(pc census --json | jq -c .)" \
  '{"duplicate":0,"fixed":0,"open":0,"partial":0,"retired":0,"total":0,"verified":0,"wontfix":0}'

echo "== file =="
expect "file: a new papercut" \
  "$(pc file --title "Pilot defect one" --symptom "pilot symptom one" --component ci-alpha --repo EdgeVector/papercuts --severity p1 --slug pilot-one --json | jq -c .)" \
  '{"result":"new","seen_count":1,"severity":"p1","slug":"pilot-one","state":"open"}'
expect "file: the same symptom is known" \
  "$(pc file --title "Pilot defect one again" --symptom "Pilot  symptom one" --component ci-alpha --json | jq -c '[.result, .slug, .seen_count, .state]')" \
  '["known","pilot-one",2,"open"]'
expect "file: a second papercut, other component" \
  "$(pc file --title "Pilot defect two" --symptom "a different symptom two" --component ci-beta --severity p2 --slug pilot-two --json | jq -c '[.result, .slug, .state]')" \
  '["new","pilot-two","open"]'
expect "file: a p0 papercut" \
  "$(pc file --title "Pilot defect three" --symptom "yet another symptom three" --component ci-alpha --severity p0 --slug pilot-three --json | jq -c '[.result, .slug, .severity]')" \
  '["new","pilot-three","p0"]'

echo "== see =="
expect "see: a sighting on a known papercut" \
  "$(pc see pilot-two --text "seen again" --json | jq -c '[.result, .slug, .seen_count]')" \
  '["known","pilot-two",2]'

echo "== list =="
expect "list: open, most severe first" "$(pc list --json | slugs)" '["pilot-three","pilot-one","pilot-two"]'
expect "list: open p0 and p1" "$(pc list --severity p0,p1 --json | slugs)" '["pilot-three","pilot-one"]'
expect "list: component ci-alpha" "$(pc list --component ci-alpha --json | slugs)" '["pilot-one","pilot-three"]'
expect "list: component ci-beta" "$(pc list --component ci-beta --json | slugs)" '["pilot-two"]'
expect "list: one row of the first papercut" \
  "$(pc list --component ci-beta --json | jq -c '.papercuts[0] | [.title, .state, .severity, .seen_count, .component]')" \
  '["Pilot defect two","open","p2","2","ci-beta"]'
expect "list: nothing fixed yet" "$(pc list --state fixed --json | slugs)" '[]'

echo "== close =="
expect "close: fixed" \
  "$(pc close pilot-one --state fixed --evidence "checked by app-check" --fixed-by "EdgeVector/papercuts #0" --json | jq -c .)" \
  '{"previous_state":"open","result":"closed","slug":"pilot-one","state":"fixed"}'
expect "list: fixed" "$(pc list --state fixed --json | slugs)" '["pilot-one"]'
expect "list: open after the close" "$(pc list --json | slugs)" '["pilot-three","pilot-two"]'
expect "list: component ci-alpha keeps both states" "$(pc list --component ci-alpha --state fixed --json | slugs)" '["pilot-one"]'

echo "== census, count, sightings, show =="
expect "census after the writes" "$(pc census --json | jq -c .)" \
  '{"duplicate":0,"fixed":1,"open":2,"partial":0,"retired":0,"total":3,"verified":0,"wontfix":0}'
expect "count: open p0 and p1" "$(pc count --state open --severity p0,p1 --json | jq -c .count)" '1'
expect "count: fixed" "$(pc count --state fixed --json | jq -c .count)" '1'
expect "sightings: oldest first" \
  "$(pc sightings pilot-one --json | jq -c '[.sightings[].type]')" '["first","sighting","close"]'
expect "show: the closed papercut" \
  "$(pc show pilot-one --json | jq -c '[.slug, .state, .fixed_by, .seen_count]')" \
  '["pilot-one","fixed","EdgeVector/papercuts #0","2"]'

echo "== a sighting after the fix =="
expect "file: the fixed symptom comes back, marked after the fix" \
  "$(pc file --title "Pilot defect one back" --symptom "pilot symptom one" --component ci-alpha --json | jq -c '[.result, .slug, .after_fix]')" \
  '["known","pilot-one",true]'

echo "== recount agrees with the written counts =="
expect "recount finds the counts it already holds" \
  "$(pc recount --json | jq -c '[.result, .total, (.counts == .previous)]')" '["recounted",3,true]'

if [ "$failures" -ne 0 ]; then
  echo "app-check: $failures check(s) failed" >&2
  exit 1
fi
echo "app-check PASSED"
