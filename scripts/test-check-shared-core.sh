#!/usr/bin/env bash
# Self-test for scripts/check-shared-core.sh (X15.1, W16.6): it passes for equal
# copies, and fails for a changed one and when it cannot compare (audit F-232).
set -euo pipefail
cd "$(dirname "$0")/.."

work="$(mktemp -d "${TMPDIR:-/tmp}/test-shared-core.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/tree/scripts" "$work/bin"
cp scripts/check-shared-core.sh "$work/tree/scripts/"
for port in fhir-sqlite fhir-postgresql fhir-mysql fhir-mariadb fhir-mssql fhir-oracle; do
  for dir in map/src gen/src gen/tests; do
    mkdir -p "$work/tree/$port/crates/$port-$dir"
    cp -R "$port/crates/$port-$dir/." "$work/tree/$port/crates/$port-$dir/"
  done
done

check() { # expected exit status, label
  local status=0
  "$work/tree/scripts/check-shared-core.sh" >"$work/out" 2>&1 || status=$?
  if [ "$status" -ne "$1" ]; then
    echo "FAIL ($2): expected exit $1, got $status" >&2
    cat "$work/out" >&2
    exit 1
  fi
  echo "ok    $2"
}

check 0 "equal copies pass"

changed="$work/tree/fhir-oracle/crates/fhir-oracle-map/src/fold.rs"
cp "$changed" "$work/fold.rs"
echo 'const CHANGED: u32 = 1;' >>"$changed"
check 1 "a changed copy fails"
cp "$work/fold.rs" "$changed"

foreign="$work/tree/fhir-mysql/crates/fhir-mysql-gen/tests/main/proptest_roundtrip.rs"
cp "$foreign" "$work/proptest.rs"
sed 's/FHIR_MYSQL_/FHIR_SQLITE_/g' "$work/proptest.rs" >"$foreign"
check 1 "another port's variable name fails"
cp "$work/proptest.rs" "$foreign"

printf '#!/bin/sh\ncat >/dev/null\nexit 7\n' >"$work/bin/python3"
chmod +x "$work/bin/python3"
PATH="$work/bin:$PATH" check 2 "a tokenizer that fails is not an equal copy"

printf '#!/bin/sh\ncat >/dev/null\n' >"$work/bin/python3"
PATH="$work/bin:$PATH" check 2 "a tokenizer that finds nothing is not an equal copy"

echo "test-check-shared-core: all cases pass"
