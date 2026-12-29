#!/usr/bin/env bash
# Mirror pinned images or build the database fixtures for a local zot. The loopback registry
# must be visible to both curl and Podman (including the VM on macOS).
set -euo pipefail
cd "$(dirname "$0")/.."

if [ "$#" -ne 2 ] || ! [[ "$1" =~ ^(fedora|mysql|postgres|mariadb)$ ]] || ! [[ "$2" =~ ^[1-9][0-9]{0,4}$ ]] || (( $2 > 65535 )); then
  echo "usage: scripts/container-mirror.sh {fedora|mysql|postgres|mariadb} LOOPBACK_PORT" >&2
  exit 64
fi
host="127.0.0.1:$2"
repo="fhir-rust/$1"
curl --noproxy '*' -fsS "http://$host/v2/" >/dev/null

for arch in amd64 arm64; do
  case "$1" in
    fedora) key=builder-fedora ;;
    mysql) key=mysql-test-$arch ;;
    postgres|mariadb) key=$1-test ;;
  esac
  image="$(awk -F ' *\\| *' -v key="$key" \
    '$1 == key {print $2 ":" $3 "@" $4}' containers/images.lock)"
  [[ "$image" =~ @sha256:[a-f0-9]{64}$ ]] || exit 1
  if [ "$1" = postgres ] || [ "$1" = mariadb ]; then
    # The lock pins the distribution base. Mirror the resulting database image.
    context=fhir-mariadb/scripts/mariadb
    if [ "$1" = postgres ]; then context=fhir-postgresql/scripts/postgres; fi
    grep -Fxq "FROM $image" "$context/Containerfile"
    id="$(podman build --quiet --platform "linux/$arch" "$context")"
  else
    id="$(podman pull --quiet --platform "linux/$arch" "$image")"
  fi
  if [ "$(podman image inspect --format '{{.Architecture}}' "$id")" != "$arch" ]; then
    echo "error: wrong architecture for $key (expected $arch)" >&2
    exit 1
  fi
  podman push --quiet --format oci --tls-verify=false "$id" "docker://$host/$repo:$arch"

  # Converting to OCI changes the manifest digest. Hash the bytes zot serves
  # and verify the immutable image config after pulling by the new digest.
  digest="$(curl --noproxy '*' -fsS -H 'Accept: application/vnd.oci.image.manifest.v1+json' \
    "http://$host/v2/$repo/manifests/$arch" | shasum -a 256 | cut -d' ' -f1)"
  mirror="$host/$repo@sha256:$digest"
  podman pull --quiet --platform "linux/$arch" --tls-verify=false "$mirror" >/dev/null
  if [ "$(podman image inspect --format '{{.Id}}' "$mirror")" != "$id" ]; then
    echo "error: $arch mirror image ID differs from the pinned source" >&2
    exit 1
  fi
  printf '%s  %s\n' "$arch" "$mirror"
done
