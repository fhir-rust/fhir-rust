#!/usr/bin/env bash
# Self-test for scripts/check-install-apt.sh (T11.10), against repositories in a
# temporary directory: no network.
# Single quotes keep the fixtures literal.
# shellcheck disable=SC2016
set -euo pipefail
cd "$(dirname "$0")/.."

work="$(mktemp -d "${TMPDIR:-/tmp}/test-install-apt.XXXXXX")"
trap 'rm -rf "$work"' EXIT
for arch in amd64 arm64; do
  mkdir -p "$work/apt/dists/stable/main/binary-$arch"
  printf 'Package: fhir\nVersion: 1\n' >"$work/apt/dists/stable/main/binary-$arch/Packages"
done

page() { # suite line, package
  printf '```sh\ncat <<S\nTypes: deb\nURIs: file://%s/apt\nSuites: %s\nComponents: main\nS\nsudo apt install %s\n```\n' \
    "$work" "$1" "$2" >"$work/INSTALL.md"
}

check() { # expected exit status, label
  local status=0
  scripts/check-install-apt.sh "$work" >"$work/out" 2>&1 || status=$?
  if [ "$status" -ne "$1" ]; then
    echo "FAIL ($2): expected exit $1, got $status" >&2
    cat "$work/out" >&2
    exit 1
  fi
  echo "ok    $2"
}

page stable fhir
check 0 "a published package passes"
page ./ fhir
check 1 "a flat source that is not served fails"
page stable fhir-axum
check 1 "a package that is not in the index fails"
page stable fhir
printf '{"install": {"apt": "apt install fhir-axum"}}' >"$work/llms.json"
check 1 "a package that only llms.json names is checked"
rm "$work/llms.json"
printf 'Package: other\n' >"$work/apt/dists/stable/main/binary-arm64/Packages"
check 1 "a package missing for one architecture fails"

echo "test-check-install-apt: all cases pass"
