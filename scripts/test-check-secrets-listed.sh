#!/usr/bin/env bash
# Self-test for scripts/check-secrets-listed.sh (T11.10): it passes when the
# table names every secret a workflow reads, and fails when it does not or
# cannot tell.
# Single quotes keep the fixtures literal.
# shellcheck disable=SC2016
set -euo pipefail
cd "$(dirname "$0")/.."

work="$(mktemp -d "${TMPDIR:-/tmp}/test-secrets-listed.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/.github/workflows"
flow="$work/.github/workflows/publish.yml"

table() { # rows of the table
  printf '## Publishing identities and where they live\n\n| Identity |\n| --- |\n%s\n\n## Next\n\nSee `OTHER_KEY`.\n' "$1" >"$work/MAINTAINERS.md"
}

check() { # expected exit status, label
  local status=0
  scripts/check-secrets-listed.sh "$work" >"$work/out" 2>&1 || status=$?
  if [ "$status" -ne "$1" ]; then
    echo "FAIL ($2): expected exit $1, got $status" >&2
    cat "$work/out" >&2
    exit 1
  fi
  echo "ok    $2"
}

echo 'KEY: ${{ secrets.STORE_KEY }}' >"$flow"
table '| the `STORE_KEY` secret |'
check 0 "a listed secret passes"

echo 'KEY: ${{ secrets.OTHER_KEY }}' >>"$flow"
check 1 "a secret named only outside the table fails"

table '| `STORE_KEY` |
| `OTHER_KEY_OLD` |'
check 1 "a longer name is not the secret"

table '| `STORE_KEY`, `OTHER_KEY` |'
check 0 "both listed pass"

echo 'secrets: inherit' >>"$flow"
check 1 "inherited secrets fail"

echo 'name: none' >"$flow"
check 1 "a tree where no workflow reads a secret fails"

echo "test-check-secrets-listed: all cases pass"
