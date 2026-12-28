#!/usr/bin/env python3
"""Publish `fhir` and `fhir-axum` to the apt repository fhir-rust/apt.

    scripts/release-apt.py ../apt                      # both packages
    scripts/release-apt.py --package fhir-axum ../apt  # one package
    scripts/release-apt.py --resign-only ../apt        # re-index and re-sign pool/
    cd ../apt && git add -A && git commit && git push

Downloads the static Linux binaries that .github/workflows/fhir-cli-release.yml
and .github/workflows/fhir-axum-release.yml attached to the GitHub releases
fhir-cli-v<version> and fhir-axum-v<version> (static, so the packages depend on
nothing), checks each against SHA256SUMS and its build attestation, writes the
.deb files, rebuilds the package index and signs it. Needs gh, gpg and Python 3.

The signing key is the gpg secret key named by APT_SIGNING_KEY (defaulting to
82BF111F447042D14B08AF68D2724C1A0E3153FD). It lives only on the publishing
machine; users trust its public half, fhir.asc. Losing it means every user has
to install a new one, so back it up.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import argparse
import email.utils
import gzip
import hashlib
import io
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO = "fhir-rust/fhir-rust"
DEFAULT_SIGNING_KEY = "82BF111F447042D14B08AF68D2724C1A0E3153FD"
# Versions built by dispatch rather than by their tag, each with the one commit
# whose workflow built it. 0.2.2: the workflow at the tag ran out of memory on
# linux-arm64; this commit, on main, differs from the tag in that workflow only.
DISPATCHED = {"0.2.2": "1a2c2b3d4fdcd5aaf6637648ef5caf8da1b2b4c0"}
# Dispatched builds of fhir-axum, pinned to their exact commit digest.
AXUM_DISPATCHED = {}
PLATFORMS = {"amd64": "linux-x86_64", "arm64": "linux-arm64"}
AXUM_ASSET_COUNT = 18

PACKAGES = {
    "fhir": {
        "manifest": "fhir/fhir-cli/Cargo.toml",
        "archive_prefix": "fhir",
        "tag_prefix": "fhir-cli-v",
        "workflow": ".github/workflows/fhir-cli-release.yml",
        "dispatched": DISPATCHED,
        "pool_dir": "pool/main/f/fhir",
    },
    "fhir-axum": {
        "manifest": "fhir-axum/Cargo.toml",
        "archive_prefix": "fhir-axum",
        "tag_prefix": "fhir-axum-v",
        "workflow": ".github/workflows/fhir-axum-release.yml",
        "dispatched": AXUM_DISPATCHED,
        "pool_dir": "pool/main/f/fhir-axum",
    },
}


def package_spec(package):
    try:
        return PACKAGES[package]
    except KeyError as err:
        raise ValueError(f"unknown package: {package}") from err


def crate_version(package="fhir"):
    spec = package_spec(package)
    manifest = (ROOT / spec["manifest"]).read_text()
    return re.search(r'^version = "(.*)"', manifest, re.M).group(1)


def fetch(version, name, into, *, tag_prefix="fhir-cli-v"):
    subprocess.run(["gh", "release", "download", f"{tag_prefix}{version}", "--repo", REPO,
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


def built_from(version, *, tag_prefix="fhir-cli-v", dispatched=None):
    """What the attestation must name: the version's tag, or its one commit."""
    if dispatched is None and tag_prefix == "fhir-cli-v":
        dispatched = DISPATCHED
    if dispatched and version in dispatched:
        return ["--source-ref", "refs/heads/main", "--source-digest", dispatched[version]]
    return ["--source-ref", f"refs/tags/{tag_prefix}{version}"]


def download(version, platform, into, *, package="fhir"):
    """The released archive for one platform, checked before it is used.

    The checksum catches a damaged file. The attestation catches a replaced
    one: it was signed by the release workflow, not by whoever can edit the
    release (F-205).
    """
    spec = package_spec(package)
    kind = "zip" if platform.startswith("windows-") else "tar.gz"
    into = pathlib.Path(into)
    into.mkdir(parents=True, exist_ok=True)
    archive = fetch(version, f"{spec['archive_prefix']}-{version}-{platform}.{kind}",
                    into, tag_prefix=spec["tag_prefix"])
    sums = into / "SHA256SUMS"
    if not sums.exists():
        fetch(version, "SHA256SUMS", into, tag_prefix=spec["tag_prefix"])
    check(archive, sums.read_text())
    subprocess.run(["gh", "attestation", "verify", str(archive), "--repo", REPO,
                    "--signer-workflow", f"{REPO}/{spec['workflow']}",
                    *built_from(version, tag_prefix=spec["tag_prefix"],
                                dispatched=spec["dispatched"])], check=True)
    return archive


