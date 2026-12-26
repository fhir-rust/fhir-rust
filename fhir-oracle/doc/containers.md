# Local containers

Most of this project's guarantees are database guarantees, so most of the test
suite only means anything against a real engine. CI supplies one as a service
container. `scripts/db.sh` supplies the same thing on a laptop, from the same
digest-pinned image, so a green local run and a green CI run are the same claim.

Podman is used by default; Docker is used instead if that is what is installed.
Nothing is written outside the container and the repo's `target/` directory, and
no data is persisted — `down` then `up` gives a clean database every time.

## The engine

| | |
|---|---|
| Image | `ghcr.io/gvenzl/oracle-free:23-slim-faststart@sha256:cebd977833411a42170777d8e9ccf616a028a2bb137ae96498354ab6c7510268` (Oracle Database Free 23 slim-faststart, 2026-12-25) |
| Host bind | `127.0.0.1:11521` (override with `FHIR_ORACLE_BIND` / `FHIR_ORACLE_PORT`) |
| Container | `fhir-oracle-db` |

Override the image reference with `FHIR_ORACLE_IMAGE` (for example from a
self-hosted `zot` registry; see `doc/containerization-with-podman.md`).

**Host prerequisite: Oracle Instant Client.** The `oracle` crate loads
`libclntsh` at connection time via ODPI-C. Place the Instant Client Basic Lite
libraries on the host linker path (or export `DYLD_LIBRARY_PATH` on macOS /
`LD_LIBRARY_PATH` on Linux) before running `up` or `test`.

On startup, `scripts/db.sh up` verifies readiness with `SELECT 1 FROM DUAL`
using an ephemeral probe built under `target/oracle-probe`, then creates the
uppercase `R3`, `R4`, and `R5` schema users (`M14.5`).

## Usage

```sh
scripts/db.sh up        # start it, wait until it answers, create R3/R4/R5 users
scripts/db.sh test      # up, lay out the corpus, run the live suite (--test-threads=1)
scripts/db.sh provision # (re)create R3/R4/R5 users against an existing listener
scripts/db.sh dsn       # print the exports for a manual run
scripts/db.sh corpus    # lay out the FHIR definitions and examples
scripts/db.sh status    # running? accepting connections?
scripts/db.sh logs      # follow the server log
scripts/db.sh down      # stop and remove
```

The usual loop is one command:

```sh
scripts/db.sh test
```

To run a subset by hand, take the environment from the script and then use
`cargo test` directly (keep `--test-threads=1` because tests share the `R5`
schema user):

```sh
eval "$(scripts/db.sh dsn)"
cargo test -p fhir-oracle-store --test main -- live:: --nocapture --test-threads=1
```

## Spec and example inputs

Live tests need the FHIR® **definitions** (to build a relational map) and the
published **examples** (to round-trip). `scripts/db.sh corpus` locates them and
links them into `target/test-corpus/{stu3,r4,r5}`.

Discovery order, first hit wins:

1. `FHIR_ORACLE_SPEC_DIR`, if set.
2. `../fhir/doc/fhir-specifications` — the model family in this monorepo.

When inputs are missing, tests skip loudly (`T11.12`); set
`FHIR_ORACLE_REQUIRE_DB=1` to turn a skip into a failure.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_ORACLE_TEST_DSN` | Set by `dsn` as the combined live-test signal. |
| `FHIR_ORACLE_TEST_USER` | Schema user (`r5`, folded to `R5` by Oracle). |
| `FHIR_ORACLE_TEST_PASSWORD` | Password for the schema user. |
| `FHIR_ORACLE_TEST_CONNECT` | Connect string (`localhost:11521/FHIR`). |
| `FHIR_ORACLE_ADMIN_PASSWORD` | `SYSTEM` password used by `provision` and DDL live tests. |
| `FHIR_ORACLE_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_ORACLE_CORPUS_DIR` | Example corpus directory. |
| `FHIR_ORACLE_TEST_CORPUS_LIMIT` | Examples per version (default 400; use 10–25 for a fast loop). |
| `FHIR_ORACLE_BENCH` | Set to a row count to enable the benchmark test. |

## Troubleshooting

**`DPI-1047: Cannot locate a 64-bit Oracle Client library`** — install Oracle
Instant Client Basic Lite and point `DYLD_LIBRARY_PATH` (macOS) or
`LD_LIBRARY_PATH` (Linux) at it.

**`podman is installed but not responding`** — start the VM:
`podman machine start`.

**Port already in use** — check what listens on `127.0.0.1:11521`, or set
`FHIR_ORACLE_PORT`.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
