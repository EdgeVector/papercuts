---
name: papercuts-triage-and-verify
description: "Find open papercuts, inspect individual evidence and sightings, and record a supported closure or verification."
---

# Triage and verify

Use `papercut list --component "$component" --state open --json` for an open list, `papercut show "$slug" --json` for the record, and `papercut sightings "$slug" --json` for its observed history. Use `papercut census --json` for state counts.

To choose work:

- `papercut list --after-fix` lists `fixed` papercuts that were seen again after the fix.
- `papercut list --repo "$owner/$name"` narrows to one repository.
- `papercut list --sort seen-count` or `--sort last-seen` ranks them. `--seen-before YYYY-MM-DD` finds stale ones.
- `papercut count --state open --severity p0,p1` prints one number. A failed read exits non-zero and prints no number.

Use `papercut set "$slug"` to change severity, component, title, repo, kind, tags or goal, or to set the state to `open` or `partial`. Add `--note` to say why.

When closing, verify the basis for the exact state. A source fix can be recorded as `fixed`, with `--fixed-by "owner/name #PR"`. To mark `verified`, reproduce the original app operation on the relevant deployed or installed version, observe the corrected result, and pass the identifying evidence and `--verified-by` with `papercut close "$slug" --state verified`. Use the documented decision reference for a wontfix. Follow the CLI help for required arguments.

Read the record again and report the actual state. A green merge check is useful evidence of a source change. Verification requires the original product symptom to be resolved.
