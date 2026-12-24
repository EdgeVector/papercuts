---
name: papercuts-file-friction
description: "Report a real workflow defect with Papercuts, let the app deduplicate it, and record the exact result."
---

# File friction

Use `papercut file --component "$component" --repo "$owner/$name" --severity p2 --title "$title" --symptom "$symptom" --text - --json` and send the evidence on stdin.

- `--severity` is `p0`, `p1`, `p2` (the default) or `p3`; `p0` is the most severe.
- `--repo` is the owner/name repository that would hold the fix. Give it when one applies; it is empty by default.
- `--component` names the tool, app or area. Reuse a name already in use: `papercut list --repo "$owner/$name" --json` shows the `component` of the open ones. A new spelling of the same component hides similar reports.
- `--symptom` is the dedupe key. Write one line that describes the observable failure the same way every time, with no timestamps, run ids, commit SHAs or temporary paths. Put those in `--text`.
 Include the original operation, relevant version or environment, and redacted output in the evidence. Keep tentative causes separate from observations.

The app decides whether a symptom is new. If it returns exit 3, read the nearby candidates. For the same issue use `papercut see "$slug" --text - --json`. Use `--new` only for a demonstrably different issue. If an existing report was accepted as wontfix, preserve that decision.

For a known symptom, compare the returned `component` and `title` with your problem. A different one means the symptom was too generic: file again with a symptom that names your problem. `after_fix: true` means the recorded fix did not hold; say so.

Report the returned slug, whether a new record or sighting was created, and its actual state.
