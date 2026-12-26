#!/usr/bin/env bash
# Build the fhir-axum OCI image with rootless Podman and export a portable
# OCI archive (spec/containerization-with-podman/).
#
# Uses containers/registries-independent.conf by default so Docker Hub and
# Google registries are blocked during the build.
#
# Options:
#   --tag REF             Output image tag (default: localhost/fhir-rust/fhir-axum:dev)
#   --archive PATH        Output OCI archive path (default: target/containers/fhir-axum-oci.tar)
#   --context DIR         Build context directory (default: repo root)
#   --target STAGE        Containerfile target stage (default: runtime)
#   --builder-base REF    Override BUILDER_BASE build-arg (for cached offline builds)
#   --offline             Pass --network=none --pull=never --build-arg CARGO_OFFLINE=true
#   --no-cache            Pass --no-cache to podman build
#   --no-export           Skip exporting OCI archive and digest file
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

IMAGE_TAG="localhost/fhir-rust/fhir-axum:dev"
ARCHIVE_PATH="$ROOT/target/containers/fhir-axum-oci.tar"
DIGEST_PATH="$ROOT/target/containers/image-digest.txt"
CONTEXT_DIR="$ROOT"
TARGET_STAGE="runtime"
BUILDER_BASE=""
OFFLINE=0
NO_CACHE=0
EXPORT=1

while [ $# -gt 0 ]; do
  case "$1" in
    --tag) shift; IMAGE_TAG="$1" ;;
    --archive) shift; ARCHIVE_PATH="$1"; DIGEST_PATH="$(dirname "$ARCHIVE_PATH")/image-digest.txt" ;;
    --context) shift; CONTEXT_DIR="$1" ;;
    --target) shift; TARGET_STAGE="$1" ;;
    --builder-base) shift; BUILDER_BASE="$1" ;;
    --offline) OFFLINE=1 ;;
    --no-cache) NO_CACHE=1 ;;
    --no-export) EXPORT=0 ;;
    -h|--help)
      sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown option '$1'" >&2
      exit 64
      ;;
  esac
  shift
done

if ! command -v podman >/dev/null 2>&1; then
  echo "error: podman is required (spec/containerization-with-podman/)" >&2
  exit 1
fi

if [ "$(id -u)" -eq 0 ] && [ "${ALLOW_ROOT_PODMAN:-0}" != "1" ]; then
  echo "error: refusing to run as root; use rootless Podman (or set ALLOW_ROOT_PODMAN=1)" >&2
  exit 1
fi

ROOTLESS="$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null || echo unknown)"
if [ "$ROOTLESS" != "true" ] && [ "${ALLOW_ROOT_PODMAN:-0}" != "1" ]; then
  echo "error: podman engine reports rootless=$ROOTLESS (expected true)" >&2
  exit 1
fi

export CONTAINERS_REGISTRIES_CONF="${CONTAINERS_REGISTRIES_CONF:-$ROOT/containers/registries-independent.conf}"

BUILD_ARGS=(
  -f "$ROOT/Containerfile"
  --target "$TARGET_STAGE"
  -t "$IMAGE_TAG"
)

if [ "$NO_CACHE" -eq 1 ]; then
  BUILD_ARGS+=(--no-cache)
fi

if [ -n "$BUILDER_BASE" ]; then
  BUILD_ARGS+=(--build-arg "BUILDER_BASE=$BUILDER_BASE")
fi

if [ "$OFFLINE" -eq 1 ]; then
  BUILD_ARGS+=(--network=none --pull=never --build-arg CARGO_OFFLINE=true)
fi

echo "building $IMAGE_TAG (target=$TARGET_STAGE, offline=$OFFLINE, rootless=$ROOTLESS)"
echo "registries conf: $CONTAINERS_REGISTRIES_CONF"
podman build "${BUILD_ARGS[@]}" "$CONTEXT_DIR"

if [ "$EXPORT" -eq 1 ]; then
  mkdir -p "$(dirname "$ARCHIVE_PATH")"
  rm -f "$ARCHIVE_PATH"
  podman save --format oci-archive -o "$ARCHIVE_PATH" "$IMAGE_TAG"
  IMG_ID="$(podman image inspect --format '{{.Digest}}' "$IMAGE_TAG")"
  if [ -z "$IMG_ID" ] || [ "$IMG_ID" = "<none>" ]; then
    IMG_ID="$(python3 - "$ARCHIVE_PATH" <<'PY'
import json, sys, tarfile
with tarfile.open(sys.argv[1], "r") as tf:
    idx = json.load(tf.extractfile("index.json"))
    print(idx["manifests"][0]["digest"])
PY
)"
  fi
  printf '%s\n' "$IMG_ID" > "$DIGEST_PATH"
  echo "exported: $ARCHIVE_PATH"
  echo "digest:   $IMG_ID"
fi
