#!/usr/bin/env python3
"""Capture real Papercuts operations for manual fresh-use/upgrade review in CI.

This runs app binaries with native dev-session declarations and grants. It does
not publish an app or prove signed-registry installation/activation. There are
no expected-output tables: read the captured command results before qualifying
preservation. All generated app data belongs to two disposable local sessions.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
import uuid


BASELINE = "504ce3f57f888a7257101f223157a885573be89f"
BASELINE_DIGEST = "d744b47d7072b8e4989390a21afd7f0fd002d0adb2a3fbe397bc81bdf1405654"
REPO = "EdgeVector/papercuts"
ASSET = "papercut-darwin-arm64"
STATES = ("open", "partial", "fixed", "verified", "wontfix", "retired", "duplicate")


def digest(path):
    value = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def verify_binary(binary, checksums, pinned=None):
    entries = []
    for line in checksums.read_text().splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].lstrip("*") == binary.name:
            entries.append(parts[0])
    if len(entries) != 1 or not re.fullmatch(r"[0-9a-f]{64}", entries[0]):
        raise ValueError(f"no unique SHA256SUMS entry for {binary.name}")
    actual = digest(binary)
    if actual != entries[0] or (pinned is not None and actual != pinned):
        raise ValueError(f"binary checksum does not match: {binary.name}")
    return actual


def unpack_source(archive, destination):
    """Extract only bounded regular source files from the pinned GitHub archive."""
    with tarfile.open(archive, "r:gz") as source:
        members = source.getmembers()
        if len(members) > 10000 or sum(member.size for member in members) > 50 * 1024 * 1024:
            raise ValueError("baseline source archive exceeds the source bound")
        roots = {PurePosixPath(member.name).parts[0] for member in members}
        if len(roots) != 1:
            raise ValueError("baseline source archive has no unique root")
        for member in members:
            relative = PurePosixPath(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("baseline source archive has an unsafe path")
            if not (member.isdir() or member.isfile()):
                raise ValueError("baseline source archive has a non-regular entry")
            target = destination.joinpath(*relative.parts[1:])
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with source.extractfile(member) as original, target.open("wb") as output:
                    shutil.copyfileobj(original, output)


class Capture:
    def __init__(self, project, output):
        self.project, self.output = project, output
        self.env = os.environ.copy()
        # Registry/GitHub credentials belong only to the gh fetch processes.
        for name in list(self.env):
            if name in ("GH_TOKEN", "GITHUB_TOKEN") or name.startswith(("LASTDB_", "FOLDDB_")):
                self.env.pop(name)
        self.env["LASTDB_CLOUD_ENV"] = "dev"
        self.sessions = {}

    def run(self, label, argv, gh=False, check=True, timeout=120, output_path=None):
        stdout = output_path if output_path is not None else self.output / f"{label}.stdout"
        stderr = self.output / f"{label}.stderr"
        command_env = self.env.copy()
        if gh:
            for name in ("GH_TOKEN", "GITHUB_TOKEN"):
                if name in os.environ:
                    command_env[name] = os.environ[name]
        started = time.time()
        with stdout.open("wb") as out, stderr.open("wb") as err:
            result = subprocess.run(
                [str(arg) for arg in argv], cwd=self.project,
                env=command_env, stdin=subprocess.DEVNULL,
                stdout=out, stderr=err, timeout=timeout, check=False,
            )
        (self.output / f"{label}.exit").write_text(f"{result.returncode}\n")
        (self.output / f"{label}.timing.json").write_text(json.dumps({
            "started_epoch_seconds": started, "finished_epoch_seconds": time.time(),
        }) + "\n")
        print(f"Captured {label}: exit {result.returncode}", flush=True)
        if check and result.returncode:
            raise RuntimeError(f"{label} exited {result.returncode}; see separate captures")
        return stdout

    def dev(self, session, *args):
        return ["lastdb", "dev", "--session", session, *args]

    def start(self, name):
        # Record ownership before up so a partially completed up is also cleaned.
        self.sessions[name] = None
        report = self.run(f"{name}-up", self.dev(name, "up", "--json"))
        facts = json.loads(report.read_text())
        root = Path(facts["directory"])
        parent = Path(self.env["HOME"]).resolve() / ".local/state/lastdb/sessions"
        if (root.parent != parent or not re.fullmatch(r"[0-9a-f]{16}", root.name)
                or root.is_symlink() or root.stat().st_uid != os.getuid()):
            raise ValueError("native session report did not identify an owned dev root")
        self.sessions[name] = root

    def install(self, session, source, label):
        self.run(label, self.dev(session, "install", "owner", source))

    def pc(self, session, binary, *args):
        return self.dev(session, "exec", "--as-app", "papercuts", "owner", "--", binary, *args)

    def file_args(self, slug, description):
        return [
            "file", "--slug", slug, "--title", description,
            "--symptom", f"{description}: {slug}", "--component", slug,
            "--repo", REPO, "--severity", "p2", "--reporter", "ci-compatibility", "--json",
        ]

    def snapshot(self, session, binary, label, slugs):
        calls = [(f"{label}-census", self.pc(session, binary, "census", "--json"))]
        for state in STATES:
            calls.extend([
                (f"{label}-list-{state}", self.pc(session, binary, "list", "--state", state, "--limit", "1000", "--json")),
                (f"{label}-list-{state}-tsv", self.pc(session, binary, "list", "--state", state, "--limit", "1000")),
            ])
        for slug in slugs:
            calls.extend([
                (f"{label}-{slug}-show", self.pc(session, binary, "show", slug, "--json")),
                (f"{label}-{slug}-sightings", self.pc(session, binary, "sightings", slug, "--limit", "1000", "--json")),
            ])
        # Independent public reads run together; each command batches its own keys.
        with ThreadPoolExecutor(max_workers=4) as pool:
            futures = [pool.submit(self.run, name, command) for name, command in calls]
            for future in futures:
                future.result()

    def cleanup(self):
        failures = []
        for session, root in reversed(list(self.sessions.items())):
            try:
                self.run(f"{session}-cleanup", self.dev(session, "down", "--delete"))
                if root is None:
                    raise RuntimeError("up did not report a root; native cleanup ran but absence is unqualified")
                if root.exists() or root.is_symlink():
                    raise RuntimeError("owned session root remains after native cleanup")
                print(f"Verified removed session {session}", flush=True)
            except Exception as error:
                failures.append(f"{session}: {error}")
        return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-binary", required=True, type=Path,
                        help="CI-built binary with SHA256SUMS beside it")
    parser.add_argument("--output-dir", required=True, type=Path,
                        help="new capture directory under RUNNER_TEMP, outside Git")
    args = parser.parse_args()
    if (os.environ.get("CI") != "true" or os.environ.get("GITHUB_ACTIONS") != "true"
            or not os.environ.get("RUNNER_TEMP")):
        raise ValueError("this capture runs only in GitHub Actions with RUNNER_TEMP")
    project = Path(__file__).resolve().parents[1]
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    output = args.output_dir.resolve()
    if runner_temp not in output.parents or project == output or project in output.parents:
        raise ValueError("output-dir must be under RUNNER_TEMP and outside the source checkout")
    binary = args.candidate_binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("candidate binary must be an executable regular file")
    candidate_digest = verify_binary(binary, binary.parent / "SHA256SUMS")
    output.mkdir(parents=True, mode=0o700, exist_ok=False)
    capture = Capture(project, output)
    suffix = uuid.uuid4().hex[:12]
    fresh, upgrade = f"pc-fresh-{suffix}", f"pc-upgrade-{suffix}"
    source_root = Path(tempfile.mkdtemp(prefix="papercuts-baseline-", dir=runner_temp))
    failures = []
    try:
        revision = capture.run("candidate-source", ["git", "rev-parse", "HEAD"]).read_text().strip()
        if revision != os.environ.get("GITHUB_SHA"):
            raise ValueError("candidate checkout does not match the workflow source")
        archive = capture.run("baseline-source-download", [
            "gh", "api", f"repos/{REPO}/tarball/{BASELINE}",
        ], gh=True, output_path=source_root / "source.tar.gz")
        source = source_root / "source"
        unpack_source(archive, source)
        # The archive is source material, not a command capture or retained artifact.
        archive.unlink()
        assets = source_root / "assets"
        assets.mkdir()
        capture.run("baseline-release-download", [
            "gh", "release", "download", f"build-{BASELINE}", "--repo", REPO,
            "--pattern", ASSET, "--pattern", "SHA256SUMS", "--dir", assets,
        ], gh=True)
        baseline = assets / ASSET
        baseline_digest = verify_binary(baseline, assets / "SHA256SUMS", BASELINE_DIGEST)
        baseline.chmod(0o700)
        baseline_version = capture.run("baseline-version", [baseline, "--version"]).read_text().strip()
        candidate_version = capture.run("candidate-version", [binary, "--version"]).read_text().strip()
        baseline_manifest = json.loads((source / "lastdb-app.json").read_text())
        candidate_manifest = json.loads((project / "lastdb-app.json").read_text())
        if baseline_manifest.get("app_id") != "papercuts" or baseline_manifest.get("version") != "0.4.3":
            raise ValueError("pinned baseline source is not Papercuts 0.4.3")
        if baseline_version != "papercut 0.4.3":
            raise ValueError("pinned baseline binary is not Papercuts 0.4.3")
        if (candidate_manifest.get("app_id") != "papercuts"
                or candidate_version != f"papercut {candidate_manifest.get('version')}"):
            raise ValueError("candidate binary version does not match its source manifest")
        context = {
            "baseline_source": BASELINE, "baseline_binary_sha256": baseline_digest,
            "candidate_source": revision, "candidate_binary_sha256": candidate_digest,
            "candidate_artifact": f"{ASSET}-{revision}",
            "candidate_artifact_run": os.environ["GITHUB_RUN_ID"],
            "candidate_artifact_attempt": os.environ["GITHUB_RUN_ATTEMPT"],
            "artifact_source_binding": "same-run build-macos artifact selected by workflow source SHA",
            "baseline_version_output": baseline_version, "candidate_version_output": candidate_version,
            "project": str(project), "fresh_session": fresh, "preservation_session": upgrade,
            "scope": "native dev declarations/grants and app binary/data compatibility; not signed registry activation",
            "qualification": "manual review of captures required; command success is not preservation qualification",
        }
        (output / "context.json").write_text(json.dumps(context, indent=2) + "\n")

        capture.start(fresh)
        capture.install(fresh, project, "fresh-install-candidate")
        first, second, third = (f"ci-first-{suffix}", f"ci-parallel-a-{suffix}", f"ci-parallel-b-{suffix}")
        capture.run("fresh-first-file", capture.pc(fresh, binary, *capture.file_args(first, "Initial operational filing")))
        capture.snapshot(fresh, binary, "fresh-after-first-file", [first])
        with ThreadPoolExecutor(max_workers=2) as pool:
            filings = [pool.submit(capture.run, label, capture.pc(fresh, binary, *capture.file_args(slug, description)))
                       for label, slug, description in (
                           ("fresh-parallel-a", second, "Concurrent delivery interruption"),
                           ("fresh-parallel-b", third, "Concurrent archive handoff"),
                       )]
            for filing in filings:
                filing.result()
        capture.snapshot(fresh, binary, "fresh-after-concurrent-files", [first, second, third])

        capture.start(upgrade)
        # A node on app API 2 or later refuses the 0.4.3 manifest. That refusal is
        # captured and is not a gate: existing-user compatibility is not
        # required. The candidate's own fresh session above still is.
        baseline_installed = False
        try:
            capture.install(upgrade, source, "preservation-install-baseline")
            baseline_installed = True
        except RuntimeError as error:
            print(f"Baseline 0.4.3 install refused; not a gate. {error}", flush=True)
        if baseline_installed:
            # Required by the old release, solely to establish legitimate prior-version data.
            capture.run("baseline-initialize-counts", capture.pc(upgrade, baseline, "recount", "--json"))
            primary, secondary = f"ci-existing-a-{suffix}", f"ci-existing-b-{suffix}"
            capture.run("baseline-file-primary", capture.pc(upgrade, baseline, *capture.file_args(primary, "Existing delivery interruption")))
            capture.run("baseline-file-secondary", capture.pc(upgrade, baseline, *capture.file_args(secondary, "Existing archive handoff")))
            capture.run("baseline-see", capture.pc(upgrade, baseline, "see", primary, "--text", "Observed again before upgrade", "--json"))
            capture.run("baseline-close", capture.pc(upgrade, baseline, "close", primary, "--state", "fixed",
                        "--evidence", "Recorded prior-version workflow completion", "--fixed-by", "CI operational capture", "--json"))
            capture.run("baseline-set-partial", capture.pc(upgrade, baseline, "set", secondary, "--state", "partial",
                        "--note", "Work remains before upgrade", "--json"))
            capture.snapshot(upgrade, baseline, "baseline-before-upgrade", [primary, secondary])
            capture.install(upgrade, project, "preservation-install-candidate")
            capture.snapshot(upgrade, binary, "candidate-before-further-writes", [primary, secondary])
            capture.run("preservation-stop-owner", capture.dev(upgrade, "stop", "owner"))
            capture.run("preservation-start-owner", capture.dev(upgrade, "start", "owner"))
            capture.run("preservation-resumed-status", capture.dev(upgrade, "status", "--json"))
            capture.snapshot(upgrade, binary, "candidate-after-reopen", [primary, secondary])
            capture.run("candidate-see", capture.pc(upgrade, binary, "see", primary,
                        "--text", "Observed after candidate upgrade and reopen", "--json"))
            capture.run("candidate-state-write", capture.pc(upgrade, binary, "set", secondary, "--state", "open",
                        "--note", "Resume work after upgrade and reopen", "--json"))
            capture.snapshot(upgrade, binary, "candidate-after-writes", [primary, secondary])
    except Exception as error:
        failures.append(str(error))
    finally:
        failures.extend(capture.cleanup())
        try:
            if source_root.is_symlink() or source_root.parent != runner_temp or source_root.stat().st_uid != os.getuid():
                raise ValueError("refusing cleanup of an unowned baseline source root")
            shutil.rmtree(source_root)
            if source_root.exists() or source_root.is_symlink():
                raise RuntimeError("baseline source root remains after cleanup")
            print("Verified removed baseline source and downloaded binaries", flush=True)
        except Exception as error:
            failures.append(str(error))
        (output / "cleanup.json").write_text(json.dumps({
            "sessions": {name: str(root) if root else None for name, root in capture.sessions.items()},
            "baseline_source_root": str(source_root), "failures": failures,
        }, indent=2) + "\n")
    if failures:
        raise RuntimeError("; ".join(failures))
    print("Capture operations and owned cleanup completed; manual compatibility review is still required.")


if __name__ == "__main__":
    main()
