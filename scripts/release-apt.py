#!/usr/bin/env python3
"""Publish the `fhir` command to the apt repository fhir-rust/apt.

    scripts/release-apt.py ../apt            # version of fhir/fhir-cli/Cargo.toml
    cd ../apt && git add -A && git commit && git push

Downloads the static Linux binaries that .github/workflows/fhir-cli-release.yml
attached to the GitHub release fhir-cli-v<version> (static, so the packages
depend on nothing), checks each against SHA256SUMS and its build attestation,
writes the .deb files, rebuilds the package index and signs it. Needs gh, gpg
and Python 3.

The signing key is the gpg secret key named by APT_SIGNING_KEY. It lives only
on the publishing machine; users trust its public half, fhir.asc. Losing it
means every user has to install a new one, so back it up.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import email.utils
import gzip
import hashlib
import io
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO = "fhir-rust/fhir-rust"
# Versions built by dispatch rather than by their tag, each with the one commit
# whose workflow built it. 0.2.2: the workflow at the tag ran out of memory on
# linux-arm64; this commit, on main, differs from the tag in that workflow only.
DISPATCHED = {"0.2.2": "1a2c2b3d4fdcd5aaf6637648ef5caf8da1b2b4c0"}
PLATFORMS = {"amd64": "linux-x86_64", "arm64": "linux-arm64"}


def crate_version():
    manifest = (ROOT / "fhir/fhir-cli/Cargo.toml").read_text()
    return re.search(r'^version = "(.*)"', manifest, re.M).group(1)


def fetch(version, name, into):
    subprocess.run(["gh", "release", "download", f"fhir-cli-v{version}", "--repo", REPO,
                    "--pattern", name, "--dir", str(into)], check=True)
    return pathlib.Path(into) / name


def recorded_checksum(sums, name):
    """The digest SHA256SUMS records for one file. Exactly one line must name it."""
    found = [line.split()[0] for line in sums.splitlines()
             if line.split()[1:] == [name]]
    if len(found) != 1:
        raise ValueError(f"SHA256SUMS names {name} {len(found)} times")
    return found[0]


def check(archive, sums):
    """Refuse an archive whose digest is not the recorded one."""
    actual = hashlib.sha256(archive.read_bytes()).hexdigest()
    if actual != recorded_checksum(sums, archive.name):
        raise ValueError(f"{archive.name} does not match SHA256SUMS")


def built_from(version):
    """What the attestation must name: the version's tag, or its one commit."""
    if version in DISPATCHED:
        return ["--source-ref", "refs/heads/main", "--source-digest", DISPATCHED[version]]
    return ["--source-ref", f"refs/tags/fhir-cli-v{version}"]


def download(version, platform, into):
    """The released archive for one platform, checked before it is used.

    The checksum catches a damaged file. The attestation catches a replaced
    one: it was signed by the release workflow, not by whoever can edit the
    release (F-205).
    """
    kind = "zip" if platform.startswith("windows-") else "tar.gz"
    archive = fetch(version, f"fhir-{version}-{platform}.{kind}", into)
    sums = pathlib.Path(into) / "SHA256SUMS"
    if not sums.exists():
        fetch(version, "SHA256SUMS", into)
    check(archive, sums.read_text())
    subprocess.run(["gh", "attestation", "verify", str(archive), "--repo", REPO,
                    "--signer-workflow", f"{REPO}/.github/workflows/fhir-cli-release.yml",
                    *built_from(version)], check=True)
    return archive


def program_in(archive):
    with tarfile.open(archive, mode="r:gz") as tar:
        return tar.extractfile("fhir").read()


def tar_gz(entries):
    """entries: (path, bytes or None for a directory, mode)."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for path, data, mode in entries:
            info = tarfile.TarInfo("./" + path)
            info.mode, info.uname, info.gname = mode, "root", "root"
            if data is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), mtime=0)


def ar(members):
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        header = f"{name:<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n"
        out += header.encode("ascii") + data + (b"\n" if len(data) % 2 else b"")
    return bytes(out)


def control(version, arch, installed_bytes):
    return f"""Package: fhir
