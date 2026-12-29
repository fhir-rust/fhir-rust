# Local containers

The local launcher and the GitHub Actions database and HTTP jobs use the
[same recipe](../scripts/mariadb/Containerfile). It installs MariaDB 11.4
Community Server and its client from signed RPMs on AlmaLinux 9. The
launcher prefers rootless Podman and supports Docker as a fallback.

## The engine

| | |
|---|---|
| Local image | `localhost/fhir-rust/mariadb-test:11.4` |
| Build input | `quay.io/almalinuxorg/almalinux:9` pinned by digest in [images.lock](../../containers/images.lock) and the Containerfile |
| Host bind | `127.0.0.1:13307` (override with `FHIR_MARIADB_BIND`) |
| Container | `fhir-mariadb-db` |

The [installer](../scripts/mariadb/install.sh) checks the SHA-256 digest of
[MariaDB’s signing key](https://mariadb.com/docs/server/server-management/install-and-upgrade-mariadb/installing-mariadb/binary-packages/gpg)
before DNF verifies the packages. Check the published fingerprint when
updating the key. The image records package versions in
`/usr/share/mariadb-test-packages.txt`. Rebuild with
`podman build --no-cache -t localhost/fhir-rust/mariadb-test:11.4 scripts/mariadb`
to refresh the cached packages.

The server runs as UID and GID 998 with a read-only root, no capabilities
and privilege escalation disabled. It initializes a disposable data
directory in an anonymous volume. The local port binds to loopback because
the test account uses an empty password. Use only isolated test networks
and synthetic data. `scripts/db.sh down` removes the cluster and volume.

To skip the build, set `FHIR_MARIADB_IMAGE` to a compatible image such as
the digest from the [local Zot mirror](../../doc/containerization-with-podman.md#self-hosted-registry-zot).
Overrides retain their own storage and user settings.

This port uses MariaDB-only syntax — `CREATE OR REPLACE
TRIGGER`, `ADD COLUMN IF NOT EXISTS`, and the `utf8mb4_nopad_bin` collation —
so verifying against MySQL is not a substitute (spec M14.0a, M14.0b). The live
tests shell out to a `mariadb` or `mysql` client on the host; install one, or
use `scripts/db.sh client` for manual work.

## Usage

```sh
scripts/db.sh build     # build the image only
scripts/db.sh up        # build and start it, wait for a TCP query
scripts/db.sh test      # up, lay out the corpus, run the live suite
scripts/db.sh dsn       # print the exports for a manual run
scripts/db.sh corpus    # lay out the FHIR definitions and examples
scripts/db.sh client    # interactive client inside the container
scripts/db.sh status    # running? accepting connections?
scripts/db.sh logs      # follow the server log
scripts/db.sh down      # stop and remove
scripts/test-tls.sh     # independent TLS-only round trip (Podman and OpenSSL)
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
export FHIR_MARIADB_REQUIRE_DB=1
cargo test -p fhir-mariadb-store --test main -- mariadb_store:: --nocapture --test-threads=1
```

## Spec and example inputs

MariaDB schema and store tests use bundled maps. Generator tests need the
FHIR® definitions and examples. CI downloads the archives from hl7.org.
For local runs, `scripts/db.sh corpus` links the examples for STU3, R4 and
R5 into `target/test-corpus`. It reads the model checkout at
`../fhir/doc/fhir-specifications` unless you set `FHIR_MARIADB_SPEC_DIR`.

## Environment the tests read

| Variable | Meaning |
|---|---|
| `FHIR_MARIADB_TEST_DSN` | Set by `dsn`. Without it the tests check port 13307 on loopback. |
| `FHIR_MARIADB_REQUIRE_DB` | `scripts/db.sh test` sets this to `1` to require the server and a working schema client. |
| `FHIR_MARIADB_SSL_MODE` | The local `dsn` uses `DISABLED` for the disposable server. |
| `FHIR_MARIADB_DDL_LIMIT` | Positive number of resource types per release (default 25). |
| `FHIR_MARIADB_DDL_FULL` | Set to `1` to install every resource type. Overrides the sample limit. |
| `FHIR_MARIADB_SPEC_DIR` | FHIR definitions directory. |
| `FHIR_MARIADB_CORPUS_DIR` | Example corpus directory. |
| `FHIR_MARIADB_REQUIRE_CORPUS` | Set to `1` to require the example corpus. |
| `FHIR_MARIADB_PROPTEST_CASES` | Positive property test case count (default 500 locally). |

There is no `FHIR_MARIADB_CHAIN_KEY` — an earlier revision of this table
claimed one "enabling the keyed-MAC audit tests", which was never true: this
port's store never reads a chain key from the environment at all (only
`fhir-postgresql` does, via `chain::KeyRing::from_env`). The keyed-MAC
coverage this crate has (`mariadb_store.rs` builds a `KeyRing` directly with
a fixed test key via `ChainKey::from_hex`/`with_chain_keys`) runs
unconditionally, not gated by any variable. See `audit.md` **F-70**.

## Why the readiness probe uses TCP

The readiness probe issues a TCP query after database initialization.
It checks that the account can execute SQL before the tests start.

## Troubleshooting

**`podman is installed but not responding`** — the VM is not running:
`podman machine start`.

**Port already in use** — something else is on `13307`, often a
Homebrew-installed server. Stop it, or edit `PORT` at the top of
`scripts/db.sh`.

**A live test passes in 0.00s** — it skipped. Check `scripts/db.sh status` and
that `scripts/db.sh corpus` has been run.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
