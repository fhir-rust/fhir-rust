#!/usr/bin/env python3
"""Self-test for the archive checks, .deb builders, indexing, and GPG signing
in release-apt.py, which release-brew.py and release-winget.py share (F-205).
`gh` is stubbed: no network."""

import gzip
import hashlib
import io
import os
import pathlib
import runpy
import shutil
import stat
import subprocess
import tarfile
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
NAME = "fhir-1.2.3-linux-x86_64.tar.gz"
AXUM_NAME = "fhir-axum-1.2.3-linux-x86_64.tar.gz"
EXPECTED_KEY = "82BF111F447042D14B08AF68D2724C1A0E3153FD"

# Copies from $RELEASE for `release download`; `attestation verify` checks
# workflow and source ref, then exits $VERIFY.
STUB = """#!/bin/sh
case "$1 $2" in
  "release download")
    while [ $# -gt 0 ]; do
      case "$1" in --pattern) name=$2 ;; --dir) dir=$2 ;; esac
      shift
    done
    cp "$RELEASE/$name" "$dir/$name" ;;
  "attestation verify")
    case "$*" in *"$WANT_WORKFLOW"*) ;; *) exit 66 ;; esac
    case "$*" in *"$WANT_REF"*) exit "$VERIFY" ;; esac
    exit 65 ;;
  *) exit 64 ;;
esac
"""


def accepted(archive, sums, verify="0", *, package="fhir", name=NAME,
             want_workflow="fhir-rust/fhir-rust/.github/workflows/fhir-cli-release.yml",
             want_ref="--source-ref refs/tags/fhir-cli-v1.2.3"):
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)
        for d in ("bin", "release", "into"):
            (root / d).mkdir()
        gh = root / "bin/gh"
        gh.write_text(STUB)
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        (root / "release" / name).write_bytes(archive)
        (root / "release/SHA256SUMS").write_text(sums)
        before = dict(os.environ)
        os.environ.update(
            PATH=f"{root / 'bin'}:{before['PATH']}",
            RELEASE=str(root / "release"),
            VERIFY=verify,
            WANT_WORKFLOW=want_workflow,
            WANT_REF=want_ref,
        )
        try:
            apt["download"]("1.2.3", "linux-x86_64", root / "into", package=package)
            return True
        except Exception:
            return False
        finally:
            os.environ.clear()
            os.environ.update(before)


def make_axum_tarball(dest, *, include_cli=True, include_init=True, asset_count=18):
    with tarfile.open(dest, mode="w:gz") as tar:
        if include_cli:
            cli = b"#!/bin/sh\necho fhir_axum-cli\n"
            info = tarfile.TarInfo("fhir_axum-cli")
            info.size, info.mode = len(cli), 0o755
            tar.addfile(info, io.BytesIO(cli))
        if include_init:
            init = b"#!/bin/sh\necho fhir_axum-init\n"
            info = tarfile.TarInfo("fhir_axum-init")
            info.size, info.mode = len(init), 0o755
            tar.addfile(info, io.BytesIO(init))
        lic = b"Test License\n"
        info = tarfile.TarInfo("LICENSE.md")
        info.size, info.mode = len(lic), 0o644
        tar.addfile(info, io.BytesIO(lic))
        for i in range(asset_count):
            payload = gzip.compress(f'{{"n":{i}}}'.encode(), mtime=0)
            info = tarfile.TarInfo(f"assets/fhir-test-relmap-{i:02d}.json.gz")
            info.size, info.mode = len(payload), 0o644
            tar.addfile(info, io.BytesIO(payload))


def deb_members(path):
    blob, at = path.read_bytes(), 8
    out = {}
    while at < len(blob):
        name = blob[at:at + 16].decode().strip()
        size = int(blob[at + 48:at + 58])
        out[name] = blob[at + 60:at + 60 + size]
        at += 60 + size + size % 2
    return out


# Default signing key check.
if apt["DEFAULT_SIGNING_KEY"] != EXPECTED_KEY:
    raise SystemExit(f"FAIL: DEFAULT_SIGNING_KEY is {apt['DEFAULT_SIGNING_KEY']!r}, expected {EXPECTED_KEY!r}")
print(f"ok    DEFAULT_SIGNING_KEY is {EXPECTED_KEY}")

# CLI --version override validation.
parsed_override = apt["parse_args"](["--package", "fhir-axum", "--version", "0.7.1", "../apt"])
if parsed_override.version != "0.7.1" or parsed_override.packages != ["fhir-axum"]:
    raise SystemExit(f"FAIL: unexpected parse_args result: {parsed_override}")
