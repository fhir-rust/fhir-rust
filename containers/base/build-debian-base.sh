#!/usr/bin/env bash
# Build a minimal shared Debian OCI base image from signed distribution packages
# using mmdebstrap and Buildah (spec/containerization-with-podman/).
#
# Use FROM scratch for static binaries (default Containerfile). This base is
# for dynamically linked deployments (for example Oracle Instant Client,
# SV1.10a) that require glibc and standard system libraries.
#
# Pipeline:
#   1. Bootstrap Debian (main, updates, security) with mmdebstrap --mode=unshare
#      and debian-archive-keyring verification, streaming tar to stdout so hooks
#      never need host-side write access across user namespaces.
#   2. Slice the bootstrap tarball down to the runtime dependency closure of
#      containers/base/packages.txt (preserving merged-/usr paths, symlink
#      targets, CA bundle, and filtered dpkg status for Trivy scanning; dropping
#      apt, dpkg binaries, shells, and install-time script tools).
#   3. Assemble a single-layer OCI image via rootless Buildah (USER 65532:65532).
#
# Modes:
#   build-debian-base.sh
#   build-debian-base.sh --slice-only BOOTSTRAP_TAR OUT_ROOTFS_TAR OUT_MANIFEST
#
# Environment overrides:
#   DEBIAN_RELEASE          Debian suite (default: bookworm)
#   DEBIAN_MIRROR           Signed Debian mirror (default: https://deb.debian.org/debian)
#   DEBIAN_SECURITY_MIRROR  Signed Debian security mirror (default: https://deb.debian.org/debian-security)
#   BASE_IMAGE_TAG          Output OCI image tag (default: localhost/fhir-rust/debian-base:bookworm)
#   BASE_ARCHIVE            Output OCI archive path (default: target/containers/debian-base-oci.tar)
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"

PACKAGES_FILE="$ROOT/containers/base/packages.txt"

