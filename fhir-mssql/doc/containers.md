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
| Default image | `mcr.microsoft.com/mssql/server:2022-latest@sha256:aa8b3d8c1fcfbc2613c30c9f47df4cdb83cca7d1af3793809be23d9268dc8aff` (SQL Server 2022 Developer amd64, 2026-12-25) |
| Host bind | `127.0.0.1:11433` (override with `FHIR_MSSQL_BIND` / `FHIR_MSSQL_PORT`) |
| Container | `fhir-mssql-db` |

The script creates the `fhir_mssql` database and enables snapshot isolation
for the store tests (M14.25). On arm64, `FHIR_MSSQL_IMAGE` can select the
`mcr.microsoft.com/azure-sql-edge` image for testing against that engine (M14.31).

## Usage

```sh
scripts/db.sh up        # start it, wait until it actually answers
scripts/db.sh test      # up, lay out the corpus, run the live suite
scripts/db.sh dsn       # print the exports for a manual run
scripts/db.sh corpus    # lay out the FHIR definitions and examples
scripts/db.sh client    # interactive SQL client, one statement per line
scripts/db.sh status    # running? accepting connections?
scripts/db.sh logs      # follow the server log
scripts/db.sh down      # stop and remove
```

The usual loop is one command:

```sh
scripts/db.sh test
```

The runner uses one test thread because concurrent schema changes can
deadlock the shared database. To run just the upgrade suite by hand, use
the same setting.

```sh
eval "$(scripts/db.sh dsn)"
cargo test -p fhir-mssql-store --test main -- upgrade:: --nocapture --test-threads=1
```

## Spec and example inputs

Live tests need two things besides a server: the FHIR® **definitions**, to build
a relational map, and the published **examples**, to round-trip. CI downloads
both from hl7.org. Locally they are usually already in a sibling checkout, so
`scripts/db.sh corpus` finds them and links them into the layout the tests
expect — `target/test-corpus/{stu3,r4,r5}` — rather than copying tens of
thousands of files.

Discovery order, first hit wins:

1. `FHIR_MSSQL_SPEC_DIR`, if set.
2. `../fhir/doc/fhir-specifications` — the model family in this monorepo, which
   is where the definitions and the example corpus actually live.

Entries 2 and 3 used to name `../fhir-rust-crate/…` and a path under one
developer's home directory, both from the layout that preceded this monorepo.
Neither existed here, so every spec-dependent test resolved nothing and skipped
while reporting success — **F-39** and **F-42**, 7,399 round-trips per port that
had never run.

Set `FHIR_MSSQL_SPEC_DIR` to point somewhere else. The tests resolve the same two
candidates relative to their own crate, so they work with no environment set at
all in a normal checkout.

When the inputs really are missing the tests still skip — but they now **say so**
rather than passing quietly, because a skip that reads as a pass is the failure
`T11.12` exists to prevent. The habit is worth keeping either way: a live test
that finishes in 0.00s did not run.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_MSSQL_TEST_DSN` | Set by `dsn`. The store suite also detects the local container on port 11433. |
| `FHIR_MSSQL_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_MSSQL_CORPUS_DIR` | Example corpus directory. |
| `FHIR_MSSQL_TEST_CORPUS_LIMIT` | Examples per version (default 400; use 10–25 for a fast loop). |
| `FHIR_MSSQL_BENCH` | Set to a row count to enable the benchmark test. |

There is no `FHIR_MSSQL_CHAIN_KEY` — an earlier revision of this table
claimed one "enabling the keyed-MAC audit tests", which was never true: this
port's store never reads a chain key from the environment at all (only
`fhir-postgresql` does, via `chain::KeyRing::from_env`). The keyed-MAC
coverage this crate has (`mssql_store.rs` builds a `KeyRing` directly with a
fixed test key via `ChainKey::from_hex`/`with_chain_keys`) runs
unconditionally, not gated by any variable. See `audit.md` **F-70**.

## Why the readiness probe uses TCP

The probe connects from the host to port 11433 and executes `SELECT 1`.
This checks that SQL Server accepts a login and executes a query before
database setup starts. Both the probe and `scripts/db.sh client` use the
SQL Server driver pinned in the store workspace's lockfile.

## Troubleshooting

**`podman is installed but not responding`** — the VM is not running:
`podman machine start`.

**Port already in use** — check which process or container owns TCP port
11433 before starting the test database.

**A live test passes in 0.00s** — it skipped. Check `scripts/db.sh status` and
that `scripts/db.sh corpus` has been run.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
