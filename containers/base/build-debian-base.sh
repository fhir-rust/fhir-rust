#!/usr/bin/env bash
# Build a minimal shared Debian OCI base image from signed distribution packages
# using mmdebstrap and Buildah (spec/containerization-with-podman/).
#
# Use FROM scratch for static binaries (default Containerfile). This base is
# for dynamically linked deployments (for example Oracle Instant Client,
# SV1.10a) that require glibc and standard system libraries.
#
# Environment overrides:
#   DEBIAN_RELEASE  Debian suite (default: bookworm)
#   DEBIAN_MIRROR   Signed Debian mirror (default: https://deb.debian.org/debian)
#   BASE_IMAGE_TAG  Output OCI image tag (default: localhost/fhir-rust/debian-base:bookworm)
#   BASE_ARCHIVE    Output OCI archive path (default: target/containers/debian-base-oci.tar)
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"

DEBIAN_RELEASE="${DEBIAN_RELEASE:-bookworm}"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-https://deb.debian.org/debian}"
BASE_IMAGE_TAG="${BASE_IMAGE_TAG:-localhost/fhir-rust/debian-base:${DEBIAN_RELEASE}}"
BASE_ARCHIVE="${BASE_ARCHIVE:-$ROOT/target/containers/debian-base-oci.tar}"
PACKAGES_FILE="$ROOT/containers/base/packages.txt"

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
echo "building minimal Debian base ($DEBIAN_RELEASE) from $DEBIAN_MIRROR"
echo "packages: $PKGS"

ROOTFS_TAR="$WORK/rootfs.tar"
MANIFEST="$WORK/base-manifest.txt"

# Verify Debian Release signatures with debian-archive-keyring. Use
# `--variant=required` (Essential + dpkg, no apt/curl/gcc) so `ca-certificates`
# configures `/etc/ssl/certs/ca-certificates.crt` and `dpkg-query` records the
# exact package manifest.
mmdebstrap \
  --mode=unshare \
  --variant=required \
  --include="$PKGS" \
  --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
  --customize-hook="dpkg-query --admindir=\"\$1/var/lib/dpkg\" -W -f='\${Package}\t\${Version}\t\${Architecture}\n' | sort > \"$MANIFEST\"" \
  --customize-hook="mkdir -p \"\$1/etc\" \"\$1/tmp\" \"\$1/run/secrets\" \"\$1/var/lib/fhir-axum/exports\"" \
  --customize-hook="printf 'root:x:0:0:root:/nonexistent:/sbin/nologin\nfhir:x:65532:65532:fhir:/var/lib/fhir-axum:/sbin/nologin\n' > \"\$1/etc/passwd\"" \
  --customize-hook="printf 'root:x:0:\nfhir:x:65532:\n' > \"\$1/etc/group\"" \
  --customize-hook="printf 'hosts: files dns\n' > \"\$1/etc/nsswitch.conf\"" \
  --customize-hook="chmod 0444 \"\$1/etc/passwd\" \"\$1/etc/group\" \"\$1/etc/nsswitch.conf\"" \
  --customize-hook="chmod 0700 \"\$1/tmp\" \"\$1/var/lib/fhir-axum/exports\"" \
  --customize-hook="chown 65532:65532 \"\$1/tmp\" \"\$1/var/lib/fhir-axum/exports\"" \
  --customize-hook="rm -rf \"\$1/var/lib/apt\" \"\$1/var/cache/apt\" \"\$1/usr/share/man\" \"\$1/usr/share/doc\"" \
  "$DEBIAN_RELEASE" \
  "$ROOTFS_TAR" \
  "$DEBIAN_MIRROR"

# Inject exact package version manifest after pruning /usr/share/doc.
# Run rootless Buildah inside `buildah unshare` so tar entries owned by 0:0 and
# 65532:65532 map cleanly into the user namespace.
mkdir -p "$(dirname "$BASE_ARCHIVE")"
export ROOTFS_TAR MANIFEST DEBIAN_RELEASE DEBIAN_MIRROR BASE_IMAGE_TAG BASE_ARCHIVE
# shellcheck disable=SC2016
BUILDAH_SCRIPT='
set -euo pipefail
CTR="$(buildah from scratch)"
trap "buildah rm \"\$CTR\" >/dev/null 2>&1 || true" EXIT
buildah add "$CTR" "$ROOTFS_TAR" /
buildah copy --chmod 0444 "$CTR" "$MANIFEST" /usr/share/doc/base-manifest.txt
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