Version: {version}-1
Architecture: {arch}
Maintainer: Joel Parker Henderson <joel@joelparkerhenderson.com>
Installed-Size: {(installed_bytes + 1023) // 1024}
Section: utils
Priority: optional
Homepage: https://github.com/fhir-rust/fhir-rust
Description: command-line tool for fake FHIR data
 Generates seeded, reproducible, fake (random) FHIR resources and message
 Bundles that pass structural validation. Not clinically plausible records.
 .
 HL7 and FHIR are the registered trademarks of Health Level Seven
 International and their use does not constitute an endorsement by HL7.
"""


def deb(version, arch, program):
    licence = (ROOT / "fhir/fhir-cli/LICENSE.md").read_bytes()
    text = control(version, arch, len(program) + len(licence))
    data = [(d, None, 0o755) for d in
            ("usr/", "usr/bin/", "usr/share/", "usr/share/doc/", "usr/share/doc/fhir/")]
    data += [("usr/bin/fhir", program, 0o755),
             ("usr/share/doc/fhir/copyright", licence, 0o644)]
    return ar([
        ("debian-binary", b"2.0\n"),
        ("control.tar.gz", tar_gz([("control", text.encode(), 0o644)])),
        ("data.tar.gz", tar_gz(data)),
    ])


def control_of(path):
    """The control paragraph of a .deb this script wrote."""
    blob, at = path.read_bytes(), 8
    while at < len(blob):
        name, size = blob[at:at + 16].decode().strip(), int(blob[at + 48:at + 58])
        body = blob[at + 60:at + 60 + size]
        if name == "control.tar.gz":
            with tarfile.open(fileobj=io.BytesIO(body), mode="r:gz") as tar:
                return tar.extractfile("./control").read().decode()
        at += 60 + size + size % 2
    raise ValueError(f"{path}: no control.tar.gz")


def index(repo):
    """Rebuild Packages and Release from everything in pool/."""
    dist = repo / "dists/stable"
    listed = []
    for arch in PLATFORMS:
        paragraphs = []
        for path in sorted(repo.glob(f"pool/main/f/fhir/*_{arch}.deb")):
            blob = path.read_bytes()
            paragraphs.append(
                control_of(path)
                + f"Filename: {path.relative_to(repo).as_posix()}\n"
                + f"Size: {len(blob)}\nSHA256: {hashlib.sha256(blob).hexdigest()}\n"
            )
        packages = "\n".join(paragraphs).encode()
        directory = dist / f"main/binary-{arch}"
        directory.mkdir(parents=True, exist_ok=True)
        for name, content in (("Packages", packages),
                              ("Packages.gz", gzip.compress(packages, mtime=0))):
            (directory / name).write_bytes(content)
            listed.append((f"main/binary-{arch}/{name}", content))
    release = (
        "Origin: fhir-rust\nLabel: fhir\nSuite: stable\nCodename: stable\n"
        f"Date: {email.utils.formatdate(usegmt=True)}\n"
        f"Architectures: {' '.join(PLATFORMS)}\nComponents: main\nSHA256:\n"
    )
    for name, content in listed:
        release += f" {hashlib.sha256(content).hexdigest()} {len(content)} {name}\n"
    (dist / "Release").write_text(release)


def sign(repo, key):
    release = repo / "dists/stable/Release"
    gpg = ["gpg", "--batch", "--yes", "--local-user", key]
    subprocess.run(gpg + ["--clearsign", "-o", str(release.with_name("InRelease")),
                          str(release)], check=True)
    subprocess.run(gpg + ["--armor", "--detach-sign", "-o",
                          str(release.with_name("Release.gpg")), str(release)], check=True)
    public = subprocess.run(["gpg", "--armor", "--export", key],
                            check=True, capture_output=True).stdout
    (repo / "fhir.asc").write_bytes(public)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: release-apt.py <checkout of fhir-rust/apt>")
    repo = pathlib.Path(sys.argv[1]).resolve()
    key = os.environ.get("APT_SIGNING_KEY", "fhir-rust apt repository")
    # Fail before downloading anything.
    subprocess.run(["gpg", "--list-secret-keys", key], check=True, capture_output=True)

    version = crate_version()
    pool = repo / "pool/main/f/fhir"
    pool.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as scratch:
        for arch, platform in PLATFORMS.items():
            path = pool / f"fhir_{version}-1_{arch}.deb"
            if path.exists():
                # apt clients cache by name: a published file never changes.
                print(f"{path.name} already published; keeping it")
                continue
            program = program_in(download(version, platform, scratch))
            path.write_bytes(deb(version, arch, program))
    index(repo)
    sign(repo, key)
    (repo / ".nojekyll").touch()
    print(f"apt repository updated in {repo}")


if __name__ == "__main__":
    main()
