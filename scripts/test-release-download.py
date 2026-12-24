#!/usr/bin/env python3
"""Self-test for the archive checks in release-apt.py, which release-brew.py
shares (F-205). `gh` is stubbed: no network."""

import hashlib
import os
import pathlib
import runpy
import stat
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
NAME = "fhir-1.2.3-linux-x86_64.tar.gz"

# Copies from $RELEASE for `release download`; `attestation verify` exits $VERIFY.
STUB = """#!/bin/sh
case "$1 $2" in
  "release download")
    while [ $# -gt 0 ]; do
      case "$1" in --pattern) name=$2 ;; --dir) dir=$2 ;; esac
      shift
    done
    cp "$RELEASE/$name" "$dir/$name" ;;
  "attestation verify")
    case "$*" in *"--source-ref refs/tags/fhir-cli-v1.2.3"*) exit "$VERIFY" ;; esac
    exit 65 ;;
  *) exit 64 ;;
esac
"""


def accepted(archive, sums, verify="0"):
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)
        for name in ("bin", "release", "into"):
            (root / name).mkdir()
        gh = root / "bin/gh"
        gh.write_text(STUB)
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        (root / "release" / NAME).write_bytes(archive)
        (root / "release/SHA256SUMS").write_text(sums)
        before = dict(os.environ)
        os.environ.update(PATH=f"{root / 'bin'}:{before['PATH']}",
                          RELEASE=str(root / "release"), VERIFY=verify)
        try:
            apt["download"]("1.2.3", "linux-x86_64", root / "into")
            return True
        except Exception:
            return False
        finally:
            os.environ.clear()
            os.environ.update(before)


line = f"{hashlib.sha256(b'good').hexdigest()}  {NAME}\n"
for label, want, got in [
    ("a matching, attested archive is accepted", True, accepted(b"good", line)),
    ("an altered archive is refused", False, accepted(b"evil", line)),
    ("an archive with no attestation is refused", False, accepted(b"good", line, "1")),
    ("an archive SHA256SUMS does not name is refused", False, accepted(b"good", "")),
    ("an archive named twice is refused", False, accepted(b"good", line * 2)),
]:
    if want != got:
        raise SystemExit(f"FAIL: {label}")
    print(f"ok    {label}")

# A version is held to its tag, unless it is pinned to one commit in full.
if apt["built_from"]("9.9.9") != ["--source-ref", "refs/tags/fhir-cli-v9.9.9"]:
    raise SystemExit("FAIL: a version is held to its tag")
for version, commit in apt["DISPATCHED"].items():
    if len(commit) != 40 or apt["built_from"](version)[-2:] != ["--source-digest", commit]:
        raise SystemExit(f"FAIL: {version} is held to one commit")
print("ok    a version is held to its tag, or to one commit")

winget = runpy.run_path(str(pathlib.Path(__file__).with_name("release-winget.py")))
installer = winget["manifests"]("1.2.3", {"windows-x86_64": "ab" * 32, "windows-arm64": "cd" * 32})[
    "fhir-rust.fhir.installer.yaml"]
for cpu, platform, digest in (("x64", "windows-x86_64", "AB" * 32), ("arm64", "windows-arm64", "CD" * 32)):
    entry = (f"- Architecture: {cpu}\n  InstallerUrl: https://github.com/fhir-rust/fhir-rust/releases/"
             f"download/fhir-cli-v1.2.3/fhir-1.2.3-{platform}.zip\n  InstallerSha256: {digest}\n")
    if entry not in installer:
        raise SystemExit(f"FAIL: the winget manifest names the {cpu} zip and its checksum")
    print(f"ok    the winget manifest names the {cpu} zip and its checksum")
