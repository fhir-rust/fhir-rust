#!/usr/bin/env bash
# Self-test for scripts/check-doc-links.sh (T11.10).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/check-doc-links.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
unset $(git rev-parse --local-env-vars 2>/dev/null || true) 2>/dev/null || true
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

mkdir -p "$TMP/scripts" "$TMP/docs"
cp "$ROOT/scripts/check-doc-links.sh" "$TMP/scripts/"
git -C "$TMP" init -q
printf '# Here\n' >"$TMP/docs/there.md"

check() {
    local expect="$1" label="$2" text="$3" status=pass
    printf '%s\n' "$text" >"$TMP/page.md"
    "$TMP/scripts/check-doc-links.sh" >"$TMP/out" 2>&1 || status=fail
    if [ "$status" != "$expect" ]; then
        echo "FAIL ($label): expected $expect, got $status" >&2
        cat "$TMP/out" >&2
        exit 1
    fi
    echo "ok    $label"
}

check pass "an inline link to a file" '[a](docs/there.md#here)'
check fail "a broken inline link" '[a](docs/gone.md)'
check pass "a reference link to a file" '[a][b]

[b]: docs/there.md#here'
check fail "a reference definition naming no file" '[a][b]

[b]: docs/gone.md'
check fail "a reference definition naming no heading" '[a][b]

[b]: docs/there.md#gone'
check fail "a collapsed reference definition naming no file" '[gone][]

[gone]: <docs/gone.md>'
check fail "a reference with no definition" '[a][nowhere]'
check fail "a collapsed reference with no definition" '[nowhere][]'
check pass "labels ignore case and may be code" '[`A`][] [x][The  Label]

[`a`]: docs/there.md
[the label]: docs/there.md'
check pass "a definition naming a URL or a Rust item" '[a][u] [b][r]

[u]: https://example.invalid/x
[r]: crate::module::Item'
check pass "a footnote" 'text[^1]

[^1]: docs/gone.md is mentioned in this note'
check pass "a link inside code" '`[a][b]` and

```text
[a][b]
[b]: docs/gone.md
```'

echo "test-check-doc-links: all cases pass"
