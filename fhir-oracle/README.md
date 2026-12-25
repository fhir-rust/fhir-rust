# fhir-oracle — FHIR® in Oracle Database, relationally

[![CI](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-oracle-ci.yml/badge.svg?branch=main)](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-oracle-ci.yml)

The intent: store [FHIR](https://hl7.org/fhir/) resources in Oracle Database as
**real relational tables** — typed columns, child tables, and foreign keys —
not JSON blobs.

> ## Status: Store. The schema is real and executed; the store is tested against a real server.
>
> This was the last of the six ports to reach Store level, and it did so the
> same way `fhir-mssql` did: by connecting a real store to a real server and
> running it (**F-68**), not by reading the code more carefully.
>
> **What works:** the FHIR-specification generator, the shred/reconstruct engine
> — both shared, engine-independent Rust, as correct here as in any other port —
> **the DDL emitter** (since 2026-08-03), and, since 2026-08-04, **the store**:
> `connect`/`init`/`put`/`get`/`delete`/`history`/`vread`/`verify_audit`/
> `purge`/`log_access`/`search`, live-tested against
> `gvenzl/oracle-free:23-slim-faststart`, also in CI; no test is ignored.
>
> The full R5 schema installs on Oracle:
>
> | | |
> | --- | --- |
> | statements applied | 9,636 |
> | tables / indexes | 7,358 / 9,479 |
> | triggers / checks / foreign keys | 158 / 21,540 / 7,039 |
> | **invalid objects** | **0** |
> | unindexable search targets | **0** of 1,947 |
>
> Verified against Oracle AI Database 26ai Free (23.26.2.0.0), in one pass
> (**F-08** closed).
>
> **Getting the store connected found and fixed five real defects**, none
> visible from reading the code — full account in `audit.md` **F-68**:
> Oracle folds an unquoted username to uppercase for session identity, so the
> three version namespaces must be uppercase Oracle users, not the lowercase
> `r3`/`r4`/`r5` every other port uses; `db:R4.5`'s presumed mechanism
> (`SET TRANSACTION READ ONLY`) returned `ORA-01466` immediately after DDL.
> Two `insert_row` call sites double-qualified the schema (`ORA-00926`).
> Timestamp/date values bound as plain strings relied
> on session NLS settings (`ORA-01843`); and token search bound a boolean as
> text (`ORA-01722`).
>
> `get` uses a serializable snapshot (`M14.19`), verified on Oracle
> 26ai Free after schema installation and during concurrent writes.
>
> **What is still missing:**

> - **Transport security is undecided** (`O10.7`, `M14.22`) — the live tests
>   connect over a plain local port with no encryption configured either way.
>
> **Before you install it:** the three version namespaces are three Oracle
> **users**, and they must be **uppercase and unquoted** — `CREATE USER R5
> IDENTIFIED BY ...`, not `r5` or `"r5"` (`M14.5`). This port does **not**
> create them (`M14.28`). Provision `R3`, `R4` and `R5` with quotas first
> (`CREATE SESSION, CREATE TABLE, CREATE TRIGGER, CREATE PROCEDURE, CREATE
> SEQUENCE, UNLIMITED TABLESPACE`); a deployment that cannot create users
> cannot install this port.
>
> **What was wrong until 2026-07-31:** this README claimed 7,399 FHIR example
> resources round-tripped through live Oracle and that `fhir-oracle serve`
> mounted a REST API. Neither was ever true — the text was the
> `fhir-postgresql` README with the engine name substituted (**F-01**). The
> [conformance matrix](../spec/databases/conformance-matrix.md) is the status document to
> trust.

## What you can do with it today

Round-trip resources in memory, using the shared engine:

```rust
use std::sync::Arc;
use fhir_oracle_map::model::RelMap;
use fhir_oracle_map::shred;

let map = Arc::new(RelMap::bundled("r5")?);   // compiled in (feature `r5`)
let rows = shred(map.resources.get("Patient").unwrap(), &patient)?;
```

```sh
cargo test --workspace --lib   # unit tests without a server
```

Use a disposable Oracle database for the live store tests. They drop and
recreate objects in the shared `R5` schema, so run one test at a time. On
macOS with Instant Client in `~/lib`, run the following from `fhir-oracle/`.

```sh
DYLD_LIBRARY_PATH=~/lib scripts/db.sh up
DYLD_LIBRARY_PATH=~/lib FHIR_ORACLE_REQUIRE_DB=1 cargo test -p fhir-oracle-store --test main -- --test-threads=1
```

With `FHIR_ORACLE_TEST_CONNECT` unset, the store tests look for the local
container on port 11521. For an explicit target, supply a nonblank connect
string and both `FHIR_ORACLE_TEST_USER` and `FHIR_ORACLE_TEST_PASSWORD`.
A required run fails if the settings are incomplete. An optional run
reports the skip once per test binary.

```rust
use std::sync::Arc;
use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::oracle::OracleStore;

let mut map = RelMap::bundled("r5")?;
map.schema = "R5".to_string();               // uppercase — see M14.5 below
let store = OracleStore::connect("r5", "password", "localhost:1521/FHIR", Arc::new(map)).await?;
store.init("checksum").await?;
let put = store.put(&patient_json, &fhir_oracle_store::Audit::cli()).await?;
```

## What has to be decided

The [dialect annex](spec/14-oracle-dialect.md) is written as a decision list.
Most of it is now decided and live-verified; transport security and install
atomicity are not.

**Decided: the engine floor is Oracle 12.2.** This one could not be left open,
because the generator had already assumed an answer. Oracle identifiers were
**30 bytes before 12.2** and 128 after, so the shared 63-byte budget is legal on
12.2+ and *silently truncating* below it — which would collapse distinct table
names into one, exactly the collision the identifier budget exists to prevent.
The port had inherited the constant without inheriting a reason (**F-09**).

**Decided and live-verified:**

| Question | Answer |
| --- | --- |
| **`VARCHAR2` vs `CLOB`** | `VARCHAR2` maxes at 4000 bytes; longer values are `CLOB`, indexed and compared through the `U1`–`U10` bounded/digest adjunct pair — a plain `CLOB` cannot be indexed or `=`-compared at all. |
| Namespaces | Three Oracle **users**, one per version — and they MUST be **uppercase and unquoted**. Oracle folds an unquoted `CREATE USER` to uppercase for session identity regardless of how the map's schema is spelled; a lowercase schema fails `ORA-01031` against every statement (`M14.5`). |
| `Bool` | `NUMBER(1)` + `CHECK`, binding as `i64` 0/1 — including in search predicates, which MUST NOT bind the string `"true"`/`"false"` (`ORA-01722`, `M14.34`). |
| `Timestamptz` / `Date` | `TIMESTAMP(6)` / `DATE` with typed Oracle binds to avoid implicit conversions under session NLS settings (`M14.34`). |
| `ords` | `RAW(255)` holds the shared ordinal path (`M14.13`). |
| Idempotence | `init` checks the stored checksum and search readiness. A completed, ready installation with the same checksum needs no DDL (`G2.5`). |
| Erasure flag | The store sets and clears `CLIENT_INFO` around the history delete. Monitoring tools can also write this session field (`M14.29`). |
| A driver | The `oracle` crate (ODPI-C/OCI), synchronous, wrapped in `spawn_blocking`. Runs on arm64: `gvenzl/oracle-free:23-slim-faststart` boots in ~13 seconds. |

**Still open:**

| Question | Why it is not mechanical |
| --- | --- |
| `TextC` | Collation and `NLS_SORT`; note `CHAR` is blank-padded (`M14.10`). |
| Install atomicity at scale | Oracle commits DDL implicitly. Upgrades support resumption after partial failure (`M14.18`, `M14.35`). |
| Transport security | Oracle Net encryption and/or TLS; undecided (`O10.7`, `M14.22`). |

## Live verification and limits

The store tests check snapshot reads, racing updates, log and error redaction,
upgrades and backfill. For two unguarded first creates of the same id, one
can fail on the primary key because there is no history row to lock
(`M14.42`). Concurrency conformance (`T11.6`) remains partial.

## Documentation

- [`spec/index.md`](spec/index.md) — this port's spec index; the normative core
  is shared at [`../spec/`](../spec/databases/index.md).
- [`spec/14-oracle-dialect.md`](spec/14-oracle-dialect.md) — the decision list.
- [`../spec/conformance-matrix.md`](../spec/databases/conformance-matrix.md) — what this
  port actually satisfies.
- [`../doc/tutorial-06-porting.md`](../doc/tutorial-06-porting.md) — the porting
  guide, written partly from this port's mistakes.
- [The Oracle book](book/src/SUMMARY.md) covers storage, search and operations.
- [`plan.md`](plan.md) · [`tasks.md`](tasks.md) · [`CHANGELOG.md`](CHANGELOG.md)

## License

`MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0` —
your choice of any one of the seven; the reasoning and full texts are in
the repository's [LICENSE.md](../LICENSE.md) and [LICENSES/](../LICENSES/).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
