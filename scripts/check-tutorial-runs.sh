#!/usr/bin/env bash
# Do tutorial 1 and the README quick start run, and run a second time?
#
# check-doc-examples.sh compiles each block of doc/ by itself. That does not
# show the page works: tutorial 1 compiled for months while its second run
# failed on every port but one (audit F-166, G2.5), because nothing executed
# it. This script assembles the page's ```rust blocks, in order, into the
# `main` the page tells a reader to write, and runs the program twice in one
# directory against the crates in this checkout.
#
# What it asserts is what the page promises a newcomer:
#   run 1  installs a schema (a non-zero statement count), writes version 1,
#          and prints history v2 then v1
#   run 2  installs nothing (0 statements) and prints history v4 first
# The page's own assert_eq! lines (the round trip, the folded search) run too.
#
# The README quick start is a whole program already; it is run twice the same
# way and must print the search hit, ["example"], both times.
#
#   scripts/check-tutorial-runs.sh          check
#   scripts/check-tutorial-runs.sh --keep   leave the scratch crate
#
# Exits non-zero if the program fails to build, fails either run, or prints
# something other than the above.
set -euo pipefail

cd "$(dirname "$0")/.."
REPO="$PWD"
PAGE="doc/tutorial-01-getting-started.md"
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1

WORK="$(mktemp -d)"
trap '[ "$KEEP" = 1 ] || rm -rf "$WORK"' EXIT
mkdir -p "$WORK/src"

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

[workspace]
EOF

python3 - "$REPO/$PAGE" "$WORK/src/main.rs" <<'PYEOF'
import re, sys, pathlib
page, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
blocks = re.findall(r"```rust\n(.*?)```", page.read_text(), re.S)
if len(blocks) != 6:
    sys.exit(f"expected the six steps of {page.name}, found {len(blocks)} rust block(s)")
uses, body = [], []
for b in blocks:
    for line in b.splitlines():
        (uses if line.startswith("use ") else body).append(line)
src = "\n".join(dict.fromkeys(uses)) + "\n\n#[tokio::main]\n"
src += "async fn main() -> Result<(), Box<dyn std::error::Error>> {\n"
src += "\n".join("    " + l if l else l for l in body)
src += "\n    Ok(())\n}\n"
out.write_text(src)
print(f"  {len(blocks)} block(s) from {page.name}")
PYEOF

fail() { echo "FAIL: $1" >&2; echo "--- output" >&2; echo "$2" >&2; exit 1; }

cd "$WORK"
cargo build -q

one="$(cargo run -q 2>&1)" || fail "the first run did not exit cleanly" "$one"
echo "$one" | grep -Eq '^installed [1-9][0-9]* statements$' \
  || fail "the first run did not report an installed schema" "$one"
echo "$one" | grep -q '^version 1$' || fail "the first run did not write version 1" "$one"
[ "$(echo "$one" | grep -E '^v[0-9]+ ' | cut -d' ' -f1,2 | tr '\n' ',')" = "v2 U,v1 C," ] \
  || fail "the first run's history is not v2 U, v1 C (newest first)" "$one"

two="$(cargo run -q 2>&1)" || fail "the second run did not exit cleanly (G2.5, F-166)" "$two"
echo "$two" | grep -q '^installed 0 statements$' \
  || fail "the second run's init was not a no-op (G2.5)" "$two"
[ "$(echo "$two" | grep -E '^v[0-9]+ ' | cut -d' ' -f1,2 | tr '\n' ',')" = "v4 U,v3 U,v2 U,v1 C," ] \
  || fail "the second run's history is not v4..v1" "$two"

echo "OK: $PAGE runs as written, twice."

# Tutorial 3 is SQL against the store tutorial 1 just wrote. Every statement
# on the page is executed here except those the page marks as PostgreSQL's
# (a paragraph of a ```sql block is skipped if it names PostgreSQL). Before
# 2026-12-10 the page's first query was a syntax error on SQLite and nothing
# said so. Also asserted: the history query returns the four versions, and
# the append-only triggers refuse UPDATE and DELETE (M3.17).
python3 - "$REPO/doc/tutorial-03-querying-sql.md" "$WORK/clinic.sqlite" "$WORK/clinic-r5.sqlite" <<'PYEOF' \
  || { echo "FAIL: doc/tutorial-03-querying-sql.md does not run as written" >&2; exit 1; }
