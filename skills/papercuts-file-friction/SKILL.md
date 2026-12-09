---
name: papercuts-file-friction
description: "Report a real workflow defect with Papercuts, let the app deduplicate it, and record the exact result."
---

# File friction

Use `papercut file --component "$component" --title "$title" --symptom "$symptom" --text - --json` and send the evidence on stdin. The one-line symptom should describe the observable failure consistently. Include the original operation, relevant version or environment, and redacted output in the evidence. Keep tentative causes separate from observations.

The app decides whether a symptom is new. If it returns exit 3, read the nearby candidates. For the same issue use `papercut see "$slug"`. Use `--new` only for a demonstrably different issue. If an existing report was accepted as wontfix, preserve that decision.

Report the returned slug, whether a new record or sighting was created, and its actual state.