def program_in(archive):
    with tarfile.open(archive, mode="r:gz") as tar:
        return tar.extractfile("fhir").read()


def _normalize_tar_path(name):
    norm = pathlib.PurePosixPath(name)
    while norm.parts and norm.parts[0] == ".":
        norm = pathlib.PurePosixPath(*norm.parts[1:])
    if norm.is_absolute() or ".." in norm.parts:
        raise ValueError(f"unsafe path in archive: {name}")
    return norm.as_posix()


def axum_archive_contents(archive):
    """Extract binaries, LICENSE.md, and all 18 relmap assets from a fhir-axum archive."""
    cli = None
    init = None
    licence = None
    assets = {}
    with tarfile.open(archive, mode="r:gz") as tar:
        for member in tar.getmembers():
            if not member.isfile():
                continue
            rel = _normalize_tar_path(member.name)
            data = tar.extractfile(member).read()
            if rel == "fhir_axum-cli":
                cli = data
            elif rel == "fhir_axum-init":
                init = data
            elif rel == "LICENSE.md":
                licence = data
            elif rel.startswith("assets/"):
                asset_name = rel[len("assets/"):]
                if "/" in asset_name or not asset_name.endswith(".json.gz"):
                    raise ValueError(f"unexpected asset entry in archive: {rel}")
                assets[asset_name] = data
    if not cli:
        raise ValueError(f"{archive}: missing or empty fhir_axum-cli")
    if not init:
        raise ValueError(f"{archive}: missing or empty fhir_axum-init")
    if len(assets) != AXUM_ASSET_COUNT:
        raise ValueError(
            f"{archive}: expected {AXUM_ASSET_COUNT} relmap assets in assets/, found {len(assets)}"
        )
    if licence is None:
        licence = (ROOT / "fhir-axum/LICENSE.md").read_bytes()
    return cli, init, assets, licence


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