slice_bootstrap_tar() {
  local bootstrap_tar="$1"
  local out_rootfs_tar="$2"
  local out_manifest="$3"

  python3 - "$PACKAGES_FILE" "$bootstrap_tar" "$out_rootfs_tar" "$out_manifest" <<'PY'
import io
import posixpath
import sys
import tarfile

packages_file, bootstrap_tar, out_rootfs_tar, out_manifest = sys.argv[1:5]

SKIP_PKGS = {
    "debconf",
    "debconf-2.0",
    "awk",
    "mawk",
    "gawk",
    "original-awk",
    "perl",
    "perl-base",
    "dpkg",
    "apt",
    "bash",
    "dash",
    "coreutils",
}

MERGED_PREFIXES = ("bin/", "sbin/", "lib/", "lib64/", "lib32/", "libx32/")
USR_MERGED_PREFIXES = tuple("usr/" + p for p in MERGED_PREFIXES)
MERGED_TOP = {"bin", "sbin", "lib", "lib64", "lib32", "libx32"}

GENERATED_PATHS = {
    "etc/passwd",
    "etc/group",
    "etc/shadow",
    "etc/gshadow",
    "etc/nsswitch.conf",
    "var/lib/dpkg/status",
    "usr/share/doc/base-manifest.txt",
    "tmp",
    "run/secrets",
    "var/lib/fhir-axum",
    "var/lib/fhir-axum/exports",
}
GENERATED_PREFIXES = ("tmp/", "run/secrets/", "var/lib/fhir-axum/")
FORBIDDEN_PATHS = {"usr/bin/apt", "usr/bin/apt-get", "usr/bin/dpkg", "bin/bash", "usr/bin/bash"}


def norm(path: str) -> str:
    p = path.strip()
    while p.startswith("./"):
        p = p[2:]
    p = p.lstrip("/").rstrip("/")
    if p in ("", "."):
        return ""
    return posixpath.normpath(p).lstrip("/")


def merged_alias(rel: str):
    if rel.startswith(MERGED_PREFIXES):
        return "usr/" + rel
    if rel.startswith(USR_MERGED_PREFIXES):
        return rel[4:]
    return None


def parse_depends(value: str):
    groups = []
    for raw_group in value.split(","):
        alts = []
        for raw_alt in raw_group.split("|"):
            tok = raw_alt.strip().split()
            if not tok:
                continue
            pkg = tok[0].split(":", 1)[0]
            if pkg:
                alts.append(pkg)
        if alts:
            groups.append(alts)
    return groups


def parse_dpkg_status(text: str):
    installed = {}
    for raw_stanza in text.split("\n\n"):
        stanza = raw_stanza.strip("\n")
        if not stanza.strip():
            continue
        fields = {}
        last_key = None
        for line in stanza.splitlines():
            if line[:1] in (" ", "\t") and last_key is not None:
                fields[last_key] += " " + line.strip()
            elif ":" in line:
                k, v = line.split(":", 1)
                last_key = k.strip()
                fields[last_key] = v.strip()
        pkg = fields.get("Package", "")
        status = fields.get("Status", "")
        if not pkg or "installed" not in status.split():
            continue
        dep_groups = []
        for dk in ("Pre-Depends", "Depends"):
            if dk in fields:
                dep_groups.extend(parse_depends(fields[dk]))
        installed[pkg] = {
            "stanza": stanza,
            "version": fields.get("Version", ""),
            "arch": fields.get("Architecture", ""),
            "depends_groups": dep_groups,
        }
    return installed


def should_skip_listed(rel: str, copyright_paths: set) -> bool:
    if rel.startswith("usr/share/man/") or rel == "usr/share/man":
        return True
    if rel.startswith("var/cache/") or rel == "var/cache":
        return True
    if rel.startswith("var/lib/apt/") or rel == "var/lib/apt":
        return True
    if rel == "usr/share/doc":
        return False
    if rel.startswith("usr/share/doc/"):
        return rel not in copyright_paths
    return False


# Read requested root packages.
roots = []
with open(packages_file, "r", encoding="utf-8") as f:
    for line in f:
        s = line.strip()
        if s and not s.startswith("#"):
            roots.append(s)
if not roots:
    sys.exit(f"FAIL: no packages listed in {packages_file}")

with tarfile.open(bootstrap_tar, "r:*") as src:
    members_by_path = {}
    for ti in src.getmembers():
        p = norm(ti.name)
        if not p:
            continue
        members_by_path[p] = ti

    status_ti = members_by_path.get("var/lib/dpkg/status")
    if status_ti is None:
        sys.exit(f"FAIL: var/lib/dpkg/status not found in {bootstrap_tar}")
    status_text = src.extractfile(status_ti).read().decode("utf-8", errors="replace")
    installed = parse_dpkg_status(status_text)

    for r in roots:
        if r not in installed:
            sys.exit(f"FAIL: requested root package {r!r} not found in bootstrap dpkg status")

    # Compute runtime closure skipping install-time-only script tooling.
    selected = set(roots)
    queue = list(roots)
    while queue:
        pkg = queue.pop(0)
        for group in installed[pkg]["depends_groups"]:
            candidates = [alt for alt in group if alt not in SKIP_PKGS and alt in installed]
            if not candidates:
                continue
            if any(alt in selected for alt in candidates):
                continue
            chosen = candidates[0]
            selected.add(chosen)
            queue.append(chosen)

    copyright_paths = set()
    for pkg in selected:
        arch = installed[pkg]["arch"]
        copyright_paths.add(f"usr/share/doc/{pkg}")
        copyright_paths.add(f"usr/share/doc/{pkg}/copyright")
        if arch:
            copyright_paths.add(f"usr/share/doc/{pkg}:{arch}")
            copyright_paths.add(f"usr/share/doc/{pkg}:{arch}/copyright")

    keep_paths = set()
    for pkg in selected:
        arch = installed[pkg]["arch"]
        list_candidates = [f"var/lib/dpkg/info/{pkg}.list"]
        if arch:
            list_candidates.append(f"var/lib/dpkg/info/{pkg}:{arch}.list")
        found_list = False
        for lp in list_candidates:
            lti = members_by_path.get(lp)
            if lti is None or not lti.isfile():
                continue
            found_list = True
            for raw_line in src.extractfile(lti).read().decode("utf-8", errors="replace").splitlines():
                rel = norm(raw_line)
                if not rel or should_skip_listed(rel, copyright_paths):
                    continue
                keep_paths.add(rel)
                alias = merged_alias(rel)
                if alias:
                    keep_paths.add(alias)
        if not found_list:
            sys.exit(f"FAIL: missing dpkg file list for selected package {pkg!r}")

    # Always keep merged-/usr top-level symlinks/dirs, OS release metadata, and CA certs.
    for top in MERGED_TOP:
        if top in members_by_path:
            keep_paths.add(top)
    for fixed in ("etc/os-release", "usr/lib/os-release", "etc/debian_version"):
        if fixed in members_by_path:
            keep_paths.add(fixed)
    for p in members_by_path:
        if p == "etc/ssl/certs" or p.startswith("etc/ssl/certs/"):
            keep_paths.add(p)

    # Restrict to paths present in the bootstrap tar and close over link targets.
    active = {p for p in keep_paths if p in members_by_path}
    changed = True
    while changed:
        changed = False
        for p in list(active):
            ti = members_by_path[p]
            if not (ti.issym() or ti.islnk()) or not ti.linkname:
                continue
            if ti.islnk():
                target = norm(ti.linkname)
            elif ti.linkname.startswith("/"):
                target = norm(ti.linkname)
            else:
                target = norm(posixpath.normpath(posixpath.join(posixpath.dirname(p), ti.linkname)))
            for cand in (target, merged_alias(target) if target else None):
                if cand and cand in members_by_path and cand not in active:
                    active.add(cand)
                    changed = True

    # Add ancestor directories for every kept entry.
    with_parents = set(active)
    for p in active:
        parent = posixpath.dirname(p)
        while parent and parent != ".":
            if parent in members_by_path:
                with_parents.add(parent)
            parent = posixpath.dirname(parent)

    # Drop generated paths and paths underneath generated runtime dirs.
    filtered_paths = sorted(
        p for p in with_parents
        if p not in GENERATED_PATHS and not p.startswith(GENERATED_PREFIXES)
    )

    manifest_lines = [
        f"{pkg}\t{installed[pkg]['version']}\t{installed[pkg]['arch']}"
        for pkg in sorted(selected)
    ]
    manifest_text = "\n".join(manifest_lines) + "\n"
    filtered_status_text = (
        "\n\n".join(installed[pkg]["stanza"] for pkg in sorted(selected)) + "\n\n"
    )

    written = set()
    ca_bundle_size = 0
    has_libc = False

    def add_bytes(dst: tarfile.TarFile, name: str, data: bytes, mode: int, uid: int = 0, gid: int = 0):
        ti = tarfile.TarInfo(name=name)
        ti.size = len(data)
        ti.mode = mode
        ti.uid = uid
        ti.gid = gid
        ti.uname = "root" if uid == 0 else "fhir"
        ti.gname = "root" if gid == 0 else "fhir"
        dst.addfile(ti, io.BytesIO(data))
        written.add(name)

    def add_dir(dst: tarfile.TarFile, name: str, mode: int, uid: int = 0, gid: int = 0):
        if name in written:
            return
        ti = tarfile.TarInfo(name=name)
        ti.type = tarfile.DIRTYPE
        ti.mode = mode
        ti.uid = uid
        ti.gid = gid
        ti.uname = "root" if uid == 0 else "fhir"
        ti.gname = "root" if gid == 0 else "fhir"
        dst.addfile(ti)
        written.add(name)

    with tarfile.open(out_rootfs_tar, "w") as dst:
        for p in filtered_paths:
            if p in written:
                continue
            orig = members_by_path[p]
            ti = tarfile.TarInfo(name=p)
            ti.type = orig.type
            ti.mode = orig.mode
            ti.uid = 0
            ti.gid = 0
            ti.uname = "root"
            ti.gname = "root"
            ti.mtime = orig.mtime
            if orig.isfile():
                ti.size = orig.size
                data_f = src.extractfile(orig)
                dst.addfile(ti, data_f)
                if p == "etc/ssl/certs/ca-certificates.crt":
                    ca_bundle_size = orig.size
            elif orig.issym():
                ti.linkname = orig.linkname
                dst.addfile(ti)
            elif orig.islnk():
                target_norm = norm(orig.linkname)
                if target_norm not in written:
                    continue
                ti.linkname = target_norm
                dst.addfile(ti)
            elif orig.isdir():
                dst.addfile(ti)
            else:
                continue
            written.add(p)
            if p.endswith("/libc.so.6"):
                has_libc = True

        # Ensure parent dirs for deterministic entries exist.
        for parent, mode in (
            ("etc", 0o755),
            ("run", 0o755),
            ("var", 0o755),
            ("var/lib", 0o755),
            ("var/lib/dpkg", 0o755),
            ("usr", 0o755),
            ("usr/share", 0o755),
            ("usr/share/doc", 0o755),
        ):
            add_dir(dst, parent, mode, 0, 0)

        add_bytes(
            dst,
            "etc/passwd",
            b"root:x:0:0:root:/nonexistent:/sbin/nologin\nfhir:x:65532:65532:fhir:/var/lib/fhir-axum:/sbin/nologin\n",
            0o444,
        )
        add_bytes(dst, "etc/group", b"root:x:0:\nfhir:x:65532:\n", 0o444)
        add_bytes(dst, "etc/nsswitch.conf", b"hosts: files dns\n", 0o444)
        add_dir(dst, "tmp", 0o700, 65532, 65532)
        add_dir(dst, "run/secrets", 0o555, 0, 0)
        add_dir(dst, "var/lib/fhir-axum", 0o755, 65532, 65532)
        add_dir(dst, "var/lib/fhir-axum/exports", 0o700, 65532, 65532)
        add_bytes(dst, "var/lib/dpkg/status", filtered_status_text.encode("utf-8"), 0o444)
        add_bytes(dst, "usr/share/doc/base-manifest.txt", manifest_text.encode("utf-8"), 0o444)

with open(out_manifest, "w", encoding="utf-8") as mf:
    mf.write(manifest_text)

if ca_bundle_size < 1024:
    sys.exit(f"FAIL: etc/ssl/certs/ca-certificates.crt missing or too small ({ca_bundle_size} bytes)")
if not has_libc:
    sys.exit("FAIL: sliced rootfs is missing libc.so.6")
present_forbidden = sorted(FORBIDDEN_PATHS & written)
if present_forbidden:
    sys.exit(f"FAIL: forbidden tool(s) present in sliced rootfs: {present_forbidden}")

print(f"sliced {len(selected)} runtime package(s) ({len(written)} entries): {', '.join(sorted(selected))}")
PY
}

