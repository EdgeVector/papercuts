#!/usr/bin/env bash
# The ci-required gate: shell syntax, manifest shape, format, lint, build.
# The repo has no tests and adds none.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== app versioning =="
python3 scripts/check-app-versioning.py

echo "== shell syntax =="
bash -n scripts/ci.sh
bash -n scripts/registry-prepare.sh
bash -n scripts/app-check.sh
bash -n scripts/release-asset.sh
bash -n scripts/run-manifest-steps.sh
bash -n ci/gates_prepare.sh
python3 -c 'import ast, pathlib; ast.parse(pathlib.Path("scripts/capture-upgrade.py").read_text())'

echo "== manifest =="
want_version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
lock_version="$(awk '/^name = "papercuts"$/{getline; if ($0 ~ /^version = "/) {gsub(/^version = "|"$/, ""); print; exit}}' Cargo.lock)"
if [ "$lock_version" != "$want_version" ]; then
  echo "Cargo.lock: papercuts version is '$lock_version', want '$want_version'" >&2
  exit 1
fi
jq -e --arg version "$want_version" '
  def marks: .fields | map_values(select(has("key")) | .key);
  .app_api_version == 6
  and (.schemas | all(has("field_keys") == false and (.fields | type == "object" and length > 0
        and all(.type != null and (.description | type == "string")))))
  and .app_id == "papercuts" and .version == $version
  and .dependencies == {}
  and (.schemas | map(.name) == ["Defect", "Sighting", "StateCount"])
  and (.schemas[0].record_keys == {"primary": {"kind": "hash"}})
  and (.schemas[1].record_keys == {"primary": {"kind": "hash_range", "range_type": "string"}})
  and (.schemas[2].record_keys == {"primary": {"kind": "hash"}})
  and (.schemas[0] | marks == {
        "state": {"alternate_key": {"order_by": ["severity"]}},
        "symptom_hash": {"alternate_key": true},
        "component": {"alternate_key": {"order_by": ["state"]}},
        "goal_slug": {"alternate_key": true}})
  and (.schemas[1:] | all(marks == {}))
  and (.install.links == [{"source": "dist/papercut", "command": "papercut"}])
  and ([.install.prepare[], .install.probe[], .install.post_install[]] | all((.timeout_ms | type == "number" and . == floor and . >= 1000 and . <= 600000)))
  and (.install.probe | map(.argv) == [["./dist/papercut", "--version"]])
  and (.access.read == ["papercuts/Defect", "papercuts/Sighting", "papercuts/StateCount"])
  and (.access.write == ["papercuts/Defect", "papercuts/Sighting", "papercuts/StateCount"])
  and (.access.extensions == [])
' lastdb-app.json >/dev/null || {
  echo "lastdb-app.json: wrong app, version, schema list, record_keys.primary, dependencies that are not an empty map, the marked fields of Defect, access, probe, an untyped field, or a step timeout outside 1000..600000 milliseconds" >&2
  exit 1
}

echo "== fmt =="
cargo fmt --check

echo "== clippy =="
cargo clippy --locked --bins -- -D warnings

echo "== release build =="
cargo build --locked --release
got_version="$(./target/release/papercut --version)"
if [ "$got_version" != "papercut $want_version" ]; then
  echo "papercut --version printed '$got_version', want 'papercut $want_version'" >&2
  exit 1
fi
# The binary reads its declarations from the manifest at compile time.
./target/release/papercut schemas | jq -e 'length == 3' >/dev/null
echo "ci gate PASSED"
