# Papercuts compatibility contract

Papercuts remains experimental at 0.x. Its defect lifecycle, agent-facing command output and repair workflow have not been frozen as a reviewed 1.0 contract. Promotion requires the review and preservation evidence in the [common LastDB app versioning policy](https://github.com/EdgeVector/lastdb/blob/main/docs/app-versioning.md).

A `stable` registry channel is a distribution lane. It does not change the app's declared stability or compatibility promise.

## Supported public surface

The current surface includes documented `papercut` commands and options, exit behavior and JSON output; symptom normalization and deduplication; defect states; append-only sightings; and metadata-only receipts. Preserve the `papercuts/Defect`, `papercuts/Sighting` and `papercuts/StateCount` schema identities, primary keys and marked alternate fields.

Compatible upgrades preserve existing defects, sightings, counts and their key-based access. Defect and Sighting values stay separate; StateCount stores counts rather than copies of defects. Versions 0.4.4, 0.4.5, 0.4.6, 0.4.7 and 0.4.8 keep schema identities, key layouts, permissions, SDK and dependency minimums unchanged. The existing seven-column `list` TSV remains compatible with LastCorp consumers.

Version 0.4.4 lets an ordinary first filing create its counts only after proving all three app schemas empty. It does not reset existing counts or automatically repair uncertain data. Version 0.4.5 retains actual fresh-use, concurrent filing and pinned 0.4.3-to-candidate upgrade/reopen captures in CI. Version 0.4.6 publishes the updated release packaging (including S3 tarball and delegated CI publication) with Python 3.9-safe version checking and ignores `.portal-worktree` markers. Version 0.4.7 neutralizes internal operator names in CLI diagnostics, code comments, and repository documentation without changing schemas, data formats, or command contracts. Version 0.4.8 ships the `lastdb_app_client` 0.28.0 SDK update and enforces `Cargo.lock` root-package version alignment alongside the canonical `check-app-versioning.py` gate in `scripts/ci.sh`. Version 0.5.0 is an incompatible change for the node it runs on: the manifest declares `app_api_version` 2 (and drops `field_data_classifications`, which the node never stored), and the app uses `lastdb_app_client` 2.0.0 with the `lastdb_api` 2.0.0 contract types (LastDB API 62), so it needs a LastDB that serves app API version 2. Schema identities, key layouts, stored data and command output do not change. Version 0.5.1 moves to `lastdb_app_client` 2.0.3 and `lastdb_api` 2.0.3 (LastDB API 65), which an API 65 node requires; app API version, schemas, key layouts, stored data and command output do not change. Version 0.6.0 is an incompatible change for the node it runs on: the manifest declares `app_api_version` 3, its declared schemas no longer carry `owner_app_id` (app API 3 refuses it in a declaration; the app that declares a schema owns it), and the app uses `lastdb_app_client` 3.0.0 and `lastdb_api` 3.0.0, so it needs a LastDB that serves app API version 3. Schema identities, key layouts, stored data and command output do not change. Review those results before qualifying preservation; the capture does not establish signed registry activation or promote this app to 1.x.

An incompatible public change increments the experimental minor version after compatibility review. Compatible fixes, documentation and release tooling increment the patch. Experimental status does not permit data loss.

## Version sources and release evidence

`lastdb-app.json` and `Cargo.toml`'s package version produce the release. Clap's version output derives from that package version. `Cargo.lock` repeats the root version as generated resolution metadata; it is updated with the package rather than defining an independent release. Dependency and data-format versions are independent.

The canonical vendored checker runs in the existing source gate. Keep the real installed-app command operations, manifest prepare/probe path, macOS binary/package checks, accepted-main release asset and asset-install verification. Those CI operations and their cleanup must pass before publication; the source check alone does not prove compatibility or 1.0 readiness.

## 0.7.0

This release requires LastDB app API 5. Nodes on earlier app APIs must use the previous compatible release.

## 0.8.0 (proposed)

This experimental minor release requires LastDB app API 6 and pins both `lastdb_app_client` and `lastdb_api` to 7.9.0. Keep 0.7.3 on nodes that serve app API 5.

The manifest groups type and key information under each field. The Defect, Sighting and StateCount schemas keep the same primary keys and alternate key order. Writes still apply the record and its count changes together. The historical 0.4.3 upgrade capture still needs a compatible node for its original binary before the candidate can run on an upgraded node.

## 0.8.2 (proposed)

Compatible additions. `list` takes `--after-fix`, `--repo`, `--seen-before` and `--sort`, and its JSON items also carry `repo` and `first_seen_at`. A `file` or `see` that matches a papercut adds `component` and `title` to its JSON; its text output keeps the first line and adds a `matched:` line, and an `after-fix:` line when the papercut is `fixed`. The seven-column `list` TSV does not change. `close --state fixed` now clears the after-fix time of an earlier fix, as the other closing states already did. Schemas, keys and the app API 6 dependency pair are unchanged.
