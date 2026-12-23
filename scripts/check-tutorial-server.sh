#!/usr/bin/env bash
# Does tutorial 7 work as written, against a running fhir-axum?
#
# The other tutorial gate (check-tutorial-runs.sh) calls the library. This one
# does what doc/tutorial-07-http-server.md tells a reader to do: writes the
# tutorial 1 database, mints a token with the page's own `mint.rs`, starts the
# server with the page's environment variables, and sends the page's six curl
# commands, in order. It then reads the access log the page shows.
#
# Asserted, per command:
#   1 read            the Patient tutorial 1 wrote
#   2 read, no token  401 and an OperationOutcome
#   3 create          201
#   4 search          a Bundle with "total":1
#   5 unknown param   an OperationOutcome saying not-supported
#   6 history         a history Bundle
# and that the access log holds read, unauthenticated, search and history rows
# naming the token's subject where there was one (SV3.12).
#
# Needs port 5150 free on loopback, curl and python3.
#
#   scripts/check-tutorial-server.sh          check
#   scripts/check-tutorial-server.sh --keep   leave the scratch directory
set -euo pipefail

cd "$(dirname "$0")/.."
REPO="$PWD"
PAGE="$REPO/doc/tutorial-07-http-server.md"
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1

WORK="$(mktemp -d)"
SERVER=""
cleanup() {
  [ -n "$SERVER" ] && kill "$SERVER" 2>/dev/null || true
  [ "$KEEP" = 1 ] || rm -rf "$WORK"
}
trap cleanup EXIT
mkdir -p "$WORK/src/bin"

fail() { echo "FAIL: $1" >&2; [ -n "${2:-}" ] && { echo "--- output" >&2; echo "$2" >&2; }; exit 1; }

if curl -s -o /dev/null -m 2 http://127.0.0.1:5150/; then
  fail "something is already listening on 127.0.0.1:5150"
fi

cat > "$WORK/Cargo.toml" <<EOF
[package]
name = "first-store"
version = "0.0.0"
edition = "2024"

[dependencies]
fhir-sqlite-map = { path = "$REPO/fhir-sqlite/crates/fhir-sqlite-map" }
fhir-sqlite-store = { path = "$REPO/fhir-sqlite/crates/fhir-sqlite-store" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
$(grep -m1 '^pasetors = ' "$PAGE")

[workspace]
EOF
grep -q '^pasetors = ' "$WORK/Cargo.toml" || fail "the page no longer gives the pasetors dependency line"

# Tutorial 1's program, and this page's mint.rs and curl commands.
python3 - "$REPO" "$WORK" <<'PYEOF'
import re, sys, pathlib, json
repo, work = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
one = (repo / "doc/tutorial-01-getting-started.md").read_text()
uses, body = [], []
for b in re.findall(r"```rust\n(.*?)```", one, re.S):
    for line in b.splitlines():
        (uses if line.startswith("use ") else body).append(line)
src = "\n".join(dict.fromkeys(uses)) + "\n\n#[tokio::main]\n"
src += "async fn main() -> Result<(), Box<dyn std::error::Error>> {\n"
src += "\n".join("    " + l if l else l for l in body) + "\n    Ok(())\n}\n"
(work / "src/main.rs").write_text(src)

page = (repo / "doc/tutorial-07-http-server.md").read_text()
mint = [b for b in re.findall(r"```rust,ignore\n(.*?)```", page, re.S) if "pasetors" in b]
if len(mint) != 1:
    sys.exit(f"expected one mint program on the page, found {len(mint)}")
(work / "src/bin/mint.rs").write_text(mint[0])
curls = [b for b in re.findall(r"```sh\n(.*?)```", page, re.S) if b.lstrip().startswith("curl ")]
if len(curls) != 6:
    sys.exit(f"expected six curl commands on the page, found {len(curls)}")
(work / "curls.json").write_text(json.dumps(curls))
PYEOF

cd "$WORK"
cargo run -q --bin first-store > /dev/null || fail "tutorial 1's program did not run"
cargo run -q --bin mint > token.env || fail "the page's mint.rs did not run"
# shellcheck disable=SC1091
source token.env
[ -n "${TOKEN:-}" ] && [ -n "${FHIR_AXUM_PASETO_PUBLIC_KEY:-}" ] || fail "mint.rs did not print both exports"

cd "$REPO"
cargo build -q --manifest-path fhir-axum/Cargo.toml --bin fhir_axum-cli
export FHIR_AXUM_DB="$WORK/clinic.sqlite"
export FHIR_AXUM_ASSETS=fhir-sqlite/crates/fhir-sqlite-map/assets
cargo run -q --manifest-path fhir-axum/Cargo.toml --bin fhir_axum-cli -- start > "$WORK/server.log" 2>&1 &
SERVER=$!
for _ in $(seq 1 90); do
  grep -q 'listening' "$WORK/server.log" && break
  kill -0 "$SERVER" 2>/dev/null || fail "the server exited before listening" "$(tail -20 "$WORK/server.log")"
  sleep 2
done
grep -q 'listening' "$WORK/server.log" || fail "the server was not listening after three minutes" "$(tail -20 "$WORK/server.log")"
grep -q 'versions=\["r5"\]' "$WORK/server.log" || fail "the server did not mount r5 alone, as the page shows" "$(cat "$WORK/server.log")"

run() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[int(sys.argv[2])])' "$WORK/curls.json" "$1" | TOKEN="$TOKEN" bash; }
has() { case "$2" in *"$3"*) ;; *) fail "command $1: expected to find $3" "$2" ;; esac; }

o="$(run 0)"; has 1 "$o" '"resourceType":"Patient"'; has 1 "$o" '"id":"example"'; has 1 "$o" '"versionId":"2"'; has 1 "$o" '"lastUpdated":"'
o="$(run 1)"; has 2 "$o" '401 Unauthorized'; has 2 "$o" '"resourceType":"OperationOutcome"'
o="$(run 2)"; has 3 "$o" '201 Created'; has 3 "$o" 'location: http://127.0.0.1:5150/r5/Patient/'; has 3 "$o" '/_history/1'
o="$(run 3)"; has 4 "$o" '"type":"searchset"'; has 4 "$o" '"total":1'
o="$(run 4)"; has 5 "$o" '"code":"not-supported"'
o="$(run 5)"; has 6 "$o" '"type":"history"'

python3 - "$WORK/clinic-r5.sqlite" <<'PYEOF' || fail "the access log is not what the page shows"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
rows = db.execute("SELECT interaction, rtype, coalesce(id,''), actor, outcome FROM fhir_sqlite_access_log ORDER BY ts").fetchall()
want = [("read", "Patient", "example", "dr.jones@clinic.example", "ok"),
        ("unauthenticated", "Patient", "example", "unauthenticated", "rejected"),
        ("search", "Patient", "", "dr.jones@clinic.example", "ok"),
        ("history", "Patient", "example", "dr.jones@clinic.example", "ok")]
missing = [w for w in want if w not in rows]
if missing:
    sys.exit(f"  missing {missing}\n  have {rows}")
last = db.execute("SELECT version_id, op, actor, actor_source FROM patient_history ORDER BY rowid DESC LIMIT 1").fetchone()
if last != (1, "C", "dr.jones@clinic.example", "paseto:v4.public"):
    sys.exit(f"  last history row is {last}")
PYEOF

echo "OK: doc/tutorial-07-http-server.md runs as written against fhir-axum."
