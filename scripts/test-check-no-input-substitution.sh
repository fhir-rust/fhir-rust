#!/usr/bin/env bash
# Self-test for scripts/check-no-input-substitution.sh (RCA-ENF-7).
set -euo pipefail
cd "$(dirname "$0")/.."

dir="$(mktemp -d "${TMPDIR:-/tmp}/check-no-sub.XXXXXX")"
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/src"

check() {
    local expect="$1" label="$2" code="$3" status=pass
    printf '%s\n' "$code" > "$dir/src/lib.rs"
    ./scripts/check-no-input-substitution.sh "$dir" >/dev/null 2>&1 || status=fail
    if [ "$status" != "$expect" ]; then
        echo "FAIL ($label): expected $expect, got $status" >&2
        exit 1
    fi
    echo "ok    $label"
}

check fail "a parse fallback fails" \
    'pub fn f(s: &str) -> u32 { s.parse().unwrap_or(7) }'
check pass "an annotated default passes" \
    '// RCA-IN-3: absent only
pub fn f(s: &str) -> u32 { s.parse().unwrap_or(7) }'
check pass "a fallback inside a test module passes" \
    '#[cfg(test)]
mod tests { fn f(s: &str) -> u32 { s.parse().unwrap_or(7) } }'
check fail "a fallback after a test module fails (F-209)" \
    '#[cfg(test)]
mod tests { fn t() {} }
pub fn f(s: &str) -> u32 { s.parse().unwrap_or(7) }'

echo "test-check-no-input-substitution: all cases pass"
