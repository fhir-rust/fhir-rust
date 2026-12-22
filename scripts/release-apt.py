#!/usr/bin/env python3
"""Publish the `fhir` command to the apt repository fhir-rust/apt.

    scripts/release-apt.py ../apt            # version of fhir/fhir-cli/Cargo.toml
    cd ../apt && git add -A && git commit && git push

Cross-compiles the published fhir-cli crate to static Linux binaries (so the
packages depend on nothing), writes the .deb files, rebuilds the package index
and signs it. Runs on macOS or Linux: needs rustup, cargo, gpg and Python 3.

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
TARGETS = {"amd64": "x86_64-unknown-linux-musl", "arm64": "aarch64-unknown-linux-musl"}


def crate_version():
    manifest = (ROOT / "fhir/fhir-cli/Cargo.toml").read_text()
    return re.search(r'^version = "(.*)"', manifest, re.M).group(1)


def build(version, target, out):
    env = dict(os.environ)
    if "linux" in target:  # macOS targets link with the platform's own linker
        env["CARGO_TARGET_" + target.upper().replace("-", "_") + "_LINKER"] = "rust-lld"
    env["CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE"] = "allow"
    env["CARGO_TARGET_DIR"] = str(ROOT / "target/apt-build")
    # Without symbols the binary is a fraction of the size.
    env["CARGO_PROFILE_RELEASE_STRIP"] = "symbols"
    subprocess.run(["rustup", "target", "add", target], check=True, cwd=ROOT)
    subprocess.run(
        ["cargo", "install", "fhir-cli", "--version", version, "--locked",
         "--target", target, "--root", str(out)],
        check=True, cwd=ROOT, env=env,
    )
    return out / "bin/fhir"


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


def deb(version, arch, binary):
    program = binary.read_bytes()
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
    for arch in TARGETS:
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
        f"Architectures: {' '.join(TARGETS)}\nComponents: main\nSHA256:\n"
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
    # Fail before an hour of compiling, not after.
    subprocess.run(["gpg", "--list-secret-keys", key], check=True, capture_output=True)

    version = crate_version()
    pool = repo / "pool/main/f/fhir"
    pool.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as scratch:
        for arch, target in TARGETS.items():
            path = pool / f"fhir_{version}-1_{arch}.deb"
            if path.exists():
                # apt clients cache by name: a published file never changes.
                print(f"{path.name} already published; keeping it")
                continue
            binary = build(version, target, pathlib.Path(scratch) / arch)
            path.write_bytes(deb(version, arch, binary))
    index(repo)
    sign(repo, key)
    (repo / ".nojekyll").touch()
    print(f"apt repository updated in {repo}")


if __name__ == "__main__":
    main()
