# papercuts

A LastDB app that records papercuts. A papercut is friction you hit during real
work: a tool that misbehaves, a confusing error, a stale rule, a manual
workaround.

The model is a small `Defect` record plus an append-only `Sighting` list. The
command is `papercut`. The app depends on the LastDB daemon and nothing else.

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

- `wontfix` means Tom decided not to repair it. It requires `--decision-ref`,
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
| `papercut census` | The count in each state. Seven exact keyed counts in one request. |
| `papercut sightings <slug>` | The sightings of one papercut, oldest first. |
| `papercut count --state open --severity p0,p1` | Prints one number. Exits non-zero when the read fails, and then prints no number. |
| `papercut show <slug>` | One papercut. |
| `papercut init` | Declares the two schemas on the node. On the primary this needs Tom's approval. |
| `papercut schemas` | Prints the declarations. Reads no node. |
| `papercut ping` | Checks that the node answers. |

Every command takes `--json`. `--text -` and `--evidence -` read stdin.

## Storage

LastDB is a key lookup store. A scan does not exist. Each command reads by a
key, or a range under one hash.

| Question | Read |
|---|---|
| One papercut | `Defect` by `slug` |
| Exact dedupe | `Defect`, key `by_symptom`, hash = `symptom_hash` |
| List, census, the p0 and p1 gate | `Defect`, key `by_state`, hash = `state`, range = `<severity>#<slug>` |
| One component, one state | `Defect`, key `by_component`, hash = `component`, range = `<state>#<slug>` |
| Members of a repair goal | `Defect`, key `by_goal`, hash = `goal_slug`, range = `slug` (absent when empty) |
| Sightings of one papercut | `Sighting`, hash = `slug`, range = `<seen_at>#<reporter>#<4 hex>` |

`Defect` is one schema with four named alternate keys. There is no projection
schema. The declaration (`record_keys` in `lastdb-app.json`) states the kind and
range type of each key. The app composes each alternate address, for example
`<severity>#<slug>`, and sends it with the record in one native write. A state
change therefore moves the record's addresses in the same transaction as its
field values.

- Each command sends its independent reads in one `/api/queries/batch` request.
- Each change is one `/api/mutations/batch` request with `durability: durable`.
  A `file` writes the `Defect` and its first `Sighting` together. A command
  fails when the node returns no durable receipt.
- A replace carries the revision it read. A lost race reads again.
- Every request carries `X-LastDB-Client: papercut`.
- Limits: title 300 bytes, symptom 2 KiB, sighting text 8 KiB.

`lastdb-app.json` is the one owner of the schema declarations. The binary reads
its `schemas` list at compile time.

## Environment

| Variable | Meaning |
|---|---|
| `PAPERCUT_SOCKET_PATH` | The node socket. Default `$LASTDB_HOME/data/folddb.sock`, home `~/.lastdb`. |
| `PAPERCUT_REPORTER` | The reporter name of a sighting. Default `$USER`. |
| `PAPERCUT_REQUEST_TIMEOUT_SECS` | The deadline of one request. Default 60. |

## Build, release and install

- CI (`.github/workflows/ci-required.yml`) runs format, clippy and a release
  build. The repo has no tests.
- A push to `main` publishes the darwin-arm64 binary as the release asset
  `build-<commit>` with its `SHA256SUMS`.
- The app installs through the LastDB app registry. `lastdb-app.json` carries the
  `install` section. Its `prepare` step, `scripts/registry-prepare.sh`, downloads
  and verifies the release asset of the installed commit, or builds from source.
- `lastdb app publish --manifest lastdb-app.json` lists a commit in the registry.
  `lastdb app install papercuts` installs it. `papercut init` then declares the
  schemas. On the primary, the install and the init each need Tom's approval.

A trial uses a node on synthetic data with `EXEMEM_ENV=dev`. It never uses a
copy of the primary.
