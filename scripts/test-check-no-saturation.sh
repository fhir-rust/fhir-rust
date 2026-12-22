#!/usr/bin/env bash
# Self-test for scripts/check-no-saturation.sh (RCA-ENF-5): confirms every
# banned construct fails in production code and allowed patterns pass.
set -euo pipefail
cd "$(dirname "$0")/.."

check() {
    local expect="$1" label="$2" rel="$3" code="$4"
    local dir status=0
    dir="$(mktemp -d "${TMPDIR:-/tmp}/check-no-sat.XXXXXX")"
    trap 'rm -rf "$dir"' RETURN
    mkdir -p "$dir/$(dirname "$rel")"
    printf '%s\n' "$code" > "$dir/$rel"

    if ./scripts/check-no-saturation.sh "$dir" >/dev/null 2>&1; then
        status=0
    else
        status=$?
    fi

    rm -rf "$dir"
    trap - RETURN

    if [ "$expect" = "fail" ] && [ "$status" -eq 0 ]; then
        echo "FAIL ($label): expected failure but passed" >&2
        exit 1
    fi
    if [ "$expect" = "pass" ] && [ "$status" -ne 0 ]; then
        echo "FAIL ($label): expected pass but failed (exit $status)" >&2
        exit 1
    fi
    echo "ok    $label"
}

check fail "saturating_add in production fails" "src/lib.rs" \
    "pub fn f(x: u32) -> u32 { x.saturating_add(1) }"

check fail "wrapping_mul in production fails" "src/lib.rs" \
    "pub fn f(x: u32) -> u32 { x.wrapping_mul(2) }"

check fail "checked_add().unwrap() in production fails" "src/lib.rs" \
    "pub fn f(x: u32) -> u32 { x.checked_add(1).unwrap() }"

check fail "checked_sub() with nested parens .expect() fails" "src/lib.rs" \
    'pub fn f(x: u32, y: u32) -> u32 { x.checked_sub(y + (2 * 1)).expect("underflow") }'

check fail "checked_div().unwrap_or_default() fails" "src/lib.rs" \
    "pub fn f(x: u32) -> u32 { x.checked_div(2).unwrap_or_default() }"

check pass "explicit unwrap_or and ? propagation pass" "src/lib.rs" \
    'pub fn f(x: u32) -> Option<u32> {
    let a = x.checked_sub(1).unwrap_or(0);
    let b = Some(a.checked_add(1)?).unwrap();
    // checked_add(1).unwrap() and saturating_add in comments are ignored
    Some(b)
}
#[cfg(test)]
mod tests {
    #[test]
    fn ok() { let _ = 1u32.saturating_add(1).checked_add(1).unwrap(); }
}'

check fail "production code after a test module fails (F-209)" "src/lib.rs" \
    '#[cfg(test)]
mod tests {
    #[test]
    fn ok() { let _ = "}".len(); }
}
pub fn f(x: u32) -> u32 { x.saturating_add(1) }'

check pass "test-only functions, imports and fields are not scanned" "src/lib.rs" \
    '#[cfg(test)]
use std::{fmt, mem};
pub struct S { a: u32, #[cfg(test)] b: u32 }
#[cfg(test)]
#[allow(dead_code)]
const fn t<A, B>(x: u32) -> [u32; 1] { [x.saturating_add(1)] }
#[cfg(all(test, unix))]
const K: u32 = { 1u32.wrapping_add(1) };
pub fn f(x: u32) -> Option<u32> { x.checked_add(1) }'

check fail "code after a test-only import fails" "src/lib.rs" \
    '#[cfg(test)]
use std::{fmt, mem};
pub fn f(x: u32) -> u32 { x.wrapping_add(1) }'

check pass "integration tests directory excluded" "tests/sample.rs" \
    "#[test] fn t() { let _ = 1u32.saturating_add(1).checked_add(1).unwrap(); }"

echo "test-check-no-saturation: all cases pass"
