# Agent instructions

- Do not write, restore, or run tests, and do not add a fixture harness. Use
  format, lint, and build checks. Use the real command for product proof.
- LastDB has no scan. Read by a key. Put independent reads in one batch and
  the mutations of one change in one batch. Do not send one call per record.
- `Defect` is one schema with named alternate keys. Do not add a projection
  schema or a second copy of a field.
- Do not add an importer, migration code, or a dual reader. A key change means
  a new schema name and a fresh start for that schema.
- `lastdb-app.json` owns the schema declarations. Change a schema there.
- Never copy the primary database. A trial node uses synthetic data and
  `EXEMEM_ENV=dev`.
- A schema or app install on the primary needs Tom's approval.
- Keep raw logs, receipts, and generated output outside Git. The CI summary
  and artifacts are the validation record.
- Builds and validation run in GitHub Actions.