def control_axum(version, arch, installed_bytes):
    return f"""Package: fhir-axum
Version: {version}-1
Architecture: {arch}
Maintainer: Joel Parker Henderson <joel@joelparkerhenderson.com>
Installed-Size: {(installed_bytes + 1023) // 1024}
Section: web
Priority: optional
Homepage: https://github.com/fhir-rust/fhir-rust
Description: FHIR RESTful API server and schema initializer
 Statically linked fhir_axum-cli and fhir_axum-init binaries with bundled
 relational map assets for SQLite, PostgreSQL, MySQL, MariaDB, SQL Server,
 and Oracle in /usr/share/fhir-axum/assets. Oracle backend requires a glibc
 build with Oracle Instant Client rather than this static musl package.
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


def deb_axum(version, arch, cli, init, assets, licence=None):
    if not cli or not init:
        raise ValueError("fhir_axum-cli and fhir_axum-init must be non-empty")
    if len(assets) != AXUM_ASSET_COUNT:
        raise ValueError(f"expected {AXUM_ASSET_COUNT} relmap assets, got {len(assets)}")
    for name in assets:
        if "/" in name or ".." in name or not name.endswith(".json.gz"):
            raise ValueError(f"invalid asset filename: {name}")
    if licence is None:
        licence = (ROOT / "fhir-axum/LICENSE.md").read_bytes()
    installed_bytes = len(cli) + len(init) + len(licence) + sum(len(v) for v in assets.values())
    text = control_axum(version, arch, installed_bytes)
    data = [(d, None, 0o755) for d in (
        "usr/",
        "usr/bin/",
        "usr/share/",
        "usr/share/fhir-axum/",
        "usr/share/fhir-axum/assets/",
        "usr/share/doc/",
        "usr/share/doc/fhir-axum/",
    )]
    data += [
        ("usr/bin/fhir_axum-cli", cli, 0o755),
        ("usr/bin/fhir_axum-init", init, 0o755),
    ]
    for name in sorted(assets):
        data.append((f"usr/share/fhir-axum/assets/{name}", assets[name], 0o644))
    data.append(("usr/share/doc/fhir-axum/copyright", licence, 0o644))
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


def index(repo, dist_dir=None):
    """Rebuild Packages and Release from everything in pool/."""
    dist = pathlib.Path(dist_dir) if dist_dir is not None else repo / "dists/stable"
    listed = []
    for arch in PLATFORMS:
        paragraphs = []
        for path in sorted(repo.glob(f"pool/main/*/*/*_{arch}.deb")):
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


def _atomic_copy(src, dst):
    dst = pathlib.Path(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(dst.parent), prefix=f".{dst.name}.")
    os.close(fd)
    tmp_path = pathlib.Path(tmp_name)
    try:
        shutil.copy2(src, tmp_path)
        os.replace(tmp_path, dst)
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


def _gpg_cmd_and_env(key):
    gpg = ["gpg", "--yes", "--local-user", key]
    env = dict(os.environ)
    if sys.stdin.isatty():
        env["GPG_TTY"] = os.ttyname(sys.stdin.fileno())
    else:
        gpg.insert(1, "--batch")
    return gpg, env


def sign(repo, key, dist_dir=None):
    dist = pathlib.Path(dist_dir) if dist_dir is not None else repo / "dists/stable"
    release = dist / "Release"
    gpg, env = _gpg_cmd_and_env(key)
    with tempfile.TemporaryDirectory() as stage:
        stage_dir = pathlib.Path(stage)
        inrelease = stage_dir / "InRelease"
        release_gpg = stage_dir / "Release.gpg"
        public_asc = stage_dir / "fhir.asc"
        subprocess.run(gpg + ["--clearsign", "-o", str(inrelease), str(release)],
                       check=True, env=env)
        subprocess.run(gpg + ["--armor", "--detach-sign", "-o", str(release_gpg), str(release)],
                       check=True, env=env)
        public = subprocess.run(["gpg", "--armor", "--export", key],
                                check=True, capture_output=True, env=env).stdout
        public_asc.write_bytes(public)
        _atomic_copy(inrelease, dist / "InRelease")
        _atomic_copy(release_gpg, dist / "Release.gpg")
        _atomic_copy(public_asc, repo / "fhir.asc")


def _publish_package(repo, package, scratch_root, version_override=None):
    spec = package_spec(package)
    version = version_override or crate_version(package)
    pool = repo / spec["pool_dir"]
    pool.mkdir(parents=True, exist_ok=True)
    pkg_scratch = pathlib.Path(scratch_root) / package
    for arch, platform in PLATFORMS.items():
        path = pool / f"{package}_{version}-1_{arch}.deb"
        if path.exists():
            # apt clients cache by name: a published file never changes.
            print(f"{path.name} already published; keeping it")
            continue
        archive = download(version, platform, pkg_scratch, package=package)
        if package == "fhir":
            path.write_bytes(deb(version, arch, program_in(archive)))
        elif package == "fhir-axum":
            cli, init, assets, licence = axum_archive_contents(archive)
            path.write_bytes(deb_axum(version, arch, cli, init, assets, licence))
        else:
            raise ValueError(f"unsupported package: {package}")


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="Publish fhir and fhir-axum packages to fhir-rust/apt."
    )
    parser.add_argument(
        "--package",
        dest="packages",
        action="append",
        choices=list(PACKAGES),
        help="Package to publish (repeatable; defaults to all packages).",
    )
    parser.add_argument(
        "--resign-only",
        action="store_true",
        help="Skip downloads; rebuild index from pool/ and re-sign.",
    )
    parser.add_argument(
        "--version",
        dest="version",
        help="Override crate version (requires a single --package).",
    )
    parser.add_argument(
        "repo",
        help="Checkout of fhir-rust/apt.",
    )
    args = parser.parse_args(argv)
    if args.version and (args.resign_only or not args.packages or len(args.packages) != 1):
        parser.error("--version requires a single --package and cannot be used with --resign-only")
    return args


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo = pathlib.Path(args.repo).resolve()
    key = os.environ.get("APT_SIGNING_KEY", DEFAULT_SIGNING_KEY)
    # Fail before downloading anything.
    subprocess.run(["gpg", "--list-secret-keys", key], check=True, capture_output=True)

    if not args.resign_only:
        selected = args.packages or list(PACKAGES)
        with tempfile.TemporaryDirectory() as scratch:
            for package in selected:
                _publish_package(repo, package, scratch, version_override=args.version)

    # Stage dists/stable so a failed GPG sign never leaves Release out of sync
    # with InRelease/Release.gpg/fhir.asc.
    with tempfile.TemporaryDirectory() as stage:
        staged_dist = pathlib.Path(stage) / "stable"
        index(repo, dist_dir=staged_dist)
        sign(repo, key, dist_dir=staged_dist)
        for arch in PLATFORMS:
            for name in ("Packages", "Packages.gz"):
                rel = pathlib.PurePosixPath(f"main/binary-{arch}/{name}")
                _atomic_copy(staged_dist / rel, repo / "dists/stable" / rel)
        for name in ("Release", "InRelease", "Release.gpg"):
            _atomic_copy(staged_dist / name, repo / "dists/stable" / name)
    (repo / ".nojekyll").touch()
    print(f"apt repository updated in {repo}")


if __name__ == "__main__":
    main()
