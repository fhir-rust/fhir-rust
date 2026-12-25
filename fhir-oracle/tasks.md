# fhir-oracle — work breakdown

**Conformance level: Store (`C0.8`).** This file lists what has been done in
*this port* and what has not. Nothing here is inherited.

## Why this file was rewritten

Until 2026-08-03 this was `fhir-mysql/tasks.md` with the crate name
substituted. It ticked off a store, a CLI, a REST server, and 40-odd hardening
milestones, citing acceptance runs against **MySQL 8.4** — an engine this port
has never provisioned. None of that work exists here, and a `[x]` asserts it is
finished, which is a stronger claim than the READMEs made before **F-01** fixed
them. Recorded as [`audit.md`](../spec/databases/audit.md) **F-27**, class 2.

The old file is not preserved. It described another port's history; there is
nothing in it to recover.

## What exists

The generator and the in-memory engine are **shared** across all six ports and
are as correct here as anywhere (`X15.1`). They are listed because they work,
not because this port did them.

- [x] **Workspace.** Three crates — `fhir-oracle-map`, `-gen`, `-store`. No CLI
  crate, no server crate; none of the six ports has either (`C0.17`, `C0.18`).
- [x] **Spec ingestion and relational map.** Shared `gen/`: R3, R4 and R5
  definitions compile to a `RelMap`.
- [x] **Shred and reconstruct.** Shared. The full example corpus round-trips
  **in memory** — 1,664 R3, 2,911 R4, 2,824 R5, 0 failures.
- [x] **Committed map assets.** `regen-assets` plus the `G2.2` drift gate.
- [x] **Search-parameter compilation.** Shared, including the `U1`–`U13`
  adjunct channel this port needs because it cannot index its unbounded text
  type (`TEXT_ADJUNCTS = true`).
- [x] **DDL emitter.** The full R5 install on Oracle 26ai produced zero
  invalid objects (**F-08**). Live tests cover a sampled install in
  `crates/fhir-oracle-map/tests/main/oracle_ddl.rs` (**F-51**) and a
  Patient and Observation schema in `tests/main/oracle_store.rs`.
- [x] **A store.** `crates/fhir-oracle-store/src/` implements `connect`,
  `init`, `put`, `get`, `delete`, `history`, `vread`, `verify_audit`, `purge`,
  `log_access`, `search`/`search_full`/`search_page` — connected to a live
  `gvenzl/oracle-free:23-slim-faststart` for the first time 2026-08-04
  (**F-68**). The first seven tests passed.
- [x] **A database driver.** The `oracle` crate (ODPI-C/OCI), synchronous,
  wrapped in `spawn_blocking`. Needs Oracle Instant Client on the host at
  connection time (not build time) — a direct, no-login download for macOS
  arm64; see `scripts/db.sh`'s header comment.
- [x] **Write through the schema by this port**, live: `put`/`delete`
  exercised in every `tests/main/oracle_store.rs` run against a real database, not
  by hand.

- [x] **Snapshot reads** (db:R4.5, M14.19). Oracle 26ai Free 23.26.2.0.0
  passed the live post-install and reader/writer regression on 2026-11-19.
  Removing serializable isolation produced a torn read.

- [x] **Concurrent updates** (`H5.4`). On 2026-12-25 the live Oracle Free run
  verified consecutive versions and an intact audit chain for successful
  writers in `tests/main/oracle_store.rs`. Guarded updates produced one
  winner. The first-create limit in `M14.42` keeps `T11.6` partial.
- [x] **Redaction** (`T11.7`). On 2026-12-25 all three cases in
  `tests/main/redaction.rs` passed, including the live checks of captured
  traces and rejected writes.
- [x] **`path` to `VARCHAR2(path_bound CHAR)`** (`M14.38`, `U12a`) —
  *done 2026-08-10* (**F-47** steps 3 and 5). Fresh installs bounded by
  `create_table`; existing installs converted by `upgrade`
  (`convert_path_columns`: a catalog-driven add-copy-drop-rename state
  machine, rerun-safe per `M14.35`, data pre-check, widening additive,
  narrowing refused). Doing it surfaced and fixed **F-85** — root-level
  extensions were uninsertable (`ORA-01400`); bounded `"path"` is now
  nullable, NULL = the empty path (`M14.39`). Live-verified: 84/84 serial
  incl. `tests/main/root_extension.rs` and a real partial-failure rerun;
  mutation-checked. `U12` holds for `path` here; matrix flipped,
  **F-47 closed**.
- [x] **`upgrade` / `backfill_norm`** — *done 2026-08-09* (**F-15**'s last
  port, **F-47** step 1). Diffs the stored map asset, applies resumable DDL
  (`M14.35`), chunks the meta asset past `ORA-01461` (`M14.36`), backfills
  by ROWID keyset because a `CLOB` source cannot be value-compared
  (`M14.37`). Verified live in `tests/main/upgrade.rs` and mutation-checked
  (skipping the backfill fails the seeded-patient search).
- [ ] **A transport-security decision** (`O10.7`, `M14.22`) — the live tests
  connect over a plain local port with no encryption configured either way.
- [x] **A live CI gate.** `.github/workflows/fhir-oracle-ci.yml` runs the store
  suite live against `gvenzl/oracle-free:23-slim-faststart` with
  `FHIR_ORACLE_REQUIRE_DB=1` (green on hosted CI at `e924fff`, `O10.12`), and
  `scripts/db.sh` provides the local gate.

## Remaining work

- Verify recovery from a partial installation at full scale (`M14.18`).
- Add store benchmarks.

The [HTTP service](../fhir-axum/README.md) mounts the Oracle store. The
port remains a library (`C0.17`, `C0.18`).

The [conformance matrix](../spec/databases/conformance-matrix.md) is the status
document to trust. This file is a plan; it is not evidence (`C0.9`).
