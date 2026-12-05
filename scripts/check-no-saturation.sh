#!/bin/sh
# RCA-ENF-5 (spec/rust-checked-arithmetic): production code does not saturate,
# wrap or discard an overflow. Test, bench, example and fuzz code is excluded.
set -eu
cd "$(dirname "$0")/.."

status=0
git grep -nwE '(saturating|wrapping|overflowing)_[A-Za-z0-9_]+' -- '*.rs' \
    ':(exclude,glob)**/tests/**' ':(exclude,glob)**/benches/**' \
    ':(exclude,glob)**/examples/**' ':(exclude,glob)**/fuzz/**' || status=$?

case "$status" in
0) echo "FAIL: use checked_* and state the fallback (RCA-INT-4, RCA-INT-5)." >&2; exit 1 ;;
1) echo "OK: no saturating, wrapping or overflowing calls in production code." ;;
*) echo "FAIL: git grep exited $status" >&2; exit "$status" ;;
esac
