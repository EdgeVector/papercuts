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

## Install

```bash
lastdb app install papercuts
```

## Use

```bash
papercut file --component <c> --title "<what is wrong>" --symptom "<one line>" --text "<exact output, repro, suggested fix>"
```

The tool decides whether the papercut is new. The caller does not.

`papercut --help` lists the other commands. Every command takes `--json`.

## Development

`.github/workflows/ci-required.yml` is the merge gate: format, clippy and a release
build. The repo has no tests.
