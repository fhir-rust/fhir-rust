# Operations

This chapter used to describe an HTTP server — health/ready endpoints,
Prometheus metrics, request timeouts, graceful shutdown. **None of that
exists in this crate.** fhir-oracle is a library (`C0.17`, `C0.18`); if you
want those concerns, they belong to whatever process embeds this store, or
to [`fhir-axum`](https://github.com/fhir-rust/fhir-rust/tree/main/fhir-axum)
if you mount a store behind HTTP. What follows is what the library itself
actually does.

## Connecting

`OracleStore::connect(user, password, connect_string, map)` builds a
connection pool via the `oracle` crate's own `oracle::pool::Pool` (Oracle
Instant Client's session pooling, not a hand-rolled one). Every method on
`OracleStore` is `async` but the driver itself is synchronous — it calls
into ODPI-C, which calls into OCI, which blocks the OS thread on network
I/O — so every method wraps its body in `tokio::task::spawn_blocking`.

## Installation and upgrades

Use `store.init(checksum)` for a fresh schema. Read the installed checksum
with `store.installed_checksum()`. Repeating `init` does not compute a
migration.

For an existing installation, connect with the new map and call
`store.upgrade(checksum, false)`. The store compares the installed map
asset with the new one. It refuses destructive changes with this setting
and reports a missing map asset or column type change for manual review.

Oracle commits each DDL statement implicitly. A failed upgrade can leave
some changes applied. Correct the cause and rerun the upgrade to resume
(`M14.35`). The upgrade also backfills folded search columns. The separate
`store.backfill_norm()` operation resumes that work using pages ordered
by ROWID (`M14.37`).

## Concurrent reads and writes

For an existing id, `put`, `delete` and `purge` lock the latest history row
before the current row. The live store tests check that successful racing
updates produce consecutive versions and a verifiable audit chain. Guarded
writers racing on the same version have one winner.

Two first creates have no history row to lock. One unguarded create can
fail on the primary key. A guarded create reports the version conflict
(`M14.42`).

`get` uses one serializable transaction for the root and child table queries
(`db:R4.5`). The live reader/writer test verified whole resource versions on
Oracle 26ai Free 23.26.2.0.0 and exercised the first read after installation.
See the [dialect annex](../../spec/14-oracle-dialect.md).

## Erasure

`store.purge(rtype, id, audit)` deletes a resource's history and leaves a
tombstone, the same pattern every port uses. The append-only trigger that
would otherwise refuse any `DELETE`/`UPDATE` on history is bypassed for the
duration of the call via `DBMS_APPLICATION_INFO.SET_CLIENT_INFO` — Oracle's
nearest equivalent to a session variable — set immediately before the
delete and cleared immediately after, on the same connection, never assumed
to reset itself between pool checkouts (`M14.29`). Monitoring tools can
also write this shared field.

## Audit

`store.log_access(record)` writes a disclosure row to
`"<schema>"."fhir_oracle_access_log"`; `store.verify_audit()` recomputes the
SHA-256 and SHA-3-256 chains over history and reports any break. Both are
live-tested (`disclosures_are_recorded`,
`history_vread_delete_and_verify_audit`). An optional HMAC signing key can
be supplied via `OracleStore::with_chain_keys`, a builder method — there is
no CLI flag for it, because there is no CLI. `chain_witness`,
`emit_checkpoint` and `resign_history` are described in
[the trust boundary](trust-boundary.md).

## Backup

A fhir-oracle store is plain Oracle underneath: RMAN backups, Data Guard for
a standby, flashback or RMAN point-in-time recovery. None of that is
`pg_dump` or PostgreSQL PITR, which this chapter claimed for every port
until 2026-08-03 (audit **F-56**).

One Oracle-specific note: a version namespace here is a **user** (`M14.5`),
so a backup scope is a user's objects rather than a schema inside a
database — plan RMAN/export scripts accordingly.

A 2026-11-19 recovery drill on Oracle 26ai Free 23.26.2.0.0 exported a keyed
R5 Patient slice with Data Pump (`SCHEMAS=R5`, `DIRECTORY=DATA_PUMP_DIR`,
`EXCLUDE=STATISTICS`). Recovery recreated the R5 user and its documented grants
before running `impdp` with `SCHEMAS=R5 EXCLUDE=USER`; without `EXCLUDE=USER`,
Data Pump reports the deliberately pre-provisioned account as `ORA-31684`.
The 2,998,272-byte export reached its first restored read in 11.62 seconds and
preserved both resource versions, disclosure attribution, the installed map
checksum, search behavior, and keyed audit verification. A deletion made after
the export was absent. This verifies logical recovery of a Patient slice, not
RMAN, point-in-time recovery, or the full R5 map (audit **F-104**).