import re, sys, pathlib, sqlite3
page, main, r5 = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
db = sqlite3.connect(main)
db.execute("ATTACH DATABASE ? AS r5", (r5,))
ran = 0
history = names = None
for block in re.findall(r"```sql\n(.*?)```", page.read_text(), re.S):
    for para in re.split(r"\n\s*\n", block.strip()):
        if "PostgreSQL" in para:
            continue
        for stmt in [s.strip() for s in para.split(";") if s.strip()]:
            if all(l.strip().startswith("--") or not l.strip() for l in stmt.splitlines()):
                continue
            try:
                rows = db.execute(stmt).fetchall()
            except sqlite3.Error as e:
                sys.exit(f"  {e}\n  in: {stmt}")
            ran += 1
            if "patient_history" in stmt:
                history = [r[:2] for r in rows]
            if "patient_name_given" in stmt and "ORDER BY" in stmt:
                names = stmt
if ran != 11:
    sys.exit(f"  expected 11 runnable statements, found {ran}")
if history != [(1, "C"), (2, "U"), (3, "U"), (4, "U")]:
    sys.exit(f"  missing or incorrect history query: {history}")
if not names:
    sys.exit("  missing ordered given-name query")
# Two entries alone would also pass with a lexical sort. Keep the extra
# names in this transaction only, so later examples see the original data.
db.executemany("INSERT INTO r5.patient_name_given (rid, ords, value) VALUES ('example', ?, ?)",
               [(f"{{1,{i}}}", f"name{i}") for i in range(3, 11)])
order = [r[1] for r in db.execute(names)]
if order != [f"{{1,{i}}}" for i in range(1, 11)]:
    sys.exit(f"  given names are out of order: {order}")
db.rollback()
for action in ["UPDATE patient_history SET actor = 'x'", "DELETE FROM patient_history"]:
    verb = action.split()[0]
    try:
        db.execute(action + " WHERE id = 'example'")
    except sqlite3.IntegrityError as error:
        if f"{verb} on patient_history" not in str(error) or "M3.17" not in str(error):
            raise
    else:
        sys.exit(f"  {verb} of patient_history was not refused (M3.17)")
db.rollback()
print(f"  {ran} statement(s) from {page.name}")
PYEOF
echo "OK: doc/tutorial-03-querying-sql.md runs as written on SQLite."

# Tutorials 4 and 5 show statements, not a program: each block assumes the
# `store` and the `patient` of tutorial 1. They are run here in page order
# after that setup, in a fresh directory, so a call that no longer exists, or
# one that fails at run time (a search parameter no map has, a purge the
# trigger refuses), fails the gate. Their printed results are not compared.
python3 - "$REPO" "$WORK/src/main.rs" <<'PYEOF'
import re, sys, pathlib
repo, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
src = """#![allow(unused_variables, unused_must_use, unused_imports)]
use std::sync::Arc;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::Audit;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = SqliteStore::open("pages.sqlite", Arc::new(RelMap::bundled("r5")?)).await?;
    store.init("r5-baseline").await?;
    let patient = serde_json::json!({
        "resourceType": "Patient", "id": "example",
        "name": [{ "family": "Smith", "given": ["Anna"] }], "birthDate": "1974-12-25"
    });
    let mut updated = patient.clone();
    updated["active"] = serde_json::json!(false);
    store.put(&patient, &Audit::cli()).await?;
"""
n = 0
for name in ["tutorial-04-search.md", "tutorial-05-history-and-audit.md"]:
    blocks = re.findall(r"```rust\n(.*?)```", (repo / "doc" / name).read_text(), re.S)
    if not blocks:
        sys.exit(f"no rust blocks in {name}")
    for b in blocks:
        n += 1
        code = b.rstrip()
        if not code.endswith((";", "}")):
            code += ";"
        src += f"    // {name}\n    {{\n" + "\n".join("        " + l if l else l for l in code.splitlines()) + "\n    }\n"
    src += f'    println!("ran {name}");\n'
