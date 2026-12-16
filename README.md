# papercuts

**Record the friction you hit in real work, with a dated list of sightings. CLI: papercut.**

A [LastDB](https://lastdb.com) app. LastDB lets you build collaborative apps without running infrastructure.

[All apps](https://lastdb.com/apps) · [Install LastDB](https://lastdb.com/docs/install) · [Build an app](https://lastdb.com/developer)

Release compatibility and version sources: [VERSIONING.md](VERSIONING.md).

A LastDB app that records papercuts. A papercut is friction you hit during real
work: a tool that misbehaves, a confusing error, a stale rule, a manual
workaround.

The model is a small `Defect` record plus an append-only `Sighting` list, and
one `StateCount` record per state. The command is `papercut`. The app depends on the LastDB daemon and nothing else.

Designs (in the brain): `design-papercut-defect-app-20261012`, amended by
section 6 of `design-dev-loop-one-owner-goal-papercut-20261116`.

## The one command an agent needs

```bash
papercut file --component <c> --title "<what is wrong>" --symptom "<one line>" --text "<exact output, repro, suggested fix>"
```

The tool decides whether the papercut is new. The caller does not.

| The symptom matches a papercut in state | Result | Exit |
|---|---|---|
| no match | Creates the papercut. Prints `new: <slug> state=open`. | 0 |
| `open`, `partial` | Records a Sighting. Prints `known: <slug> state=open`. | 0 |
| `fixed` | Records a Sighting marked `after_fix`. State stays `fixed`. | 0 |
| `verified` | Records a Sighting. State becomes `open`. Prints `regression:`. | 0 |
| `wontfix` | Records a Sighting. Prints `accepted by <decision_ref>, no action`. State stays. | 0 |
| `retired` | Records a Sighting. State becomes `open`. Prints `reopened:`. | 0 |
| `duplicate` | Records the Sighting on the papercut it repeats. | 0 |
| no match, but similar papercuts in the component | Writes nothing. Lists the candidates. | 3 |

A match is exact: the SHA-256 of the symptom after lowercase and with
punctuation and spacing removed. After exit 3, run `papercut see <slug>` for the
same problem, or repeat the command with `--new` for a different one.

## States

`open`, `partial`, `fixed`, `verified`, `wontfix`, `retired`, `duplicate`.

- `wontfix` means an accepted decision declined to repair it. It requires `--decision-ref`,
  the slug of the decision record. A sighting never reopens it.
- `retired` is a bookkeeping close, for example stale by age. A sighting
  reopens it.
- `verified` requires `--verified-by`, the live check you ran.

## Commands

| Command | What it does |
|---|---|
| `papercut file` | Report a papercut. See the table above. |
| `papercut see <slug>` | Record a sighting or evidence on a known papercut. |
| `papercut close <slug> --state <s> --evidence "..."` | `fixed`, `verified`, `wontfix`, `retired` or `duplicate`. |
| `papercut set <slug>` | Change severity, component, title, repo, kind, tags or goal. `--state open` or `partial`. |
| `papercut list` | By state (default `open`), `--severity p0,p1`, `--component`, or `--goal`. Never prints a symptom. |
| `papercut census` | The count in each state. Seven reads by key of the `StateCount` records. |
| `papercut recount` | Writes the exact count of each state from the `Defect` keys. Safe to repeat. |
| `papercut sightings <slug>` | The sightings of one papercut, oldest first. |
| `papercut count --state open --severity p0,p1` | Prints one number. Exits non-zero when the read fails, and then prints no number. |
| `papercut show <slug>` | One papercut. |
| `papercut schemas` | Prints the declarations. Reads no node. |
| `papercut ping` | Checks that the node serves the papercuts schemas. |

Every command takes `--json`. `--text -` and `--evidence -` read stdin.

## Storage

LastDB is a key lookup store. A scan does not exist. Each command reads by a
key, or a range under one hash.

| Question | Read |
|---|---|
| One papercut | `Defect` by `slug` |
| Exact dedupe | `Defect` through `symptom_hash`, hash = the symptom hash |
| List, the p0 and p1 gate, recount | `Defect` through `state`, hash = the state, ordered by `severity`; one severity is the prefix `["p0"]` |
| One component, one state | `Defect` through `component`, hash = the component, ordered by `state`; one state is the prefix `["open"]` |
| Members of a repair goal | `Defect` through `goal_slug`, hash = the goal slug (no entry when the goal is empty) |
| Sightings of one papercut | `Sighting`, hash = `slug`, range = `<seen_at>#<reporter>#<4 hex>` |
| Census | `StateCount` by `state`, one record per state |

`Defect` is one schema with four fields marked as alternate keys. There is no
projection schema and there are no key names. The declaration (`key` on each field in
`lastdb-app.json`) marks `state` (ordered by `severity`), `symptom_hash`,
`component` (ordered by `state`) and `goal_slug`. A read names the field in
`via`. LastDB computes the entries of a record from its fields in the
transaction of the write, so the app sends the primary key and the record, and
no key value. A state change therefore moves the record's entries in the same
transaction as its field values. Under one value the records come in the order
of the `order_by` field, then of the slug. A prefix of a read is a whole field
value, never the start of one. `StateCount` is not a projection of `Defect`: it holds no copy of
a `Defect` field, only the number of papercuts in each state.

- Each command sends its independent reads in one `POST /app/v6/read` request.
- Each change is one `POST /app/v6/write` request. The reply comes after the write
  is on disk. A `file` writes the `Defect`, its first `Sighting` and the
  `open` count together.
  The command fails when the node does not confirm every mutation.
- A new record is a `create`. A change is a `replace` at the revision the
  command read. A lost race is HTTP 409. The command reads again.
- A read of one papercut by slug, and of one count, sends `key` with no range
  and no limit, so the node answers it on its point path.
- `census` reads the seven `StateCount` records by key. Each write that creates
  a papercut or changes its state also replaces the two counts it moves, at the
  revisions the command read, in the same `/app/v6/write` request. A concurrent
  command that changed a count first makes the write fail with HTTP 409, and
  the command reads again, so no count is lost.
- The first `file` on a proven-empty app store creates the Defect, its first
  Sighting and all seven StateCount records together. It proves empty primary-key
  membership of all three schemas and conditions each count create on absence.
  A concurrent initializer loses the atomic write and reads again. This path
  never resets existing counts or repairs uncertain existing data.
- Otherwise, the app does not recompute a count by itself. When a required count
  is missing, `census` and a write that would change it fail with a message that
  names `papercut recount`. `recount` reads the
  count records, counts the `Defect` keys of each state, and writes all seven
  counts in one write at the revisions it read. A change in between fails that
  write, and it counts again. Run it for an existing uncounted store or when a
  count is in doubt. A fresh ordinary filing requires no manual recount.
- `count` (the p0 and p1 gate) asks for keys only and counts them. The app API
  has no count route.
- A change of the marks is a schema update. LastDB then fills the changed key
  from the records in the background. A read through that key waits for the
  fill, for at most 10 seconds on the node, and is then refused with the
  code `key_filling`. The command sends that read again, 30 runs in all.
- Every request carries `X-LastDB-Client: papercut`. A launched app also sends
  `X-LastDB-App` with its app id.
- Limits: title 300 bytes, symptom 2 KiB, sighting text 8 KiB.

`lastdb-app.json` is the one owner of the schema declarations. The binary reads
its `schemas` list at compile time. The installer places the schemas. The app
does not declare them when it runs.

## Environment

| Variable | Meaning |
|---|---|
| `LASTDB_SOCKET_PATH` | The app socket. The launcher and `lastdb dev exec` set it. `lastdb_app_client` finds the socket from it, else `owner.sock` in `LASTDB_HOME` (default `~/.lastdb`). |
| `LASTDB_APP` | The app id. The launcher sets it. The client sends it as `X-LastDB-App`. |
| `LASTDB_APP_DATA` | The app's data folder. This app keeps no files of its own. A restricted source build puts Cargo's home here. |
| `PAPERCUT_REPORTER` | The reporter name of a sighting. Default `$USER`. |
| `PAPERCUT_REQUEST_TIMEOUT_SECS` | The deadline of one request. Default 60. |

The proposed 0.8.0 release targets app API 6 with `lastdb_app_client` and `lastdb_api` 7.9.0. `Cargo.toml`
pins its crates.io version, and `Cargo.lock` records the package checksum.
The app builds no socket path and matches no error text.

## Build, release and install

- CI (`.github/workflows/ci-required.yml`) runs format, clippy and a release
  build. The repo has no tests. Its `app-check` job runs on two released
  LastDBs. The newest nightly is the gate. Stable lane advisory until a
  stable LastDB with app API 6 ships; re-require it after that release. A
  stable failure does not block a merge. Each run starts a node with
  `lastdb dev`, installs the app, and runs `scripts/app-check.sh` as the app
  with the built `papercut` binary: file, see, list, close, census and the
  rest, captured for manual review without fixed-output expectations. It also
  captures fresh and concurrent filings, upgrades generated 0.4.3 data to the
  candidate and stops/starts that same owner before further reads and writes.
  These are native dev declarations/grants and app binary/data operations,
  not signed registry activation. CI records sources, verified binary digests,
  actual output and cleanup in a 14-day artifact; a successful command alone
  does not qualify preservation. In the same session it runs the
  manifest's `prepare` and `probe` steps as written. The `package` job checks
  the release asset on every run. The lint `app-ci-rules` is an error here.
- A push to `main` publishes the darwin-arm64 binary as the release asset
  `build-<commit>` with its `SHA256SUMS`.
- The app installs through the LastDB app registry. `lastdb-app.json` carries the
  `install` section. Its `prepare` step, `scripts/registry-prepare.sh`, downloads
  and verifies the release asset of the installed commit, or builds from source.
- `lastdb app publish --manifest lastdb-app.json` lists a commit in the registry.
  `lastdb app install papercuts` installs it and places the schemas. On the
  primary, the install requires node-owner approval.
- Version 0.7.3 requires app API 5 and uses the generated Rust SDK 5.1.3.
- Version 0.6.0 moves to app API 3: `lastdb-app.json` declares
  `app_api_version` 3 and its declared schemas carry no `owner_app_id`, and
  the app uses `lastdb_app_client` 3.0.0 and `lastdb_api` 3.0.0. It needs a
  LastDB that serves app API version 3; an older node refuses it. Commands,
  output, schemas and stored data do not change.
- Version 0.5.1 moves to `lastdb_app_client` 2.0.3 and `lastdb_api` 2.0.3
  (LastDB API 65). A node on API 65 refuses a 2.0.0 client. Commands, output
  and schemas do not change.
- Version 0.5.0 moves to the strict LastDB API contract: `lastdb-app.json`
  declares `app_api_version` 2 and no `field_data_classifications`, and the
  app uses `lastdb_app_client` 2.0.0, whose requests, replies and errors are
  the `lastdb_api` 2.0.0 contract types (LastDB API 62). It needs a LastDB
  that serves app API version 2; an older node refuses it. Commands, output
  and schemas do not change.
- Version 0.4.1 keeps every command and output of 0.4.0 and replaces the
  app's own HTTP client with `lastdb_app_client`. A developer socket is now
  named by `LASTDB_SOCKET_PATH` alone.
- Version 0.4.0 moved `Defect` from four named keys, whose values the app
  sent, to four marked fields. Its declaration removes the named keys and
  marks the fields in one update. On a database that holds `Defect` records
  the install changes no record: LastDB deletes the old entries and fills the
  four keys from the records. On a new database the install places the schema
  with its marks and there is nothing to fill.
- The node must be a LastDB build that has marked fields and a key change on a
  schema with records (EdgeVector/lastdb #2057, #2058 and #2059: `main` at
  `0a8aec396` or later). The manifest has no field for a minimum LastDB build.
  This version does not work on an older build, so install it only on such a
  build.
- The install probe runs `papercut --version` only. A restricted probe has the
  app socket and no app id, so it cannot call the app API. `papercut ping`
  is for a developer on the owner socket, or for the app after the launcher
  starts it with `LASTDB_APP`.

A trial uses a node on synthetic data with `LASTDB_CLOUD_ENV=dev`. It never uses a
copy of the primary.

## Contributing

Open issues and pull requests in this repository. LastDB's
[contributing guide](https://github.com/EdgeVector/lastdb/blob/main/CONTRIBUTING.md)
and [code of conduct](https://github.com/EdgeVector/lastdb/blob/main/CODE_OF_CONDUCT.md)
apply here too. Ask questions in
[LastDB Discussions](https://github.com/EdgeVector/lastdb/discussions).
