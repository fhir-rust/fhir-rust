# fhir-sqlite-store

The storage layer: driver, transactions, search, and the tamper-evident audit chain.

Part of **`fhir-sqlite`**, which stores FHIR® R3, R4 and R5 resources in SQLite 3 as real relational tables — typed columns, and child tables tied to their resource by foreign keys — and gives them back losslessly.

## Install

```toml
[dependencies]
fhir-sqlite-store = "0.4.0"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

## Quick start

A complete program that asserts each step is in
[`examples/quickstart.rs`](examples/quickstart.rs):
`cargo run -p fhir-sqlite-store --example quickstart`.

```rust
use std::sync::Arc;
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};

// SQLite needs no server, and the map is compiled in.
let map = Arc::new(fhir_sqlite_map::RelMap::bundled("r5")?);   // compiled in
let store = SqliteStore::open("clinic.sqlite", map).await?;
store.init("r5-baseline").await?;          // ~7,400 tables, one transaction

let patient = serde_json::json!({
    "resourceType": "Patient", "id": "example",
    "name": [{ "family": "\u{c6}r\u{f8}" }], "birthDate": "1974-12"
});
store.put(&patient, &Audit::cli()).await?;

let back = store.get("Patient", "example").await?.unwrap();
assert_eq!(back, patient);                 // losslessly, including "1974-12"

// Accent- and case-insensitive by construction: "aero" finds "\u{c6}r\u{f8}".
let hits = store.search("Patient", &[("name".into(), "aero".into())], 50, 0).await?;
```

## What is implemented

all core reads and writes, `transact` / `transact_audited` (one `BEGIN IMMEDIATE` transaction across all ops), `conditional_create`/`conditional_delete`, `emit_checkpoint`, `chain_witness`, `resign_history`, erasure and audit verification.

Store-level `export` remains unimplemented (`fhir-axum` serves async `$export`) — see the [conformance matrix](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/conformance-matrix.md) for the operation-by-operation table.

## Operations

| Group | Methods |
| --- | --- |
| Schema | `init`, `upgrade`, `installed_checksum`, `backfill_norm`, `table_count`, `drop_schema` |
| Read/write | `put`, `get`, `delete`, `history`, `vread` |
| Search | `search`, `search_full`, `search_page` (cursor) |
| Audit | `log_access`, `verify_audit`, `history_canon` |

## Testing

133 unit and integration tests, none needing a server — which is also the caveat: most guarantees here are database guarantees.

`cargo test` passing means less than it looks. Most of what this layer
guarantees is a *database* guarantee — snapshot isolation, row locks, the
append-only trigger, index-using search plans — and none of it is exercised
without a server. The live suite is the real gate.

## Trust boundary

These are components, not certified systems.

| Guaranteed here | Your deployment must provide |
| --- | --- |
| Attribution on every write | Authentication |
| A disclosure record on every read | Authorization, scopes, consent |
| Tamper-evident history (SHA-256 + SHA3-256, optional HMAC) | TLS termination |
| Append-only history enforced in the database | Rate limiting per identity |
| Erasure that leaves a verifiable tombstone | Terminology validation |
| No PHI in logs at default level | Everything else a certified system needs |

They cannot make a deployment compliant; they are built so as not to be the
reason one cannot be.

## Further reading

| | |
| --- | --- |
| [Port README](../../README.md) | this engine's overview, quick start, and trust boundary |
| [Dialect annex](../../spec/14-sqlite-dialect.md) | every declared departure from the shared core, by number |
| [Specification](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/index.md) | the normative core, shared by all six ports |
| [Conformance matrix](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/conformance-matrix.md) | what each port actually satisfies today |
| [Audit register](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/audit.md) | every known divergence, with evidence |

## Status, honestly

A conformance level is a claim about what has been **verified for this port**,
not about what its code contains. This crate is part of a port at
**Store** level: native store; 112 tests including concurrency, redaction, round-trip-by-type and upgrade+backfill, none of which need a server.

The conformance matrix is the document to trust — a README, a book chapter, and
a `tasks.md` checkbox have all been wrong in this repository before.

## License

`MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0` — you choose.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