if [ "${1:-}" = "--slice-only" ]; then
  if [ $# -ne 4 ]; then
    echo "usage: $0 --slice-only BOOTSTRAP_TAR OUT_ROOTFS_TAR OUT_MANIFEST" >&2
    exit 64
  fi
  slice_bootstrap_tar "$2" "$3" "$4"
  exit 0
fi

DEBIAN_RELEASE="${DEBIAN_RELEASE:-bookworm}"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-https://deb.debian.org/debian}"
DEBIAN_SECURITY_MIRROR="${DEBIAN_SECURITY_MIRROR:-https://deb.debian.org/debian-security}"
BASE_IMAGE_TAG="${BASE_IMAGE_TAG:-localhost/fhir-rust/debian-base:${DEBIAN_RELEASE}}"
BASE_ARCHIVE="${BASE_ARCHIVE:-$ROOT/target/containers/debian-base-oci.tar}"

for tool in mmdebstrap buildah python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: required tool '$tool' is not installed" >&2
    exit 1
  fi
done

if [ ! -f /usr/share/keyrings/debian-archive-keyring.gpg ]; then
  echo "error: /usr/share/keyrings/debian-archive-keyring.gpg not found; install debian-archive-keyring" >&2
  exit 1
fi

WORK="$(mktemp -d)"
cleanup() {
  rm -rf "$WORK"
}
trap cleanup EXIT

PKGS="$(grep -vE '^[[:space:]]*(#|$)' "$PACKAGES_FILE" | paste -sd, -)"
echo "building minimal Debian base ($DEBIAN_RELEASE) from $DEBIAN_MIRROR + $DEBIAN_SECURITY_MIRROR"
echo "packages: $PKGS"

BOOTSTRAP_TAR="$WORK/bootstrap.tar"
ROOTFS_TAR="$WORK/rootfs.tar"
MANIFEST="$WORK/base-manifest.txt"

# Verify Debian Release signatures with debian-archive-keyring across main,
# updates, and security. Stream tar to stdout so mmdebstrap --mode=unshare
# never needs host-directory write permissions from inside a hook.
mmdebstrap \
  --mode=unshare \
  --format=tar \
  --variant=required \
  --include="$PKGS" \
  --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
  "$DEBIAN_RELEASE" \
  - \
  "deb $DEBIAN_MIRROR $DEBIAN_RELEASE main" \
  "deb $DEBIAN_MIRROR ${DEBIAN_RELEASE}-updates main" \
  "deb $DEBIAN_SECURITY_MIRROR ${DEBIAN_RELEASE}-security main" \
  > "$BOOTSTRAP_TAR"

slice_bootstrap_tar "$BOOTSTRAP_TAR" "$ROOTFS_TAR" "$MANIFEST"

# Run rootless Buildah inside `buildah unshare` so tar entries owned by 0:0 and
# 65532:65532 map cleanly into the user namespace.
mkdir -p "$(dirname "$BASE_ARCHIVE")"
rm -f "$BASE_ARCHIVE"
export ROOTFS_TAR DEBIAN_RELEASE DEBIAN_MIRROR BASE_IMAGE_TAG BASE_ARCHIVE
# shellcheck disable=SC2016
BUILDAH_SCRIPT='
set -euo pipefail
CTR="$(buildah from scratch)"
trap "buildah rm \"\$CTR\" >/dev/null 2>&1 || true" EXIT
buildah add "$CTR" "$ROOTFS_TAR" /
buildah config \
  --user 65532:65532 \
  --env SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
  --env TZ=UTC \
  --label "org.opencontainers.image.title=fhir-rust-debian-base" \
  --label "org.opencontainers.image.version=${DEBIAN_RELEASE}" \
  --label "org.opencontainers.image.source=https://github.com/fhir-rust/fhir-rust" \
  --label "io.fhir-rust.base.mirror=${DEBIAN_MIRROR}" \
  "$CTR"
buildah commit --format oci "$CTR" "$BASE_IMAGE_TAG"
buildah push "$BASE_IMAGE_TAG" "oci-archive:${BASE_ARCHIVE}"
'
if [ "$(id -u)" -ne 0 ]; then
  buildah unshare bash -c "$BUILDAH_SCRIPT"
else
  bash -c "$BUILDAH_SCRIPT"
fi
cp "$MANIFEST" "$(dirname "$BASE_ARCHIVE")/debian-base-manifest.txt"

echo "built:    $BASE_IMAGE_TAG"
echo "archive:  $BASE_ARCHIVE"
echo "manifest: $(dirname "$BASE_ARCHIVE")/debian-base-manifest.txt"
