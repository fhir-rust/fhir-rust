# Local containers

The PostgreSQL store, TLS and HTTP jobs use the same
[Containerfile](../scripts/postgres/Containerfile) as local tests.
The build installs signed Fedora 45 packages for PostgreSQL 19, the client
and OpenSSL. Podman runs rootless by default. The launcher also supports
Docker if Podman is absent.

## The engine

| | |
|---|---|
| Local image | `localhost/fhir-rust/postgres-test:19` |
| Build input | `registry.fedoraproject.org/fedora:45` pinned by digest in [images.lock](../../containers/images.lock) and the Containerfile |
| Host bind | `127.0.0.1:15432` (override with `FHIR_POSTGRESQL_BIND`) |
| Container | `fhir-postgresql-db` |

On the first start, allow access to the Fedora registry and signed RPM
repositories. The recipe checks the server major version. Package revisions
can change on a rebuild. Inspect `/usr/share/postgres-test-packages.txt`
inside the image for exact versions. To refresh the cached package layer,
run `podman build --no-cache -t localhost/fhir-rust/postgres-test:19 scripts/postgres`
from this port, then restart the fixture.

The default server runs as UID and GID 26 with a read-only root, all
capabilities dropped and privilege escalation disabled. It uses temporary
storage for `/tmp` and an anonymous volume for the cluster. The volume
keeps full corpus runs out of RAM and is removed by `scripts/db.sh down`.
The fixed test credentials are for disposable, loopback-only use.

To skip the build, set `FHIR_POSTGRESQL_IMAGE` to a compatible image, such
as the digest returned by the [local Zot mirror](../../doc/containerization-with-podman.md#self-hosted-registry-zot).
An override uses its own storage and user settings to support images with
different layouts.

The container sets `max_locks_per_transaction=512` and
`max_parallel_maintenance_workers=0`, matching `.woodpecker/database.yaml`.
Both are required, not tuning: installing a full FHIR® schema is thousands of
tables in one transaction, and without the raised lock budget it fails in a way
that reads like a code bug.

## Usage

```sh
scripts/db.sh build     # build the local image only
scripts/db.sh up        # build and start it, wait for TCP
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
cargo test -p fhir-postgresql-store --test main -- live:: --nocapture --test-threads=1
```

## Spec and example inputs

Live tests need two things besides a server: the FHIR **definitions**, to build
a relational map, and the published **examples**, to round-trip. CI downloads
both from hl7.org. Locally they are usually already in a sibling checkout, so
`scripts/db.sh corpus` finds them and links them into the layout the tests
expect — `target/test-corpus/{stu3,r4,r5}` — rather than copying tens of
thousands of files.

Discovery order, first hit wins:

1. `FHIR_POSTGRESQL_SPEC_DIR`, if set.
2. `../fhir/doc/fhir-specifications` — the model family in this monorepo, which
   is where the definitions and the example corpus actually live.

Entries 2 and 3 used to name `../fhir-rust-crate/…` and a path under one
developer's home directory, both from the layout that preceded this monorepo.
Neither existed here, so every spec-dependent test resolved nothing and skipped
while reporting success — **F-39** and **F-42**, 7,399 round-trips per port that
had never run.

Set `FHIR_POSTGRESQL_SPEC_DIR` to point somewhere else. The tests resolve the same two
candidates relative to their own crate, so they work with no environment set at
all in a normal checkout.

When the inputs really are missing the tests still skip — but they now **say so**
rather than passing quietly, because a skip that reads as a pass is the failure
`T11.12` exists to prevent. The habit is worth keeping either way: a live test
that finishes in 0.00s did not run.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_POSTGRESQL_TEST_DB` | Set by `dsn`. Otherwise the tests look for the local fixture. |
| `FHIR_POSTGRESQL_REQUIRE_DB` | `scripts/db.sh test` sets this to require the live database. |
| `FHIR_POSTGRESQL_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_POSTGRESQL_CORPUS_DIR` | Example corpus directory. |
| `FHIR_POSTGRESQL_TEST_CORPUS_LIMIT` | Examples per version (default 400; use 10–25 for a fast loop). |
| `FHIR_POSTGRESQL_CHAIN_KEY` | Hex key enabling the keyed-MAC audit tests. |
| `FHIR_POSTGRESQL_BENCH` | Set to a row count to enable the benchmark test. |

## Why the readiness probe uses TCP

The entrypoint starts a temporary socket-only server to create the database. A readiness probe that accepts a Unix
socket therefore reports success while the port the tests connect to is still
closed, and the first test to connect fails for no visible reason. `db.sh`
probes over TCP inside the container specifically to avoid that false ready —
it was an actual flake here before it was a comment.

## Troubleshooting

**`podman is installed but not responding`** — the VM is not running:
`podman machine start`.

**Port already in use** — something else is on `15432`, often a
Homebrew-installed server. Stop it, or edit `PORT` at the top of
`scripts/db.sh`.

**A live test passes in 0.00s** — it skipped. Check `scripts/db.sh status` and
that `scripts/db.sh corpus` has been run.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
