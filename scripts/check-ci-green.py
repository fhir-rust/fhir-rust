#!/usr/bin/env python3
"""Refuse to publish from a commit whose GitHub workflows have not all passed.

    scripts/check-ci-green.py            # HEAD, which is what is about to be published
    scripts/check-ci-green.py <commit>   # any commit

Run it before `cargo publish` (agents/release.md §5). Asks GitHub, through
`gh`, for the workflow runs of the commit.

"All" means every workflow of that commit that runs on a branch push. A
workflow that its path filter skipped has not passed: dispatch it on a branch
that points at the commit. Commit 46944d87 changed only release scripts, so it
looked green while six workflows of its parent were red (audit 2026-12-31,
finding 3).

Only `push`, `workflow_dispatch` and `schedule` runs count; a pull request
run tests a merge commit, not this one. The newest run of a workflow decides.

Exit status: 0 all passed, 1 refused, 2 the question could not be asked.
CI_GREEN_REPO overrides the repository (default fhir-rust/fhir-rust).

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPOSITORY = os.environ.get("CI_GREEN_REPO", "fhir-rust/fhir-rust")
WORKFLOWS = ".github/workflows"
COUNTED_EVENTS = ("push", "workflow_dispatch", "schedule")


def cannot_ask(message):
    print(f"check-ci-green: {message}", file=sys.stderr)
    sys.exit(2)


def output(*command):
    try:
        return subprocess.run(
            command, cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        detail = getattr(error, "stderr", None) or error
        cannot_ask(f"`{' '.join(command)}` failed: {str(detail).strip()}")


def runs_on_branch_push(text):
    """Whether a workflow is triggered by a push to a branch.

    Only a `push` that names tags and no branches is left out. Any shape this
    does not recognise counts as a branch push, so that it is required.
    """
    in_on = in_push = False
    keys = set()
    seen_push = False
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent == 0:
            if stripped.startswith(("on:", '"on":', "'on':")):
                inline = stripped.split(":", 1)[1].split("#")[0].strip()
                if inline:
                    words = inline.strip("[]{}").replace(",", " ").split()
                    return "push" in words
                in_on = True
            else:
                in_on = False
            in_push = False
        elif in_on and indent == 2:
            in_push = stripped.startswith("push:")
            seen_push = seen_push or in_push
        elif in_push and indent == 4:
            keys.add(stripped.split(":", 1)[0])
    if not seen_push:
        return False
    tags_only = keys & {"tags", "tags-ignore"} and not keys & {"branches", "branches-ignore"}
    return not tags_only


def required_workflows(commit):
    paths = output("git", "ls-tree", "--name-only", commit, f"{WORKFLOWS}/").splitlines()
    return [
        path
        for path in paths
        if path.endswith((".yml", ".yaml"))
        and runs_on_branch_push(output("git", "show", f"{commit}:{path}"))
    ]


def newest_runs(commit):
    """Workflow path to its newest counted run on `commit`."""
    lines = output(
        "gh",
        "api",
        "--paginate",
        f"repos/{REPOSITORY}/actions/runs?head_sha={commit}&per_page=100",
        "--jq",
        ".workflow_runs[] | {path, event, status, conclusion, created_at, id, html_url}",
    ).splitlines()
    newest = {}
    for line in filter(str.strip, lines):
        try:
            run = json.loads(line)
            path = run["path"].split("@")[0]
            order = (run["created_at"], run["id"])
        except (ValueError, KeyError, TypeError, AttributeError):
            cannot_ask(f"unexpected answer from GitHub: {line[:200]}")
        if run.get("event") not in COUNTED_EVENTS:
            continue
        if path not in newest or order > (newest[path]["created_at"], newest[path]["id"]):
            newest[path] = run
    return newest


def problem(run):
    """Why a run does not count as passed, or None."""
    if run is None:
        return "has not run on this commit"
    if run.get("status") != "completed":
        return f"has not finished ({run.get('status')}): {run.get('html_url')}"
    if run.get("conclusion") != "success":
        return f"did not pass ({run.get('conclusion')}): {run.get('html_url')}"
    return None


def main():
    if len(sys.argv) > 2 or (len(sys.argv) == 2 and sys.argv[1].startswith("-")):
        print("usage: check-ci-green.py [commit]", file=sys.stderr)
        sys.exit(2)
    revision = sys.argv[1] if len(sys.argv) == 2 else "HEAD"
    commit = output("git", "rev-parse", "--verify", f"{revision}^{{commit}}").strip()
    failures = []
    if commit == output("git", "rev-parse", "HEAD").strip():
        dirty = output("git", "status", "--porcelain", "--untracked-files=no")
        if dirty.strip():
            failures.append(
                "the working tree has uncommitted changes, so what would be "
                "published is not this commit"
            )
    required = required_workflows(commit)
    if not required:
        cannot_ask(f"no workflow in {commit} runs on a branch push")
    runs = newest_runs(commit)
    for path in required:
        reason = problem(runs.get(path))
        if reason:
            failures.append(f"{path.removeprefix(WORKFLOWS + '/')} {reason}")
    if failures:
        for failure in failures:
            print(f"REFUSE: {failure}", file=sys.stderr)
        print(
            f"REFUSE: do not publish {commit}. A workflow that has not run: "
            "gh workflow run <file> --ref <branch at this commit>",
            file=sys.stderr,
        )
        sys.exit(1)
    print(f"OK: all {len(required)} branch workflows passed on {commit}.")


if __name__ == "__main__":
    main()
