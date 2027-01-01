#!/usr/bin/env python3
"""Does each binary release tag have its GitHub release, with checksums?

    scripts/check-release-assets.py                     # newest tag of each
    scripts/check-release-assets.py fhir-axum-v0.8.0    # these tags

Run it after pushing a `fhir-cli-v*` or `fhir-axum-v*` tag and waiting for the
release workflows (agents/release.md §6). A tag whose push started no workflow
looks exactly like a release until somebody asks for the binaries (audit
2026-12-31, finding 4). Asks GitHub through `gh`.

Exit status: 0 every tag has a published release with a SHA256SUMS asset, 1
one does not, 2 the question could not be asked. CI_GREEN_REPO overrides the
repository (default fhir-rust/fhir-rust).

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPOSITORY = os.environ.get("CI_GREEN_REPO", "fhir-rust/fhir-rust")
# The tag families that release.yml and the *-release.yml workflows run on.
FAMILIES = ("fhir-cli-v", "fhir-axum-v")


def cannot_ask(message):
    print(f"check-release-assets: {message}", file=sys.stderr)
    sys.exit(2)


def newest_tags():
    try:
        tags = subprocess.run(
            ["git", "tag", "--list"], cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout.split()
    except (OSError, subprocess.CalledProcessError) as error:
        cannot_ask(f"git tag failed: {error}")
    newest = []
    for family in FAMILIES:
        versions = {}
        for tag in tags:
            found = re.fullmatch(re.escape(family) + r"(\d+)\.(\d+)\.(\d+)", tag)
            if found:
                versions[tuple(map(int, found.groups()))] = tag
        if not versions:
            cannot_ask(f"no {family}* tag here; run `git fetch --tags` or name the tags")
        newest.append(versions[max(versions)])
    return newest


def problem(tag):
    """Why the tag does not count as released, or None."""
    try:
        done = subprocess.run(
            ["gh", "release", "view", tag, "--repo", REPOSITORY, "--json", "assets,isDraft"],
            capture_output=True, text=True,
        )
    except OSError as error:
        cannot_ask(f"gh failed: {error}")
    if done.returncode != 0:
        if "release not found" in done.stderr:
            return "has no GitHub release"
        cannot_ask(f"gh release view {tag}: {done.stderr.strip()}")
    try:
        release = json.loads(done.stdout)
        names = {asset["name"] for asset in release["assets"]}
        draft = release["isDraft"]
    except (ValueError, KeyError, TypeError):
        cannot_ask(f"unexpected answer for {tag}: {done.stdout[:200]}")
    if draft:
        return "has only a draft release"
    if "SHA256SUMS" not in names:
        return "has a release without SHA256SUMS"
    return None


def main():
    if any(a.startswith("-") for a in sys.argv[1:]):
        print("usage: check-release-assets.py [tag...]", file=sys.stderr)
        sys.exit(2)
    tags = sys.argv[1:] or newest_tags()
    failed = False
    for tag in tags:
        reason = problem(tag)
        if reason:
            failed = True
            print(f"FAIL: {tag} {reason}", file=sys.stderr)
        else:
            print(f"OK: {tag} has a release with SHA256SUMS.")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
