#!/usr/bin/env bash
# Self-test for scripts/check-changelog-versions.sh (T11.10): it passes when
# every version has a heading, and fails when one has none or it finds no crate.
set -euo pipefail
cd "$(dirname "$0")/.."

work="$(mktemp -d "${TMPDIR:-/tmp}/test-changelog-versions.XXXXXX")"
trap 'rm -rf "$work"' EXIT

crate() { # directory, name, version line
  mkdir -p "$work/tree/$1"
  printf '[package]\nname = "%s"\n%s\n' "$2" "$3" >"$work/tree/$1/Cargo.toml"
}

mkdir -p "$work/tree/fhir-sqlite" "$work/tree/fhir" "$work/empty"
printf '[workspace.package]\nversion = "0.9.0"\n' >"$work/tree/fhir-sqlite/Cargo.toml"
crate fhir-sqlite/crates/fhir-sqlite-map fhir-sqlite-map 'version.workspace = true'
crate fhir fhir 'version = "6.0.0"'
crate fhir/fhir-r3 fhir-r3 'version = "4.4.0"'
crate fhir/fuzz fhir-fuzz 'version = "0.0.0"
publish = false'

port="$work/tree/fhir-sqlite/CHANGELOG.md"
model="$work/tree/fhir/CHANGELOG.md"
good_port() { printf '## 0.9.0 — 2026-12-30\n\n## 0.8.1 — 2026-12-29\n' >"$port"; }
good_model() { printf '## 6.0.0 (fhir) / 4.4.0 (fhir-r2, r3) — 2026-12-30\n' >"$model"; }

check() { # expected exit status, label, [root]
  local status=0
  scripts/check-changelog-versions.sh "${3:-$work/tree}" >"$work/out" 2>&1 || status=$?
  if [ "$status" -ne "$1" ]; then
    echo "FAIL ($2): expected exit $1, got $status" >&2
    cat "$work/out" >&2
    exit 1
  fi
  echo "ok    $2"
}

good_port
good_model
check 0 "every version has a heading"

printf '## 0.8.1 — 2026-12-29\n\nSee 0.9.0.\n' >"$port"
check 1 "a port version with no heading fails"

printf '## 0.9.01 — 2026-12-30\n' >"$port"
check 1 "a longer version number is not the version"
good_port

printf '## 6.0.0 (fhir) / 4.4.0 (fhir-r2) — 2026-12-30\n' >"$model"
check 1 "a heading that names another crate fails"

printf '## 6.0.0 — unreleased\n\n## 4.4.0 (fhir-r3) — 2026-12-26\n' >"$model"
check 0 "an unnamed version is fhir's, and unreleased counts"
good_model

check 1 "a tree with no crate fails" "$work/empty"

echo "test-check-changelog-versions: all cases pass"
