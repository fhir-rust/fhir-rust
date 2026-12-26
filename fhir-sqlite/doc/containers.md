# Local containers

Most of this project's guarantees are database guarantees, so most of the test
suite only means anything against a real engine. CI supplies one as a service
container. `scripts/db.sh` supplies the same thing on a laptop, from the same
pinned image, so a green local run and a green CI run are the same claim.

Podman is used by default; Docker is used instead if that is what is installed.
Nothing is written outside the container and the repo's `target/` directory, and
no data is persisted — `down` then `up` gives a clean database every time.

## The engine

| | |
|---|---|
| Image | `registry.fedoraproject.org/fedora:43@sha256:540a478fc25d266a6c63f13050b6dfd6232e9937c8af9025e7eb3c4e6e7d8a51` (Fedora 43, 2026-12-25) |
| Host port | none (embedded file, no network listener) |
| Container | `fhir-sqlite-db` |

Override the image reference with `FHIR_SQLITE_IMAGE` (see
`doc/containerization-with-podman.md`).

SQLite has no server, so the container exists for a different reason: it holds a
**pinned** `sqlite3`. SQLite's DDL features move between releases, so checking
the generated schema against whatever version the laptop happens to ship is a
weaker claim than checking it against a known one. `up` installs sqlite3 in the
container and writes `target/sqlite3-container`, a wrapper the tests invoke via
`FHIR_SQLITE_SQLITE3`; the repo is mounted at the same path inside the
container, which is why the tests keep scratch databases under `target/` rather
than in `TMPDIR`. With the variable unset the tests use the host `sqlite3`.

## Usage

```sh
scripts/db.sh up        # start it, wait until it actually answers
scripts/db.sh test      # up, lay out the corpus, run the live suite
scripts/db.sh dsn       # print the exports for a manual run
scripts/db.sh corpus    # lay out the FHIR definitions and examples
scripts/db.sh client    # interactive client inside the container
scripts/db.sh status    # running? accepting connections?
scripts/db.sh logs      # follow the server log
scripts/db.sh down      # stop and remove
```

The usual loop is one command:

```sh
scripts/db.sh test
```

To run a subset by hand, take the environment from the script and then use
`cargo test` directly:

```sh
eval "$(scripts/db.sh dsn)"
cargo test -p fhir-sqlite-store --test main -- live:: --nocapture --test-threads=1
```

## Spec and example inputs

Live tests need two things besides a server: the FHIR® **definitions**, to build
a relational map, and the published **examples**, to round-trip. CI downloads
both from hl7.org. Locally they are usually already in a sibling checkout, so
`scripts/db.sh corpus` finds them and links them into the layout the tests
expect — `target/test-corpus/{stu3,r4,r5}` — rather than copying tens of
thousands of files.

Discovery order, first hit wins:

1. `FHIR_SQLITE_SPEC_DIR`, if set.
2. `../fhir/doc/fhir-specifications` — the model family in this monorepo, which
   is where the definitions and the example corpus actually live.

Entries 2 and 3 used to name `../fhir-rust-crate/…` and a path under one
developer's home directory, both from the layout that preceded this monorepo.
Neither existed here, so every spec-dependent test resolved nothing and skipped
while reporting success — **F-39** and **F-42**, 7,399 round-trips per port that
had never run.

Set `FHIR_SQLITE_SPEC_DIR` to point somewhere else. The tests resolve the same two
candidates relative to their own crate, so they work with no environment set at
all in a normal checkout.

When the inputs really are missing the tests still skip — but they now **say so**
rather than passing quietly, because a skip that reads as a pass is the failure
`T11.12` exists to prevent. The habit is worth keeping either way: a live test
that finishes in 0.00s did not run.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_SQLITE_SQLITE3` | Set by `dsn`. Without it the live tests skip. |
| `FHIR_SQLITE_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_SQLITE_CORPUS_DIR` | Example corpus directory. |
| `FHIR_SQLITE_TEST_CORPUS_LIMIT` | Examples per version (default 400; use 10–25 for a fast loop). |
| `FHIR_SQLITE_BENCH` | Set to a row count to enable the benchmark test. |

There is no `FHIR_SQLITE_CHAIN_KEY` **read by this crate's own tests** —
despite sharing its name with the one variable `chain::KeyRing::from_env`
actually reads (see `audit.md` **F-70**), `SqliteStore` is never opened via
`from_env` here. The keyed-MAC coverage this crate has (`sqlite_store.rs`
builds a `KeyRing` directly with a fixed test key via
`ChainKey::from_hex`/`with_chain_keys`) runs unconditionally, not gated by
any variable.

## Why the readiness probe uses TCP

The official PostgreSQL and MySQL images run a *temporary* server while they
initialize, with networking disabled. A readiness probe that accepts a Unix
socket therefore reports success while the port the tests connect to is still
closed, and the first test to connect fails for no visible reason. `db.sh`
probes over TCP inside the container specifically to avoid that false ready —
it was an actual flake here before it was a comment.

## Troubleshooting

**`podman is installed but not responding`** — the VM is not running:
`podman machine start`.

**Port already in use** — something else is on `19999`, often a
Homebrew-installed server. Stop it, or edit `PORT` at the top of
`scripts/db.sh`.

**A live test passes in 0.00s** — it skipped. Check `scripts/db.sh status` and
that `scripts/db.sh corpus` has been run.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