try:
    apt["parse_args"](["--version", "0.7.1", "../apt"])
    raise SystemExit("FAIL: --version without --package should fail")
except SystemExit:
    pass
try:
    apt["parse_args"](["--package", "fhir", "--package", "fhir-axum", "--version", "0.7.1", "../apt"])
    raise SystemExit("FAIL: --version with multiple --package flags should fail")
except SystemExit:
    pass
try:
    apt["parse_args"](["--package", "fhir-axum", "--resign-only", "--version", "0.7.1", "../apt"])
    raise SystemExit("FAIL: --version with --resign-only should fail")
except SystemExit:
    pass
print("ok    parse_args validates --version with a single --package")

line = f"{hashlib.sha256(b'good').hexdigest()}  {NAME}\n"
axum_line = f"{hashlib.sha256(b'axum-good').hexdigest()}  {AXUM_NAME}\n"
for label, want, got in [
    ("a matching, attested archive is accepted", True, accepted(b"good", line)),
    ("an altered archive is refused", False, accepted(b"evil", line)),
    ("an archive with no attestation is refused", False, accepted(b"good", line, "1")),
    ("an archive SHA256SUMS does not name is refused", False, accepted(b"good", "")),
    ("an archive named twice is refused", False, accepted(b"good", line * 2)),
    ("a matching, attested fhir-axum archive is accepted", True, accepted(
        b"axum-good", axum_line, package="fhir-axum", name=AXUM_NAME,
        want_workflow="fhir-rust/fhir-rust/.github/workflows/fhir-axum-release.yml",
        want_ref="--source-ref refs/tags/fhir-axum-v1.2.3")),
    ("a fhir-axum archive signed by the wrong workflow is refused", False, accepted(
        b"axum-good", axum_line, package="fhir-axum", name=AXUM_NAME,
        want_workflow="fhir-rust/fhir-rust/.github/workflows/fhir-cli-release.yml",
        want_ref="--source-ref refs/tags/fhir-axum-v1.2.3")),
    ("a fhir-axum archive missing from SHA256SUMS is refused", False, accepted(
        b"axum-good", "", package="fhir-axum", name=AXUM_NAME,
        want_workflow="fhir-rust/fhir-rust/.github/workflows/fhir-axum-release.yml",
        want_ref="--source-ref refs/tags/fhir-axum-v1.2.3")),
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
if apt["built_from"]("9.9.9", tag_prefix="fhir-axum-v", dispatched={}) != [
    "--source-ref", "refs/tags/fhir-axum-v9.9.9"
]:
    raise SystemExit("FAIL: fhir-axum version is held to its tag")
print("ok    a version is held to its tag, or to one commit")

# fhir-axum tarball validation and .deb layout check.
with tempfile.TemporaryDirectory() as scratch:
    root = pathlib.Path(scratch)
    good_tar = root / "good.tar.gz"
    make_axum_tarball(good_tar)
    cli, init, assets, licence = apt["axum_archive_contents"](good_tar)
    if len(assets) != 18:
        raise SystemExit(f"FAIL: expected 18 assets, got {len(assets)}")

    for label, kwargs in [
        ("missing fhir_axum-cli", {"include_cli": False}),
        ("missing fhir_axum-init", {"include_init": False}),
        ("wrong asset count (17)", {"asset_count": 17}),
        ("wrong asset count (19)", {"asset_count": 19}),
    ]:
        bad_tar = root / "bad.tar.gz"
        make_axum_tarball(bad_tar, **kwargs)
        try:
            apt["axum_archive_contents"](bad_tar)
            raise SystemExit(f"FAIL: accepted fhir-axum tarball with {label}")
        except ValueError:
            print(f"ok    refused fhir-axum tarball with {label}")

    axum_deb_path = root / "fhir-axum_1.2.3-1_amd64.deb"
    axum_deb_path.write_bytes(apt["deb_axum"]("1.2.3", "amd64", cli, init, assets, licence))
    members = deb_members(axum_deb_path)
    with tarfile.open(fileobj=io.BytesIO(members["control.tar.gz"]), mode="r:gz") as tar:
        ctrl = tar.extractfile("./control").read().decode()
    if "Package: fhir-axum\n" not in ctrl or "Version: 1.2.3-1\n" not in ctrl or "Section: web\n" not in ctrl:
        raise SystemExit(f"FAIL: unexpected fhir-axum control file:\n{ctrl}")
    with tarfile.open(fileobj=io.BytesIO(members["data.tar.gz"]), mode="r:gz") as tar:
        names = {m.name for m in tar.getmembers() if m.isfile()}
    want_files = {
        "./usr/bin/fhir_axum-cli",
        "./usr/bin/fhir_axum-init",
        "./usr/share/doc/fhir-axum/copyright",
        *(f"./usr/share/fhir-axum/assets/fhir-test-relmap-{i:02d}.json.gz" for i in range(18)),
    }
    if names != want_files:
        raise SystemExit(f"FAIL: unexpected fhir-axum .deb files: {sorted(names ^ want_files)}")
    print("ok    fhir-axum .deb contains both binaries, copyright, and 18 assets")

    # Multi-package index check.
    repo = root / "apt-repo"
    (repo / "pool/main/f/fhir").mkdir(parents=True)
    (repo / "pool/main/f/fhir-axum").mkdir(parents=True)
    (repo / "pool/main/f/fhir/fhir_0.3.0-1_amd64.deb").write_bytes(
        apt["deb"]("0.3.0", "amd64", b"fhir-bin")
    )
    (repo / "pool/main/f/fhir-axum/fhir-axum_0.7.1-1_amd64.deb").write_bytes(
        apt["deb_axum"]("0.7.1", "amd64", cli, init, assets, licence)
    )
    apt["index"](repo)
    pkg_plain = (repo / "dists/stable/main/binary-amd64/Packages").read_bytes()
    pkg_gz = (repo / "dists/stable/main/binary-amd64/Packages.gz").read_bytes()
    if gzip.decompress(pkg_gz) != pkg_plain:
        raise SystemExit("FAIL: Packages.gz does not decompress to Packages")
    pkg_text = pkg_plain.decode()
    if "Package: fhir\n" not in pkg_text or "Package: fhir-axum\n" not in pkg_text:
        raise SystemExit(f"FAIL: Packages missing expected stanzas:\n{pkg_text}")
    release_text = (repo / "dists/stable/Release").read_text()
    for rel, blob in (
        ("main/binary-amd64/Packages", pkg_plain),
        ("main/binary-amd64/Packages.gz", pkg_gz),
    ):
        want_line = f" {hashlib.sha256(blob).hexdigest()} {len(blob)} {rel}"
        if want_line not in release_text:
            raise SystemExit(f"FAIL: Release missing checksum line: {want_line}")
    print("ok    multi-package index includes both fhir and fhir-axum with matching SHA256")

    # Ephemeral GPG sign & verify check (when gpg is available).
    if shutil.which("gpg"):
        gnupghome = root / "gnupg"
        gnupghome.mkdir(mode=0o700)
        before_env = dict(os.environ)
        os.environ["GNUPGHOME"] = str(gnupghome)
        try:
            subprocess.run([
                "gpg", "--batch", "--passphrase", "", "--quick-generate-key",
                "APT Self-Test <test@example.invalid>", "ed25519", "sign", "1d",
            ], check=True, capture_output=True)
            colons = subprocess.run(
                ["gpg", "--batch", "--with-colons", "--list-secret-keys"],
                check=True, capture_output=True, text=True,
            ).stdout
            fpr = next(
                line.split(":")[9] for line in colons.splitlines() if line.startswith("fpr:")
            )
            apt["sign"](repo, fpr)
            exported = subprocess.run(
                ["gpg", "--batch", "--show-keys", "--with-colons", str(repo / "fhir.asc")],
                check=True, capture_output=True, text=True,
            ).stdout
            if fpr not in exported:
                raise SystemExit("FAIL: fhir.asc does not match ephemeral signing key")
            subprocess.run(
                ["gpg", "--batch", "--verify", str(repo / "dists/stable/InRelease")],
                check=True, capture_output=True,
            )
            subprocess.run(
                ["gpg", "--batch", "--verify",
                 str(repo / "dists/stable/Release.gpg"),
                 str(repo / "dists/stable/Release")],
                check=True, capture_output=True,
            )
            print("ok    gpg sign produces verifiable InRelease, Release.gpg, and fhir.asc")
        finally:
            os.environ.clear()
            os.environ.update(before_env)
    else:
        print("skip  gpg not installed")

winget = runpy.run_path(str(pathlib.Path(__file__).with_name("release-winget.py")))
installer = winget["manifests"]("1.2.3", {"windows-x86_64": "ab" * 32, "windows-arm64": "cd" * 32})[
    "fhir-rust.fhir.installer.yaml"]
for cpu, platform, digest in (("x64", "windows-x86_64", "AB" * 32), ("arm64", "windows-arm64", "CD" * 32)):
    entry = (f"- Architecture: {cpu}\n  InstallerUrl: https://github.com/fhir-rust/fhir-rust/releases/"
             f"download/fhir-cli-v1.2.3/fhir-1.2.3-{platform}.zip\n  InstallerSha256: {digest}\n")
    if entry not in installer:
        raise SystemExit(f"FAIL: the winget manifest names the {cpu} zip and its checksum")
    print(f"ok    the winget manifest names the {cpu} zip and its checksum")

import xml.etree.ElementTree as ET
choco = runpy.run_path(str(pathlib.Path(__file__).with_name("release-choco.py")))
choco_files = choco["package_files"]("1.2.3", {"windows-x86_64": "ab" * 32, "windows-arm64": "cd" * 32})
nuspec_root = ET.fromstring(choco_files["fhir.nuspec"])
ns = {"n": "http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd"}
if nuspec_root.findtext("n:metadata/n:id", namespaces=ns) != "fhir":
    raise SystemExit("FAIL: choco nuspec id is not fhir")
if nuspec_root.findtext("n:metadata/n:version", namespaces=ns) != "1.2.3":
    raise SystemExit("FAIL: choco nuspec version is not 1.2.3")
install_ps1 = choco_files["tools/chocolateyinstall.ps1"]
for platform, digest in (("windows-x86_64", "ab" * 32), ("windows-arm64", "cd" * 32)):
    url = f"https://github.com/fhir-rust/fhir-rust/releases/download/fhir-cli-v1.2.3/fhir-1.2.3-{platform}.zip"
    if url not in install_ps1 or digest not in install_ps1:
        raise SystemExit(f"FAIL: choco install script missing {platform} url or checksum")
    print(f"ok    the choco package names the {platform} zip and its checksum")
# Chocolatey can be an emulated x64 process on Arm64 Windows, so what the
# process says about its architecture is not the machine's (audit 2026-12-31,
# finding 6).
if (r"HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment" not in install_ps1
        or "$env:PROCESSOR_ARCHITECTURE" in install_ps1
        or "RuntimeInformation" in install_ps1):
    raise SystemExit("FAIL: choco install script must read the machine architecture from the registry")
print("ok    the choco package asks the registry for the machine architecture")
if "tools/VERIFICATION.txt" not in choco_files or "tools/LICENSE.txt" not in choco_files:
    raise SystemExit("FAIL: choco package missing VERIFICATION.txt or LICENSE.txt")
print("ok    the choco nuspec XML, VERIFICATION.txt, and LICENSE.txt are valid")

import struct
import sys
pe = pathlib.Path(__file__).with_name("check-pe-machine.py")
with tempfile.TemporaryDirectory() as scratch:
    exe = pathlib.Path(scratch) / "fhir.exe"
    for label, content, arch, want in [
        ("an Arm64 program on Arm64", 0xAA64, "ARM64", True),
        ("an x64 program on x64", 0x8664, "X64", True),
        ("an x64 program on Arm64", 0x8664, "ARM64", False),
        ("a file that is not a program", None, "X64", False),
    ]:
        header = b"MZ" + b"\0" * 58 + struct.pack("<I", 64)
        exe.write_bytes(b"text" if content is None else header + b"PE\0\0" + struct.pack("<H", content))
        done = subprocess.run([sys.executable, str(pe), str(exe), arch], capture_output=True)
        if (done.returncode == 0) != want:
            raise SystemExit(f"FAIL: check-pe-machine.py on {label}: {done.stderr!r}")
        print(f"ok    check-pe-machine.py on {label}")

import json
scoop = runpy.run_path(str(pathlib.Path(__file__).with_name("release-scoop.py")))
scoop_manifest = json.loads(
    scoop["manifest"]("1.2.3", {"windows-x86_64": "ab" * 32, "windows-arm64": "cd" * 32})
)
if scoop_manifest["version"] != "1.2.3" or scoop_manifest["bin"] != "fhir.exe":
    raise SystemExit("FAIL: scoop manifest version or bin mismatch")
for arch, platform, digest in (("64bit", "windows-x86_64", "ab" * 32), ("arm64", "windows-arm64", "cd" * 32)):
    entry = scoop_manifest["architecture"][arch]
    expected_url = f"https://github.com/fhir-rust/fhir-rust/releases/download/fhir-cli-v1.2.3/fhir-1.2.3-{platform}.zip"
    if entry["url"] != expected_url or entry["hash"] != digest:
        raise SystemExit(f"FAIL: scoop manifest {arch} url or hash mismatch")
    print(f"ok    the scoop manifest names the {arch} zip and its checksum")
