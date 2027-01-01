#!/usr/bin/env python3
"""Self-test for scripts/check-release-assets.py. No network: `gh` is stubbed.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

SCRIPT = pathlib.Path(__file__).resolve().with_name("check-release-assets.py")

# The stub answers by tag: what `gh release view <tag>` prints.
STUB = """#!/bin/sh
case "$3" in
  *-v0.10.0) echo '{"isDraft":false,"assets":[{"name":"SHA256SUMS"},{"name":"a.zip"}]}' ;;
  *-v0.9.0) echo '{"isDraft":false,"assets":[{"name":"a.zip"}]}' ;;
  *-v0.8.0) echo '{"isDraft":true,"assets":[{"name":"SHA256SUMS"}]}' ;;
  *-v0.1.0) echo 'HTTP 502' >&2; exit 1 ;;
  *) echo 'release not found' >&2; exit 1 ;;
esac
"""


def main():
    failures = []
    with tempfile.TemporaryDirectory() as scratch:
        scratch = pathlib.Path(scratch)
        repo = scratch / "repo"
        (repo / "scripts").mkdir(parents=True)
        shutil.copy(SCRIPT, repo / "scripts")
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")

        def git(*args):
            subprocess.run(
                ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
                cwd=repo, env=env, check=True, capture_output=True,
            )

        git("init", "-q")
        git("add", ".")
        git("commit", "-q", "-m", "one")
        bin_dir = scratch / "bin"
        bin_dir.mkdir()
        (bin_dir / "gh").write_text(STUB)
        (bin_dir / "gh").chmod(0o755)
        env["PATH"] = f"{bin_dir}{os.pathsep}{env['PATH']}"

        def expect(label, args, status, needle):
            done = subprocess.run(
                [sys.executable, str(repo / "scripts/check-release-assets.py"), *args],
                cwd=repo, env=env, capture_output=True, text=True,
            )
            said = done.stdout + done.stderr
            if done.returncode != status or needle not in said:
                failures.append(f"{label}: exit {done.returncode}, wanted {status} and {needle!r}\n{said}")
            else:
                print(f"ok   {label}")

        expect("released", ["fhir-cli-v0.10.0"], 0, "OK: fhir-cli-v0.10.0")
        expect("tag with no release", ["fhir-axum-v0.7.2"], 1, "has no GitHub release")
        expect("release without checksums", ["fhir-cli-v0.9.0"], 1, "without SHA256SUMS")
        expect("draft release", ["fhir-cli-v0.8.0"], 1, "only a draft")
        expect("one bad tag fails the lot",
               ["fhir-cli-v0.10.0", "fhir-axum-v0.7.2"], 1, "fhir-axum-v0.7.2")
        expect("GitHub cannot be asked", ["fhir-cli-v0.1.0"], 2, "HTTP 502")
        expect("no tags to check", [], 2, "no fhir-cli-v* tag")

        # Newest by version, not by name: 0.10.0 is newer than 0.9.0.
        for tag in ("fhir-cli-v0.9.0", "fhir-cli-v0.10.0", "fhir-axum-v0.10.0", "fhir-axum-v0.9.0"):
            git("tag", tag)
        expect("newest tags by default", [], 0, "OK: fhir-axum-v0.10.0")
        git("tag", "fhir-axum-v0.11.0")
        expect("newest tag not released", [], 1, "fhir-axum-v0.11.0 has no GitHub release")

    if failures:
        print("\n".join(f"FAIL {f}" for f in failures), file=sys.stderr)
        sys.exit(1)
    print("OK: check-release-assets.py finds each missing release.")


if __name__ == "__main__":
    main()
