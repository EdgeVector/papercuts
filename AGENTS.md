# Agent instructions

- Do not write, restore, or run tests, and do not add a fixture harness. Use
  format, lint, and build checks. Use the real command for product proof.
- LastDB has no scan. Read by a key. Put independent reads in one batch and
  the mutations of one change in one batch. Do not send one call per record.
- `Defect` is one schema with fields marked as alternate keys (`field_keys`).
  LastDB computes the entries from the record. Do not send `alternates` in a
  write, do not add a named key, and do not add a projection schema or a
  second copy of a field.
- Do not add an importer, migration code, or a dual reader. A key change is a
  change of the marks in `lastdb-app.json`: LastDB fills the key from the
  records.
- `lastdb-app.json` owns the schema declarations. Change a schema there.
- Never copy the primary database. A trial node uses synthetic data and
  `"dev", LASTSEEK_EMBEDDER=LASTDB_CLOUD_ENV="dev", EXEMEM_ENV="dev", LASTSEEK_EMBEDDER=dev`.
- A schema or app install on the primary needs Tom's approval.
- Keep raw logs, receipts, and generated output outside Git. The CI summary
  and artifacts are the validation record.
- Builds and validation run in GitHub Actions.
- The app reaches a node only through the `lastdb_app_client` crate (pinned to
  a crates.io version in `Cargo.toml`) and, in CI, the `lastdb` command. Do not build a
  socket path, do not call a raw `/api/` or `/v1/` route, and do not match on
  error text. CI starts its node with `lastdb dev`; the `app-ci-rules` lint is
  an error in this repo.