src += "    Ok(())\n}\n"
out.write_text(src)
print(f"  {n} block(s) from tutorials 4 and 5")
PYEOF
rm -f pages.sqlite pages-r5.sqlite
cargo build -q
pages="$(cargo run -q 2>&1)" || fail "tutorials 4 and 5: the statements did not run" "$pages"
[ "$(echo "$pages" | grep -c '^ran tutorial-0[45]')" = 2 ] \
  || fail "tutorials 4 and 5: the program did not reach the end of both pages" "$pages"
echo "OK: the statements of tutorials 4 and 5 run in page order."

# The crate's own example, the one a newcomer is told to run first.
ex="$(cd "$REPO/fhir-sqlite" && cargo run -q -p fhir-sqlite-store --example quickstart 2>&1)" \
  || fail "examples/quickstart.rs did not exit cleanly" "$ex"
echo "$ex" | grep -q '^history chain verified, 0 breaks$' \
  || fail "examples/quickstart.rs did not reach its last line" "$ex"
echo "OK: fhir-sqlite-store's quickstart example runs."

# The README quick start: the one block that carries its own `main`.
python3 - "$REPO/README.md" "$WORK/src/main.rs" <<'PYEOF'
import re, sys, pathlib
page, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
mains = [b for b in re.findall(r"```rust\n(.*?)```", page.read_text(), re.S) if "#[tokio::main]" in b]
if len(mains) != 1:
    sys.exit(f"expected one quick-start program in README.md, found {len(mains)}")
out.write_text(mains[0])
PYEOF
rm -f clinic.sqlite clinic-r5.sqlite
cargo build -q
for n in first second; do
  got="$(cargo run -q 2>&1)" || fail "README quick start: the $n run did not exit cleanly" "$got"
  [ "$got" = '["example"]' ] || fail "README quick start: the $n run did not print the search hit" "$got"
done
echo "OK: the README quick start runs as written, twice."

# doc/examples.md's typed-resources recipe: the model and a store together.
# The two blocks are statements, like tutorials 4 and 5; they run after a
# store is opened, with the `fhir` model added to the scratch crate. The
# second block's printed issue is compared, because it is the point of it.
cat >> "$WORK/Cargo.toml" <<EOF
fhir = { path = "$REPO/fhir" }
EOF
sed -i.bak 's/^\[workspace\]$//' "$WORK/Cargo.toml" && echo '[workspace]' >> "$WORK/Cargo.toml"
python3 - "$REPO/doc/examples.md" "$WORK/src/main.rs" <<'PYEOF'
import re, sys, pathlib
page, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
text = page.read_text()
start = text.index("## Typed resources")
end = text.find("\n## ", start + 5)
blocks = re.findall(r"```rust\n(.*?)```", text[start:end if end > 0 else None], re.S)
if len(blocks) != 2:
    sys.exit(f"expected the two blocks of the typed-resources recipe, found {len(blocks)}")
src = """use std::sync::Arc;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::Audit;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = SqliteStore::open("typed.sqlite", Arc::new(RelMap::bundled("r5")?)).await?;
    store.init("r5-baseline").await?;
"""
for b in blocks:
    src += "    {\n" + "\n".join("        " + l if l else l for l in b.rstrip().splitlines()) + "\n    }\n"
src += '    println!("ran the typed recipe");\n    Ok(())\n}\n'
out.write_text(src)
PYEOF
rm -f typed.sqlite typed-r5.sqlite
cargo build -q
typed="$(cargo run -q 2>&1)" || fail "doc/examples.md typed recipe did not run" "$typed"
echo "$typed" | grep -q '^gender.code: code "banana" is not in the required value set$' \
  || fail "doc/examples.md typed recipe: validate() did not report the bad code as the page says" "$typed"
echo "$typed" | grep -q '^ran the typed recipe$' \
  || fail "doc/examples.md typed recipe did not reach its end" "$typed"
echo "OK: doc/examples.md's typed-resources recipe runs, and validate() reports what the page shows."
