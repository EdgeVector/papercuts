---
name: papercuts-triage-and-verify
description: "Find open papercuts, inspect individual evidence and sightings, and record a supported closure or verification."
---

# Triage and verify

Use `papercut list --component "$component" --state open --json` for an open list, `papercut show "$slug" --json` for the record, and `papercut sightings "$slug" --json` for its observed history. Use `papercut census --json` for state counts.

When closing, verify the basis for the exact state. A source fix can be recorded as `fixed`. To mark `verified`, reproduce the original app operation on the relevant deployed or installed version, observe the corrected result, and pass the identifying evidence and `--verified-by` with `papercut close "$slug" --state verified`. Use the documented decision reference for a wontfix. Follow the CLI help for required arguments.

Read the record again and report the actual state. A green merge check is useful evidence of a source change. Verification requires the original product symptom to be resolved.
