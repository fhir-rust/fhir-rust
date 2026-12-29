# Local containers

Run the live suite against MySQL Community Server 8.4.13. Oracle publishes
separate Linux images for each CPU architecture. CI uses amd64 and
`scripts/db.sh` selects the pin for the local machine. The script prefers
Podman and falls back to Docker. Run `scripts/db.sh down` to remove the
disposable database and its anonymous volumes.

## The engine

| | |
|---|---|
| amd64 | `container-registry.oracle.com/mysql/community-server:8.4@sha256:c01dbe11c31f1a0c417eac202afbfba98b2a6fdbfd023eabe4f50c326f1ff55c` |
| arm64 | `container-registry.oracle.com/mysql/community-server:8.4-aarch64@sha256:c249009f6b47a8ccf7e0c21e72a559dbf74f07691efaf89c5aa8c7f61a68f07c` |
| Host bind | `127.0.0.1:13306` (override with `FHIR_MYSQL_BIND`) |
| Container | `fhir-mysql-db` |

Set `FHIR_MYSQL_IMAGE` to use a compatible mirror or another architecture.
Keep the default loopback binding. This disposable server allows passwordless
root connections from the host so the tests can create and drop schemas.

MySQL 8.4 specifically. This port uses MySQL-only syntax — notably the
`utf8mb4_0900_bin` collation, which does not exist in MariaDB — so verifying
against a MariaDB instance is not a substitute (spec M14.0a, M14.0b). The live
tests shell out to a `mysql` or `mariadb` client on the host; install one, or
use `scripts/db.sh client` for manual work.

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
scripts/db.sh up
eval "$(scripts/db.sh dsn)"
export FHIR_MYSQL_REQUIRE_DB=1
cargo test -p fhir-mysql-store --test main -- mysql_store:: --nocapture --test-threads=1
```

## Spec and example inputs

The schema and store tests use the bundled maps. The generator tests also
need FHIR® definitions and published examples. CI downloads these from
hl7.org. Locally, `scripts/db.sh corpus` looks in `FHIR_MYSQL_SPEC_DIR` and
then `../fhir/doc/fhir-specifications`. It links the example directories under
`target/test-corpus/{stu3,r4,r5}`.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_MYSQL_TEST_DSN` | Set by `dsn`. Otherwise the tests probe the local server on port 13306. |
| `FHIR_MYSQL_REQUIRE_DB` | Set to `1` to fail if the server or required schema client is missing. Enabled by `scripts/db.sh test`. |
| `FHIR_MYSQL_SSL_MODE` | `dsn` selects `DISABLED` for the local self-signed test server. |
| `FHIR_MYSQL_DDL_LIMIT` | Positive number of resource types to install per release (default 25). |
| `FHIR_MYSQL_DDL_FULL` | Set to `1` to install all resource types, ignoring the sample limit. |
| `FHIR_MYSQL_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_MYSQL_CORPUS_DIR` | Example corpus directory. |
| `FHIR_MYSQL_REQUIRE_CORPUS` | Set to `1` to require the example corpus. |
| `FHIR_MYSQL_PROPTEST_CASES` | Positive property test case count (default 500 locally). |

There is no `FHIR_MYSQL_CHAIN_KEY` — an earlier revision of this table
claimed one "enabling the keyed-MAC audit tests", which was never true: this
port's store never reads a chain key from the environment at all (only
`fhir-postgresql` does, via `chain::KeyRing::from_env`). The keyed-MAC
coverage this crate has (`mysql_store.rs` builds a `KeyRing` directly with a
fixed test key via `ChainKey::from_hex`/`with_chain_keys`) runs
unconditionally, not gated by any variable. See `audit.md` **F-70**.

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

**Port already in use** — something else is on `13306`, often a
Homebrew-installed server. Stop it, or edit `PORT` at the top of
`scripts/db.sh`.

**A live test passes in 0.00s** — it skipped. Check `scripts/db.sh status` and
that `scripts/db.sh corpus` has been run.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
