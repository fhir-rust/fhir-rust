#!/usr/bin/env bash
# Build the local SV1.10a variant. Never fetch the locally assembled base.
set -euo pipefail
cd "$(dirname "$0")/../.."
export CONTAINERS_REGISTRIES_CONF="${CONTAINERS_REGISTRIES_CONF:-$PWD/containers/registries-independent.conf}"
if [ "$(podman info --format '{{.Host.Security.Rootless}}')" != true ]; then
  echo "Oracle image build requires rootless Podman" >&2
  exit 1
fi
arch="$(podman info --format '{{.Host.Arch}}')"
base=localhost/fhir-rust/debian-base:bookworm
if [ "$(podman image inspect --format '{{.Architecture}}' "$base")" != "$arch" ]; then
  echo "Build the native Bookworm base first with containers/base/build-debian-base.sh" >&2
  exit 1
fi
args=(--platform "linux/$arch" --pull=never -f containers/oracle/Containerfile)
if [ "$#" -eq 0 ]; then
  builder="$(awk -F ' *\\| *' '$1 == "mariadb-test" {print $2 ":" $3 "@" $4}' containers/images.lock)"
  [[ "$builder" =~ @sha256:[a-f0-9]{64}$ ]]
  podman image exists "$builder" || podman pull --platform "linux/$arch" "$builder"
elif [ "$#" -eq 1 ] && [ "$1" = --offline ]; then
  args+=(--network=none)
else
  echo "usage: $0 [--offline]" >&2
  exit 64
fi
if [ -n "${CLIENT_MIRROR:-}" ]; then
  args+=(--build-arg "CLIENT_MIRROR=$CLIENT_MIRROR")
fi
podman build "${args[@]}" -t localhost/fhir-rust/fhir-axum:oracle .
