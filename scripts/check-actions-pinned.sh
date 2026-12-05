#!/bin/sh
# Every `uses:` in a workflow names a full commit SHA, since a tag can be moved
# to other code. Local actions (`./…`) are part of this commit already.
set -eu
cd "$(dirname "$0")/.."

lines=$(git grep -nE '^[[:space:]]*(-[[:space:]]+)?uses:' -- \
    ':(glob)**/.github/workflows/*.yml' ':(glob)**/.github/workflows/*.yaml')
unpinned=$(printf '%s\n' "$lines" | grep -vE 'uses:[[:space:]]+(\./|[^@[:space:]]+@[0-9a-f]{40}([[:space:]]|$))' || true)

if [ -n "$unpinned" ]; then
    printf '%s\n' "$unpinned"
    echo "FAIL: pin each action to a commit SHA, with its release in a comment." >&2
    exit 1
fi
echo "OK: $(printf '%s\n' "$lines" | wc -l | tr -d ' ') uses, all pinned."
