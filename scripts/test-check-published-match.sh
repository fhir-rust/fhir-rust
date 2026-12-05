#!/usr/bin/env bash
# Tests for scripts/check-published-match.sh (O10.11, audit F-130): the gate
# must not pass because it could not identify what it was asked to check.
#
# Hermetic: the gate runs against a one-crate tree in a temporary directory,
# with stand-ins for `cargo` and `curl`, so no network or toolchain is used.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/published-match-test.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/tree/scripts" "$WORK/tree/demo" "$WORK/bin"
cp "$HERE/check-published-match.sh" "$WORK/tree/scripts/"
printf '[package]\nname = "demo"\nversion = "1.2.3"\n' >"$WORK/tree/demo/Cargo.toml"

cat >"$WORK/bin/cargo" <<'EOF'
#!/usr/bin/env bash
[ "$1" = "metadata" ] && [ -z "${STUB_METADATA_FAILS:-}" ] || exit 101
echo '{"packages":[{"name":"demo","version":"1.2.3"}]}'
EOF
cat >"$WORK/bin/curl" <<'EOF'
#!/usr/bin/env bash
while [ $# -gt 0 ]; do
  [ "$1" = "-o" ] && echo '{"name":"demo","vers":"1.0.0"}' >"$2"
  shift
done
printf '%s' "${STUB_HTTP:-200}"
EOF
chmod +x "$WORK/bin/cargo" "$WORK/bin/curl"

failures=0

# expect <pass|fail> <text the output must contain> <label> [VAR=value...] -- [args...]
expect() {
  local want="$1" text="$2" label="$3" status=0 got=pass out
  shift 3
  local vars=()
  while [ "$1" != "--" ]; do
    vars+=("$1")
    shift
  done
  shift
  out=$(env PATH="$WORK/bin:$PATH" ${vars[@]+"${vars[@]}"} \
    bash "$WORK/tree/scripts/check-published-match.sh" "$@" 2>&1) || status=$?
  [ "$status" -eq 0 ] || got=fail
  if [ "$got" = "$want" ] && grep -Fq -- "$text" <<<"$out"; then
    echo "ok    $label"
  else
    echo "FAIL  $label: wanted $want with '$text', got exit $status"
    printf '%s\n' "$out" | sed 's/^/        /'
    failures=$((failures + 1))
  fi
}

expect fail "no such crate" "a name that matches no manifest fails" -- no-such-crate
expect fail "no such crate" "one unknown name among known ones fails" -- demo no-such-crate
expect fail "cannot resolve version" "an unresolvable version fails" STUB_METADATA_FAILS=1 -- demo
expect pass "version not published" "a version confirmed absent passes" -- demo
expect pass "name not on crates.io" "an unpublished name passes" STUB_HTTP=404 -- demo
expect pass "version not published" "a run over every crate passes" --
expect fail "index HTTP 503" "an index outage fails" STUB_HTTP=503 -- demo

[ "$failures" -eq 0 ] || exit 1
echo "check-published-match: all cases pass"
