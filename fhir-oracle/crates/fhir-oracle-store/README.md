# fhir-oracle-store

The storage layer for `fhir-oracle` — live-verified at Store level.

Part of **`fhir-oracle`**, which stores FHIR® R3, R4 and R5 resources in Oracle Database as real relational tables — typed columns, and child tables tied to their resource by foreign keys — and gives them back losslessly.

> **What works,** tested against a real server: `connect`, `init`, `put`, `get`,
> `delete`, `history`, `vread`, `search`, `verify_audit`, `purge`, `log_access`, `upgrade` and `backfill_norm`.
> A read is one snapshot (`R4.5`, `M14.19`). It needs Oracle Instant Client.
> Conditional create and delete, `transact_audited` and `history_page` exist since
> 0.7.5; `get_all`, `refs_of` (for `_include`) and `access_log_for` since 0.7.6.
>
> **What is missing:** a decision on encrypting the connection (`M14.22`).

## What is here

Five source files — `oracle.rs` (the store), `oracle_search.rs` (the search
query builder), `pool.rs` (connection pooling via the `oracle` crate's own
`oracle::pool`), plus `lib.rs` and the shared `chain.rs`. `oracle::Connection`
is synchronous (it wraps ODPI-C/OCI), so every public method wraps its body in
`tokio::task::spawn_blocking` — the same shape `fhir-sqlite` uses for
`rusqlite`.

Getting this store to actually run, for the first time, live, found and fixed
five real defects — see the module docs in `oracle.rs`/`oracle_search.rs` and
`audit.md` **F-68** for the full account: Oracle's username case-folding
requiring an uppercase schema, a double schema-qualification bug, a
timestamp-binding bug, and a boolean bound as text in token search, plus the
post-DDL `READ ONLY` failure (`ORA-01466`).

## Why it is published anyway

The [dialect annex](../../spec/14-oracle-dialect.md) records supported
operations and verification gaps at Store level.

## Tests

One live suite, `tests/main.rs`, against a real Oracle; no test is ignored. It
covers racing writers, reads during writes, redaction, upgrades and damaged data.
Run with `--test-threads=1`, because the tests share schemas.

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
| [Dialect annex](../../spec/14-oracle-dialect.md) | every declared departure from the shared core, by number |
| [Specification](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/index.md) | the normative core, shared by all six ports |
| [Conformance matrix](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/conformance-matrix.md) | what each port actually satisfies today |
| [Audit register](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/audit.md) | every known divergence, with evidence |

## Status, honestly

A conformance level is a claim about what has been **verified for this port**,
not about what its code contains. This crate is part of a port at **Store**
level (`C0.8`). Not **Reference**, for the operations missing above.

The conformance matrix is the document to trust — a README, a book chapter, and
a `tasks.md` checkbox have all been wrong in this repository before.

## License

`MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0` — you choose.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
