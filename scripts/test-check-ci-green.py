#!/usr/bin/env python3
"""Self-test for scripts/check-ci-green.py (T11.10). No network: `gh` is stubbed.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

SCRIPT = pathlib.Path(__file__).resolve().with_name("check-ci-green.py")

# The three shapes in this repository: path-filtered CI, unfiltered gates, and
# a release workflow that a branch push never starts.
FILTERED = """name: port
on:
  push:
    branches: [main]
    paths:
      - 'port/**'
  workflow_dispatch:
jobs: {}
"""
UNFILTERED = """name: gates
on:
  push:
    branches: [main]
  pull_request:
jobs: {}
"""
TAGS_ONLY = """name: release
on:
  push:
    tags: ['x-v*']
  workflow_dispatch:
jobs: {}
"""
MANUAL = """name: manual
on:
  workflow_dispatch:
jobs: {}
"""
WORKFLOWS = {
    "port-ci.yml": FILTERED,
    "gates.yml": UNFILTERED,
    "release.yml": TAGS_ONLY,
    "manual.yml": MANUAL,
}


def run_record(name, conclusion="success", status="completed", event="push", at="1", id=1):
    return {
        "path": f".github/workflows/{name}",
        "event": event,
        "status": status,
        "conclusion": conclusion if status == "completed" else None,
        "created_at": at,
        "id": id,
        "html_url": f"https://example.invalid/{id}",
    }


def main():
    failures = []
    with tempfile.TemporaryDirectory() as scratch:
        scratch = pathlib.Path(scratch)
        repo = scratch / "repo"
        (repo / "scripts").mkdir(parents=True)
        (repo / ".github/workflows").mkdir(parents=True)
        shutil.copy(SCRIPT, repo / "scripts")
        for name, text in WORKFLOWS.items():
            (repo / ".github/workflows" / name).write_text(text)
        (repo / "file").write_text("one\n")
        env = {
            k: v for k, v in os.environ.items() if not k.startswith("GIT_")
        }
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")

        def git(*args):
            return subprocess.run(
                ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
                cwd=repo, env=env, check=True, capture_output=True, text=True,
            ).stdout.strip()

        git("init", "-q")
        git("add", ".")
        git("commit", "-q", "-m", "one")

        bin_dir = scratch / "bin"
        bin_dir.mkdir()
        answer = scratch / "answer"
        stub = bin_dir / "gh"
        stub.write_text(
            '#!/bin/sh\n'
            f'echo "$*" >>"{scratch}/asked"\n'
            f'[ -f "{answer}" ] || {{ echo "HTTP 502" >&2; exit 1; }}\n'
            f'cat "{answer}"\n'
        )
        stub.chmod(0o755)
        env["PATH"] = f"{bin_dir}{os.pathsep}{env['PATH']}"

        def expect(label, runs, status, needle, args=()):
            if runs is None:
                answer.unlink(missing_ok=True)
            else:
                answer.write_text("".join(json.dumps(r) + "\n" for r in runs))
            done = subprocess.run(
                [sys.executable, str(repo / "scripts/check-ci-green.py"), *args],
                cwd=repo, env=env, capture_output=True, text=True,
            )
            said = done.stdout + done.stderr
            if done.returncode != status or needle not in said:
                failures.append(f"{label}: exit {done.returncode}, wanted {status} and {needle!r}\n{said}")
            else:
                print(f"ok   {label}")

        good = [run_record("port-ci.yml"), run_record("gates.yml", id=2)]
        expect("all passed", good, 0, "all 2 branch workflows passed")
        expect(
            "one failed",
            [run_record("port-ci.yml", "failure"), good[1]],
            1, "port-ci.yml did not pass (failure)",
        )
        # The shape of 46944d87: the path filter skipped the workflow.
        expect("one skipped by its path filter", [good[1]], 1, "port-ci.yml has not run")
        expect("nothing ran", [], 1, "gates.yml has not run")
        expect(
            "one still running",
            [run_record("port-ci.yml", status="in_progress"), good[1]],
            1, "port-ci.yml has not finished",
        )
        expect(
            "one cancelled",
            [run_record("port-ci.yml", "cancelled"), good[1]],
            1, "did not pass (cancelled)",
        )
        expect(
            "a later dispatch passed",
            [run_record("port-ci.yml", "failure"),
             run_record("port-ci.yml", event="workflow_dispatch", at="2", id=3), good[1]],
            0, "OK:",
        )
        expect(
            "a later run failed",
            [run_record("port-ci.yml", "failure", event="schedule", at="2", id=3), *good],
            1, "port-ci.yml did not pass",
        )
        expect(
            "a pull request run does not count",
            [run_record("port-ci.yml", event="pull_request"), good[1]],
            1, "port-ci.yml has not run",
        )
        expect("GitHub cannot be asked", None, 2, "HTTP 502")
        expect("an unreadable answer", [{"unexpected": 1}], 2, "unexpected answer")
        expect("an unknown commit", good, 2, "rev-parse", args=("0" * 40,))

        asked = (scratch / "asked").read_text()
        if f"head_sha={git('rev-parse', 'HEAD')}" not in asked:
            failures.append("the full commit hash was not asked for")

        (repo / "file").write_text("two\n")
        expect("uncommitted changes to what would be published", good, 1, "uncommitted changes")
        first = git("rev-parse", "HEAD")
        git("commit", "-qam", "two")
        (repo / "file").write_text("three\n")
        expect("an older commit, with a dirty tree", good, 0, "OK:", args=(first,))

    if failures:
        print("\n".join(f"FAIL {f}" for f in failures), file=sys.stderr)
        sys.exit(1)
    print("OK: check-ci-green.py refuses every commit that is not green.")


if __name__ == "__main__":
    main()
