# Conformance matrix

Non-normative. This records **what is true today**, per port, against the
[normative core](index.md). It is the document `C0.9` requires a conformance
claim to be justified against, and step 4 of §13's audit procedure.

Measured 2026-07-31 by reading each port's `store` crate surface, `ddl.rs`
binding, test directory, and CI configuration; refreshed after the same day's
audit-remediation pass, and again 2026-08-06 (**F-74** — nine cells had gone
stale against the code, most in the "the former scaffolds have no store"
direction).

Test counts below name their unit explicitly: a bare number is the port's
**store crate** unless it says whole-port. (An earlier revision mixed the two
without saying so: mysql/mariadb "102" is whole-port — gen 13 + map 49 +
store 40 — while mssql "33" and oracle "7" are store-crate counts.)

Where this file and a README disagreed, this file was right — that was
[`audit.md`](audit.md) **F-01**, now fixed, so the six READMEs should agree with
this table. If one does not, the README is the defect.

## Hosted CI

Checked the six live jobs for commit `404a4ce` on 2026-12-15. These are
the store integration tests (`tests/main`) on 2026-12-13. The separate
build jobs can skip server tests and are excluded from these counts.

| Port | Engine in CI | Store tests passed | Run |
| --- | --- | --- | --- |
| `fhir-postgresql` | PostgreSQL 19 | 82 | 49172782516 |
| `fhir-sqlite` | bundled SQLite | 104 | 49172782617 |
| `fhir-mysql` | MySQL 8.4 | 85 | 49172782577 |
| `fhir-mariadb` | MariaDB 11.4 | 83 | 49172782581 |
| `fhir-mssql` | SQL Server 2022 | 68 | 49172782700 |
| `fhir-oracle` | Oracle Database Free 23 | 73 | 49172782606 |

None failed or was ignored.

On 2026-12-15 [SQL Server 2022](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704404/job/152161634479)
passed all 69 integration tests at `d68f1ba`. The additional test checks
that a failed install identifies the failing statement and leaves the
checksum unset ([F-166](audit.md#f-166)).

## Conformance level

Per `C0.8`. The level is a claim about what has been **verified for that port**,
not about what its code contains.

| Port | Level | Basis |
| --- | --- | --- |
| `fhir-postgresql` | **Reference** | full store. Live PostgreSQL 18 gate **re-run 2026-08-03**: 1,200 live corpus round-trips (400 per release), 0 failures. Until **F-55** that gate could not resolve its inputs at all — `db.sh` pointed at the ancestor project's path — so the live half of this level had no evidence in this repository |
| `fhir-sqlite` | **Store**, nearing Reference | native store; full offline test suite incl. concurrency, redaction, round-trip-by-type, upgrade+backfill, and atomic `transact` / `transact_audited` inside `BEGIN IMMEDIATE` (none needing a server); store-level `export` unimplemented (`fhir-axum` serves async `$export`). A boolean-token search defect (`active=true` silently matching nothing — SQLite's TEXT/INTEGER affinity rule never converts the word `"true"`) was found and fixed 2026-08-04, **F-71**, adding one test; `get_all` single-snapshot reconstruction (**F-163**) fixed 2026-12-08 |
| `fhir-mysql` | **Store** | native store + search; **102** tests incl. round-trip-by-type, concurrency, redaction, upgrade+backfill and the new live TLS suite, green against live MySQL 8.4 (measured 2026-08-03). The corpus links this rests on could not resolve until **F-55**. **F-90** (2026-08-10): the *full* schema did not install on stock InnoDB — the widest `value[x]` tables exceeded the row-size limit; fixed at the shared generator 2026-08-11 (`G2.6a` byte-aware split) and live-verified the same day: full R3/R4/R5 installs green, and the port's whole workflow — including the store suite's first-ever CI execution (F-91) — green |
| `fhir-mariadb` | **Store** | native store + search; same suites, **102** tests, green against live MariaDB 11.4 (measured 2026-08-03). The corpus links this rests on could not resolve until **F-55**. **F-90** (2026-08-10): the *full* schema did not install on stock InnoDB — the widest `value[x]` tables exceeded the row-size limit; fixed at the shared generator 2026-08-11 (`G2.6a` byte-aware split) and live-verified the same day: full R3/R4/R5 installs green, and the port's whole workflow — including the store suite's first-ever CI execution (F-91) — green |
| `fhir-mssql` | **Store** | native store + search; **36** tests (13 `mssql_store.rs`, 2 `concurrency.rs`, 2 `redaction.rs`, 6 `roundtrip_types.rs`, 1 `ssl_live.rs`, 12 `upgrade.rs`) green against live `azure-sql-edge`, **0 ignored** (measured 2026-08-10; store **F-65**, `upgrade.rs` closing this port's share of **F-15**, its last three tests F-47 step 4's `path` conversion). `M3.15`/`M3.16`/`M3.17`/`M3.18`/`H5.4`/`R4.5` all now live-verified where they were previously untested or, for `R4.5`, briefly confirmed violated before being fixed in a same-day follow-up pass. `upgrade` is one transaction (`M14.35`) — T-SQL DDL is transactional, unlike MySQL/MariaDB, so a failed upgrade rolls back rather than half-applying. No `conditional_create_audited` or `transact_audited` |
| `fhir-oracle` | **Store** | Native store and search. The 2026-11-19 run on Oracle 26ai Free 23.26.2.0.0 passed all **25** store integration tests (8 in `oracle_store.rs`, 16 in `upgrade.rs`, 1 in `root_extension.rs`). The suite covers snapshot reads (`M14.19`, **F-68**) and upgrade/backfill (**F-15**). The December live job also exercised racing writers and concurrent `search_page` reads. |

`fhir-mssql` moved from Scaffold to Store in the same pass that gave it a
store at all: `search`/`search_full`/`search_page` were built and live-tested
alongside the existing `put`/`get`/`delete`/`history`/`vread`/`verify_audit`/
`purge`/`log_access`, and five real defects surfaced by running that work live
were fixed (`F-65`) — a cross-column collation conflict that broke every
chained reference search, `verify_audit` never checking the keyed tag it
wrote, `connect` returning `Ok` for an unreachable server, `purge`
double-counting erased versions, and a torn read under concurrent writers
(`R4.5`). The last of those needed two tries: `READ_COMMITTED_SNAPSHOT` alone
was tried live first and did not stop the torn read, and `SET TRANSACTION
ISOLATION LEVEL SNAPSHOT` (backed by a dedicated database, since `master`
refuses the option) is what actually did. `C0.9` requires the level be
justified by tests that *ran*: all of the above did, and the live suite is
green with nothing `#[ignore]`d.

`fhir-oracle` moved from Scaffold to Store the same way: **F-66** had recorded
a store that compiled but had never connected to a database, on the honest
grounds that no Instant Client existed on this host. That blocker is gone —
Oracle Instant Client for macOS arm64 downloads directly, no login required —
and running the store live against `gvenzl/oracle-free:23-slim-faststart`
found four real defects no amount of reading would have surfaced (**F-68**):
Oracle folds an *unquoted* username to uppercase for session identity
regardless of how `CREATE USER` quoted it, so a lowercase schema
(`M14.5`'s "three users" decision, as written) made every DDL statement
`ORA-01031` against a session that was really `"R5"` — fixed by creating
users unquoted and setting the map's schema to match, uppercase; a
speculative `SET TRANSACTION READ ONLY` for `R4.5` (`M14.19`) turned out to
fail with `ORA-01466` immediately after DDL on the same session,
reproduced with a minimal probe, and was removed.
`R4.5` was open until the 2026-11-19 serializable transaction fix; two
`insert_row` call sites double-qualified the schema (`ORA-00926`, from
passing an already-qualified table string alongside a separate schema
argument); and timestamp/date columns bound as plain strings relied on
Oracle's session `NLS_TIMESTAMP_FORMAT` rather than ISO 8601
(`ORA-01843`), fixed by binding real `chrono` types instead. A fifth defect —
token search binding the string `"true"` against a `NUMBER(1)` boolean
column (`ORA-01722`, Oracle does not coerce `'true'`/`'false'` to a number
the way SQL Server/MySQL do) — was found by the same live test suite and
fixed by adding an `i64` bind path (`Bind::I64`) used whenever the target
column is `ColTy::Bool`.

## Store operations

`•` implemented · `~` implemented with a stated limitation · `—` absent

| Operation | pg | sqlite | mysql | mariadb | mssql | oracle | Notes |
| --- | :-: | :-: | :-: | :-: | :-: | :-: | --- |
| `init` | • | • | • | • | • | • | |
| `init --upgrade` | • | • | • | • | • | • | |
| `put` | • | • | • | • | • | • | |
| `put_audited` | • | • | • | • | • | • | |
| `get` | • | • | • | • | • | • | |
| `delete` | • | • | • | • | • | • | |
| `delete_audited` | • | • | • | • | • | • | |
| `delete_expected_audited` (`H5.4c`) | • | • | • | • | • | • | |
| `history` | • | • | • | • | • | • | |
| `history_page` (type/system) | • | • | • | • | • | • | added 2026-08-10 for `fhir-axum`'s `SV2.17`; merged per-type history, newest first, `_since` at-or-after. pg's landed with the multi-port wiring (`SV1.10`), live-tested. sqlite's `_since` dropped same-day versions until 2026-11-26 (**F-105**) |
| `vread` | • | • | • | • | • | • | |
| `search` / `search_full` | • | • | • | • | • | • | |
| `search_page` (cursor) | • | • | • | • | • | • | |
| search: reference target type (**F-108**) | • | • | • | • | • | • | `Observation.patient` allows Patient and Group in R3 and only Patient in R4 and R5. R5 HTTP tests and isolated mutations verified on all six engines (2026-12-29) |
| search: unsupported modifier refused (**F-109**) | • | • | • | • | • | • | Unsupported modifiers including `:not` return HTTP 400. Same R5 HTTP and mutation coverage as F-108 |
| search: number/quantity `eq`/`ne` at query precision (**F-110**) | • | • | • | • | • | • | `5.0` means `[4.95, 5.05)`. Ordering prefixes and exponent notation unchanged. Same R5 HTTP and mutation coverage as F-108 |
| minimum cardinality enforced at write (V9.1, **F-111**) | • | • | • | • | • | • | shared shredder, 2026-11-27; each port's full live suite green (pg 18 only after CI caught its corpus test; mssql on `azure-sql-edge`) Contained, inline and spilled subtrees are not checked; no inventory of existing rows |
| `transact_audited` | • | • | • | • | • | • | |
| `conditional_create` | • | • | • | • | • | • | |
| `conditional_delete` | • | • | • | • | • | • | |
| `status` (live, deleted or unknown) | • | • | • | • | • | • | |
| `get_versioned`, `get_all`, `refs_of`, `access_log_for` | • | • | • | • | • | • | |
| `log_access` | • | • | • | • | • | • | |
| `verify_audit` | • | • | • | • | • | • | |
| `purge` (erasure) | • | • | • | • | • | • | |
| `emit_checkpoint` | • | • | • | • | • | • | |
| `chain_witness` | • | • | • | • | • | • | |
| `resign_history` | • | • | • | • | • | • | |
| `backfill_norm` | • | • | • | • | • | • | |
| `export` | — | — | — | — | — | — | |

The `init --upgrade`/`backfill_norm` rows are complete as of 2026-08-09:
`fhir-oracle`, the last `—`, now has both — `tests/upgrade.rs`, 9 live
tests; see this port's paragraph below and **F-15**, now closed on all six.

`put_audited` and `delete_audited` have their own rows as of 2026-08-06: an
earlier revision folded each into one cell with its plain sibling and showed
the union as `•` for all six, while the `_audited` variants existed only in
`fhir-postgresql` and `fhir-sqlite` (**F-74**). The other four have them since
2026-12-25: `guarded_writes.rs`, live on each engine. (`search_page`'s pg cell was briefly challenged
during the same audit on the theory that pg pages by offset only — checked
against the code, `search_page` takes `after_id: Option<&str>`, a keyset
cursor for the default id ordering, so `•` stands.)

`fhir-mssql` is `•` in both rows as of this revision, closing this port's share
of **F-15**: `MsSqlStore::upgrade`/`backfill_norm` diff the installed map asset
against the current one, apply the DDL, and backfill folded search columns,
live-verified against `azure-sql-edge` by `tests/upgrade.rs` (9 tests). Until
this revision every statement of the upgrade DDL itself was rejected by SQL
Server — MySQL's `ADD COLUMN` spelling (**F-25**), and a `NOT NULL` column with
no default added to tables that by definition have rows (**F-26**). Both were
fixed and unit-tested at the map layer but had never been executed against a
server; this revision is what finally executed them, live, for the first time.
Two more defects surfaced doing it, neither anticipated by the DDL emitter's
own unit tests: `DROP TABLE` on a table a live `FOREIGN KEY` still references
fails with error 3726 regardless of destructive-table drop order (fixed by
ordering children before their base table, `M14.36`), and this port's `init`
previously stored only a bare `checksum`, not the map asset an upgrade needs to
diff against — now fixed to store `map_asset`/`fhir_version` alongside it.
Unlike `fhir-mysql`/`fhir-mariadb`, the DDL apply is one transaction: SQL
Server's DDL is transactional, so a failed upgrade rolls back rather than
half-applying (`M14.35`).

`fhir-oracle` is `•` in both rows as of 2026-08-09 — the last port, fully
closing **F-15** (and **F-47** step 1): `OracleStore::upgrade`/
`backfill_norm`, live-verified by `tests/upgrade.rs` (9 tests,
mutation-checked — skipping the backfill makes the seeded patient unfindable
by their own name). Three things are this engine's own, now normative in its
annex: the upgrade is **resumable rather than transactional** — Oracle has no
transactional DDL, so every statement is wrapped to tolerate having already
run and the recovery for a partial upgrade is rerunning `upgrade` (`M14.35`,
the third answer after mssql's one-transaction and mysql's reported-partial);
the ~1 MB map asset cannot bind as one string (`ORA-01461`) and is stored as
chunked meta rows (`M14.36`); and the backfill pages by ROWID keyset because
a `CLOB` source column can be neither `DISTINCT`ed nor `=`-compared
(`ORA-00932`/`ORA-22848`, `M14.37`) — the values-based loop the other five
ports share is illegal here.

`fhir-sqlite`'s `transact` and `transact_audited` execute FHIR® transaction
Bundles sequentially inside one `BEGIN IMMEDIATE` write transaction (`M14.19`,
`M14.19a`), rather than compensating on failure: readers never observe a
half-applied bundle, a failed check or shred rolls back cleanly on drop, and
`get_all` reads all targets under one deferred WAL snapshot (**F-163**).

`fhir-mssql`'s `get` is `•`: `R4.5` was confirmed violated under concurrent
writers by a live torn read, then fixed in a same-day follow-up pass — see
`M14.25` and **F-65**. `put`/`delete` were always `•`: the requirement they
carry, `H5.4` write serialization, was live-verified from the start (8 of 8
racing writers got distinct consecutive versions and a chain that still
verifies); it was specifically the multi-statement *read* that tore.

`fhir-oracle`'s `get` is `•` with one serializable snapshot per resource
(`M14.19`). Oracle 26ai Free verified reads immediately after install and
during concurrent writes. The Oracle `search_cursor` suite calls
`search_page` directly with ascending and descending cursors and checks that
a page agrees with its total under concurrent writes. The writer test in
`tests/main/oracle_store.rs` requires a majority of eight writers to succeed,
consecutive versions for successful writes, matching history and a valid
chain. It allows some refusals, so `T11.6` remains partial.

## Core requirements

`•` satisfied · `~` partially · `!` violated · `?` unverified · `—` not applicable

| Requirement | pg | sqlite | mysql | mariadb | mssql | oracle | Note |
| --- | :-: | :-: | :-: | :-: | :-: | :-: | --- |
| `S1.1` three FHIR versions | • | • | • | • | • | • | assets committed for r3/r4/r5 in all six |
| `S1.4` engine floor declared | • | • | • | • | • | • | mssql 2016 (`M14.3`), oracle 12.2 (`M14.2`) — F-09 fixed |
| `G2.1`–`G2.3` generation | • | • | • | • | • | • | `gen/src` identical across ports |
| `G2.4` identifier budget | • | • | • | • | • | • | 63 everywhere; now justified on Oracle by the 12.2 floor |
| `G2.5` idempotent install | • | • | • | • | ? | ? | staged-schema on pg. The `•` for sqlite, mysql and mariadb was false until 2026-12-10: a second `init` failed (**F-166**). Fixed in five ports and live-tested in all five (mssql and oracle by the hosted jobs at `32e46cc`); their `?` is for atomicity at scale (`M14.27`, `M14.18`) |
| `M3.8` choice enforcement | • | • | • | • | • | • | one column per alternative, and `shred` refuses a second; `M3.8` amended 2026-12-16 so shredder write enforcement is normative (**F-167** closed) |
| `H5.4a`, `H5.4c` version-guarded write and delete | • | • | • | • | • | • | racing writers: one wins, the others get the version conflict (`concurrency.rs` on pg and sqlite, `guarded_writes.rs` elsewhere) |
| `H5.4f` time taken under the lock, never earlier than the previous version | • | • | • | • | • | • | **F-197**, **F-226**; live test on each engine |
| `H5.4b`, `H5.4d` conditional create and delete: one winner, only what matches, no empty criteria | • | • | • | • | • | • | `concurrency.rs` on pg and sqlite, `conditional_writes.rs` elsewhere; without the lock or the second search the race tests fail |
| `H5.4e` conditional create never replaces | • | • | • | • | • | • | owner resolution 2026-12-16: both postgresql and sqlite recreate a deleted id under `expected_version = 0` (`If-Match: W/"0"`) or `conditional_create` at `v + 1`, and answer `201` (`SV2.5a`); live id still refuses with `412` |
| `H5.4g` conditional create refuses another type | • | • | • | • | • | • | **F-230**; live test on each engine |
| `P6.2d` numeric sort | • | • | • | • | • | • | Live quantity ordering in `search_semantics`, SQLite `search_defects`, Oracle `search` ([F-115](audit.md#f-112-to-f-119)). This covers store search, not direct SQL on a text column. |
| `P6.2e` fractional-second bounds | • | • | • | • | • | • | `search_cursor::a_fractional_second_is_not_widened_to_a_whole_second` on every engine ([F-124](audit.md#f-120-to-f-131)) |
| `P6.2f` quantity system and code | • | • | • | • | • | • | `a_money_search_honours_its_system_and_code` exercises the implied ISO 4217 system ([F-133](audit.md#f-133)) |
| `P6.2g` escaped separators | • | • | • | • | • | • | `escaped_separators_are_literal` live-verified across all six engines (SQLite, PostgreSQL 19, MySQL 8.4, MariaDB 11.4, Azure SQL Edge, Oracle Free 23; [F-150](audit.md#f-150)) |
| `P6.2h` session time zone | • | • | ? | ? | ? | ? | PostgreSQL varies the session zone in date search and history tests ([F-153](audit.md#f-153), [F-154](audit.md#f-154)). SQLite is an embedded library and passes `search_defects::process_timezone_does_not_shift_date_search_or_sort_columns` under both `TZ=Pacific/Kiritimati` and `TZ=Pacific/Niue`. Cross-zone runs on the remaining four server ports remain unverified. |
| `P6.2i` partial point dates | • | • | • | • | • | • | `partial_precision_point_dates_cover_their_span` on every engine, including a time bound against a date ([F-157](audit.md#f-157)) |
| `P6.3c` negative count or offset refused | • | • | • | • | • | • | **F-171**. sqlite: integration test, 0.6.13. The other five: the same guard at the top of `build_search_sql`, which each store's `search` calls with the caller's values before taking a connection, so an offline unit test (`paging_tests`, mutation-checked) is the evidence; pg 0.6.11, mysql 0.6.11, mariadb 0.6.11, mssql 0.6.12, oracle 0.6.10, all released 2026-12-13 |
| `V9.1` primitive lexical rules on write | • | • | • | • | • | • | every type `V9.1a` lists (including full `instant`, extension `url`/primitive `value[x]`/nested extensions, and `contained` resources) is checked on write, by path (`lexical_rules.rs`, R3, R4 and R5; [F-190](audit.md#f-190), [F-217](audit.md#f-217)) |
| `M3.7` required-binding check (`V9.4`) | • | • | • | • | • | • | **F-172**, fixed 2026-12-13 in all six ports' shared core and amended 2026-12-16 so shredder write enforcement is normative (**F-176** closed; remaining scope limits stated in `V9.4b`) |
| `M3.7a`/`V9.4` bound codes checked on write | • | • | • | • | • | • | `gen/tests/main/required_bindings.rs` (`code`, repeating `code`, `Coding`, `CodeableConcept`; each check mutation-verified), identical in all six; the 7,399-example corpus passes it. Over HTTP: `fhir-axum`'s `a_code_outside_a_required_value_set_is_refused` (`422`). Stored rows are not re-checked (`V9.4a`); `V9.4b` records non-enumerable value sets and the subtrees stored as JSON; a `contained` resource has been checked since `0.9.0` (`a_contained_resource_is_checked_for_required_bindings`) |
| `db:R4.6` id syntax enforced on write | • | • | • | • | • | • | **F-173**, fixed 2026-12-12 in the shared shredder: `shred::tests::resource_id_must_match_the_fhir_id_production`, mutation-checked, identical in all six (released 2026-12-13). Ids stored before stay readable and deletable (`db:R4.6a`) |
| `M3.4a` `ords` domain | • | • | ~ | ~ | ~ | ~ | PostgreSQL (`smallint[]`) and SQLite (`TEXT`) have no 255-byte ceiling and round-trip 256/300-byte paths cleanly. MySQL (`M14.11`), MariaDB (`M14.11`) and SQL Server (`M14.14`) use `VARBINARY(255)`, and Oracle (`M14.14`) uses `RAW(255)`; all four refuse `>255`-byte ordinal images at shred time before SQL, naming resource and path ([F-177](audit.md#f-177)). Live-verified on all six engines (SQLite, PostgreSQL 19, MySQL 8.4, MariaDB 11.4, Azure SQL Edge, Oracle Free 23). |
| `M3.12` primitive extensions & element ids | • | • | • | • | • | • | Shared shred/reconstruct + 7,399-example corpus across all six, plus live store `_field` + null-padded array round-trip in all six suites (`store_api.rs`, `roundtrip_types.rs` on sqlite/mysql/mariadb/mssql, `integrity.rs` on oracle) |
| `M3.13` `contained` and `Resource` columns | ~ | • | • | • | • | • | `contained` round-trips through `_contained` in every port's store suite (`store_api.rs`, `roundtrip_types.rs`, `store_contract.rs`, `store_semantics.rs`, `store_paths.rs`, `integrity.rs`), and embedded `Resource` columns (`Parameters`/`Bundle`) in the corpus and sqlite (`roundtrip_types.rs`, `upgrade.rs`); pg stays `~` because `jsonb` (`M14.13`, `M3.6c`) can alter JSON number spelling |
| `M3.14` datatype cycle (`_deep`) | • | • | • | • | • | • | `Reference.identifier` / `Identifier.assigner` cycle spill into `_deep` and lossless reconstruction verified in all six ports' store suites |
| `M3.6a` `Numeric` not fixed-scale | • | • | • | • | • | • | Oracle binds `VARCHAR2(64 CHAR)`, not `NUMBER` (`M14.7`) — `NUMBER` would normalize `1.50` to `1.5` and break `M3.6` |
| `M3.6b` `TextC` binary NO PAD | • | • | • | • | • | • | Oracle binds `VARCHAR2`, not `CHAR` — `CHAR` is blank-padded (`M14.10`); the AL32UTF8 default collation is already byte-exact |
| `M3.6c` `Jsonb` not re-normalizing | ~ | • | • | • | • | • | Oracle binds `CLOB`, never its JSON type (`M14.12`): JSON re-normalizes, so the bytes read back would not be the bytes the chain signed. pg still binds `jsonb` (`M14.13`), but since **F-07** no digest depends on how it renders; it can still alter a value on the way *in* |
| `M3.15` audit envelope | • | • | • | • | • | • | mssql and oracle now both write and read it live (`disclosures_are_recorded`) |
| `M3.16` chain, two families | • | • | • | • | • | • | All six stores recompute SHA-256 and SHA3-256 via `verify_audit` (`0` breaks on clean history), and all six verify per-algorithm single-column tamper isolation (`T11.8`, `X15.11`) |
| `M3.16b` app-computed digest | • | • | • | • | • | • | **F-07** fixed — pg's pre-image is now Rust `canon.rs`. mssql and oracle both use the same shared `chain::preimage`/`link` |
| `M3.16c` checkpoint | • | • | • | • | • | • | all six ports implement `chain_witness` and emit `%witness` on `emit_checkpoint` (including after `purge` and `resign_history`), live-verified on PostgreSQL 19, SQLite, MySQL 8.4, MariaDB 11.4, Azure SQL Edge, and Oracle Free 23. Since 0.7.0 also after erasing a deleted resource, and with a pool of one ([F-187](audit.md#f-187)) |
| `M3.16d` re-sign | • | • | • | • | • | • | all six ports implement transactional `resign_history` (verifies chains first, refuses breaks, appends idempotently to `fhir_<port>_countersign`), live-verified across key rotation on all six engines. Before 0.7.0 a row without a signature was signed unchecked ([F-185](audit.md#f-185)) |
| `M3.17` append-only trigger | • | • | • | • | • | ~ | oracle: a forbidden `UPDATE` and `DELETE` were each refused on a live 26ai history table and a declared erasure then succeeded (`M14.29`) — verified by hand at first, then by `fhir-oracle-store`'s own erasure-escape path (`purge_erases_history_and_leaves_a_verifiable_hole`), and since **F-97** (2026-08-29) by a dedicated live test asserting the exact `ORA-20001`/`ORA-20002` errors and the declared-erasure escape hatch, on a synthetic table carrying the generator's real trigger (`TRUNCATE` was not refused until **F-215**, fixed in 0.7.1) — the *mechanism* is now thoroughly tested. Still `~` not `•`: that test drives the trigger directly, and no test yet drives a **store-mediated** forbidden delete (i.e. through `fhir-oracle-store`'s own API) and checks it surfaces the rejection correctly. mssql: live-verified — a raw `DELETE` on history is refused without the `SESSION_CONTEXT` erasure flag, `purge` succeeds with it. Before 0.7.0 sqlite let `INSERT OR REPLACE` through and pg `TRUNCATE` ([F-184](audit.md#f-184)) |
| `M3.18` erasure + tombstone | • | • | • | • | • | • | mssql and oracle: both have `purge_erases_history_and_leaves_a_verifiable_hole`, live. Before 0.7.0 a purge could miss a recreated row on mssql and oracle ([F-180](audit.md#f-180)), and sqlite left the erased bytes in the file ([F-183](audit.md#f-183)) |
| `R4.2` lossless round-trip | • | • | • | • | • | • | **F-42**: In all six ports on 2026-12-28, the map layer reconstructed 7,044 unchanged examples under normal write rules, 354 after relaxing cardinality and one after correcting its ID. The test separately asserts all 355 refusals. **F-20** — three ports broke on bool/int (mysql/mariadb also on dates, by panic); fixed and verified live on each. mssql had the same defect class (`cell_text`, `hist_entry`, `[ords]`), found and fixed before any store code shipped, and `roundtrip_types.rs` now guards it. The **live** round-trip through PostgreSQL is separate evidence and was unrunnable until **F-55**; by default it samples 400 files per release. The full PostgreSQL 19 run on 2026-12-28 reconstructed 7,039 resources, checked 357 refusals (354 cardinality, one ID and two decimals) and excluded three without IDs. Hostile values on all six live engines, 2026-12-23: two gaps, both fixed ([F-218](audit.md#f-218), [F-219](audit.md#f-219)); pg returns `1e2` as `100` (`M14.33`) |
| `R4.5` snapshot reads | • | • | • | • | • | • | **F-21** and **F-65** record the earlier port fixes. On Oracle 26ai Free 23.26.2.0.0 (2026-11-19), `get` used one serializable transaction (`M14.19`). The R5 Observation test passed immediately after schema installation and through 80 paired reads and writes on separate connections. Without serializable isolation, the first pair returned the old root status and the new child. |
| `R4.7` consumption audit | • | • | • | • | ~ | ~ | in shared `reconstruct.rs`; its error was flattened to a string on all three non-pg ports until **F-23**. mssql not separately re-examined this pass |
| `H5.4` serialized `version_id` | • | • | • | • | • | • | **F-24** — mysql/mariadb had no row lock (1 of 8 writers succeeded); now `FOR UPDATE`, 8 of 8. mssql: `WITH (UPDLOCK, ROWLOCK)`, live-verified 8 of 8. oracle: `SELECT … FOR UPDATE` (`M14.20` discharged in code, native Oracle locking syntax); `racing_writers_get_distinct_versions_and_a_verifiable_chain` passed in live job 49172782606. See the limits under `T11.6` Since 2026-12-23 mysql and mariadb take a named lock per id, so a `put` and a `purge` take turns (`H5.4b`, [F-196](audit.md#f-196), live) |
| `P6.1` params compile | ~ | ~ | ~ | ~ | ~ | ~ | The [bundled maps](../../doc/fhir-feature-support.md#compiled-search-parameters) agree across all six ports (2027-01-01). R3 compiles 1,342/1,362 resource and parameter pairs, R4 1,622/1,697 (all 668 tokens and all 199 strings) and R5 1,871/1,972; a parameter that would search only some of its elements is refused, `P6.1a`, **F-251** (including scalar `where(col='val')` row-filtered paths and `deceased` boolean-presence choices; **F-38**, **F-240**)). |
| `P6.5` chained filter refusal | • | • | • | • | • | • | [Shared R5 requests](../../fhir-axum/tests/requests/backend_contract.rs) check an unknown parameter, an unsupported modifier and a second hop even when the first hop excludes the target type ([F-238](audit.md#f-238)). |
| `P6.4a` indexable as bound | ! | • | • | • | • | ~ | mssql `•`: `ddl.rs` indexes `<col>_idx`/`<col>_h` adjuncts for `NVARCHAR(MAX)` columns and `upgrade` reconciles search indexes (`M14.16`). oracle: all R5 search targets are indexed via adjuncts (`search_index_gaps` = 0); all `_h` equality (`U6`) and `<col>_idx` prefix (`U7`) predicates confirm against the source `CLOB` (`DBMS_LOB.COMPARE`, live-tested and mutation-verified); stays `~` solely while automated full-R5 DDL install remains narrowed (**F-51**) PostgreSQL indexes a bounded prefix since 2026-12-23 ([F-178](audit.md#f-178), live) |
| `U1`–`U5`, `U9` adjunct channel | n/a | n/a | n/a | n/a | • | • | map, generation, shredding; `TEXT_ADJUNCTS` false on the four (`U9` forbids them there). Confirmed installed on SQL Server: `binary(32)` digests, `nvarchar(450)` bounded |
| `U11` every search-reachable column | n/a | n/a | n/a | n/a | • | ? | the generator walks `string`, `token`, `uri` and `reference` targets **and** the extension and deep tables (`url`, `v_text` both; `leaf` digest-only) — **F-46**. `tests/adjuncts_in_ddl.rs` asserts map and DDL agree over every table: 3,713 columns on mssql, mutation-verified. mssql `•` because the schema installed on a live engine; oracle `?` — same generated code, no engine to try it on |
| `U11a` map and DDL agree | • | • | • | • | • | • | `tests/adjuncts_in_ddl.rs` in all six — **not** `n/a` on the four with no adjuncts: there the test asserts the count is *zero*, which is the claim that needs checking. Mutation-verified both ways — deleting the emission fails it, forcing `needs_adjunct` false trips the vacuity guard |
| `U1a` dialect half of the trigger | n/a | n/a | n/a | n/a | • | • | `ddl::needs_adjunct` gates on the column's type; without it a token search over a `Bool` grew two columns nothing could read |
| `U2a`/`U2b` adjuncts match the operation | n/a | n/a | n/a | n/a | • | • | measured on R5: **2900** adjuncts / 3713 columns — 813 both (string/uri, and `url`/`v_text`), 2087 digest-only (token/reference, and `leaf`), 0 bounded-only. 2110 come from the `ColTy` path, 790 from the extension and deep tables (**F-46**). `Adjuncts` records which exist |
| `U4a` SHA-256, 32 bytes binary | n/a | n/a | n/a | n/a | • | • | `digest()` returns `[u8; 32]`, mutation-verified; `mssql` and `oracle` both query `_h` live via 32-byte binary binds in `mssql_search.rs` / `oracle_search.rs`. The four `TEXT_ADJUNCTS = false` ports do not materialize `_h` per `U9` |
| `U6`, `U7` confirm-after-match | n/a | n/a | n/a | n/a | • | • | mssql `•`: wires `_h` (`U6`) and `<col>_idx` (`U7`, incl. `Uri :below`) with source `NVARCHAR(MAX)` confirmation, live-verified on Azure SQL Edge. oracle `•`: `U6` source confirmation (`DBMS_LOB.COMPARE`, chunking `>3,000`-byte values) and `U7` `<col>_idx` + UTF-16 `CLOB` prefix confirmation (`Uri :below`) are live-verified on Oracle Free 23 |
| `U8` mutation-verified | n/a | n/a | n/a | n/a | • | • | mssql `search_semantics::digest_and_bounded_adjunct_collisions_are_rejected_by_source_confirmation` and oracle `search::digest_adjunct_collision_is_rejected_by_source_clob_confirmation` + `search::bounded_adjunct_collision_on_uri_below_is_rejected_by_source_clob_confirmation` both pass live and fail cleanly when source confirmation is bypassed (`T11.10`) |
| `U10` annex record | n/a | n/a | n/a | n/a | • | • | `M14.32`/`M14.33`; `M14.26`/`M14.27` |
| `U12`/`U12a` bounded beats adjuncts | • | • | • | • | • | • | closed by **F-47** (six steps, 2026-08-09/10). `path` was the one offender: the four `TEXT` ports satisfy `U12` natively (`TEXT` indexes there, and `path` never had adjuncts); mssql and oracle now bind `NVARCHAR(path_bound)`/`VARCHAR2(path_bound CHAR)` — fresh installs via `create_table`, existing ones via live-verified upgrade conversions (`M14.37`; `M14.38`, add-copy-drop-rename, resumable). `path_bound` is `U12a`'s declared capacity limit, recorded per release in the asset (192/192/384 for R3/R4/R5), enforced loudly at shred time, tested in all six (`gen/tests/path_bound.rs`). `v_kind` proved bounded everywhere already (the finding's table was stale). oracle's `"path"` is nullable by design — NULL is the empty attach path (`M14.39`, **F-85**) |
| `P6.6` fold in Rust | ~ | ~ | ~ | ~ | ~ | ~ | `fold.rs` identical across ports Since 2026-12-23 the fold unifies final sigma ([F-189](audit.md#f-189)) |
| `P6.7` bounded search cost, `_include` cap | ! | ! | ! | ! | ! | ! | the libraries have no `_include`; it is `fhir-axum`'s, over all six backends since 2026-12-25. Materialization batches through `get_all`; past 1,000 included resources the request is **refused**, not truncated (`INCLUDE_CAP`, exercised in `tests/in_process.rs`). The library's own `search` has no maximum `count` (`P6.3c`) `fhir-axum` has read pages through `get_all` since 2026-12-23 ([F-192](audit.md#f-192)) |
| `P6.8` parameter binding | • | • | • | • | — | — | fuzz seed corpus committed in all six |
| `L15a` multilingual name search | • | • | • | • | • | • | `l15a_multilingual_search_and_reconstruction` passed in all six [live jobs](#hosted-ci). SQLite also failed the folded `:exact` mutation ([F-103](audit.md#f-103)). |
| `O10.2` structured `tracing` logs, no PHI | ~ | ~ | ~ | ~ | ~ | ~ | All six pass PHI log redaction (`redaction.rs`, `T11.7`; SQL Server coverage stops at `DEBUG`) and emit `tracing` diagnostics on chain/MAC checks; per-request correlation spans and JSON formatting live at the service layer (`fhir-axum`, `Audit.request_id`) |
| `O10.4` schema upgrades | ~ | • | ~ | ~ | ~ | ~ | `tests/main/upgrade.rs` covers artifact changes and destructive refusal. PostgreSQL also has `upgrade_refusals`. MySQL and MariaDB report partial DDL, Oracle supports resumption. Since 2026-12-23 an interrupted upgrade can be rerun ([F-179](audit.md#f-179)) and SQL Server drops indexed columns ([F-188](audit.md#f-188)), live on each engine |
| `O10.4a` backfill on fold change | ~ | ~ | ~ | ~ | ~ | ~ | **F-15** fixed on all six ports, live-verified by a `tests/upgrade.rs` on each; oracle last, 2026-08-09 (**F-47** step 1) Since 2026-12-23 an unfinished backfill is recorded and refused ([F-186](audit.md#f-186), live on all six) |
| `O10.4b` moved columns | • | • | • | • | • | • | All six exercise `a_data_bearing_moved_column_refuses_despite_the_flag` and `a_moved_column_with_no_data_proceeds` |
| `O10.4c` opt-in relocation | • | • | • | • | • | • | `reshred_carries_data_across_a_moved_column` on the five servers. SQLite exercises the real `G2.6a` shape change. |
| `O10.4d` lock before reconstruction | • | ? | • | • | ? | • | Live concurrent-write test on PostgreSQL, MySQL, MariaDB and Oracle. SQLite takes the write lock for the upgrade and SQL Server takes update locks. The race was not reproduced on those two ([F-144](audit.md#f-144)). |
| `O10.4e` rewrite only affected resources | • | • | • | • | • | • | `a_reshred_leaves_alone_a_resource_with_nothing_to_move` on all six. Stop writers using the old map before moving data ([F-145](audit.md#f-145)). |
| `O10.7` encrypted transport | • | — | • | • | • | ? | all four networked ports **default to verifying**. pg since **F-17** (`tests/ssl_default.rs`); mysql/mariadb since **F-54**, which also had to enable the `rustls-tls` Cargo feature — `minimal` excluded TLS entirely. Live-verified on MySQL 8.4 and MariaDB 11.4 by asserting `VERIFY_IDENTITY` **rejects** a self-signed certificate; mutation-verified both ways. `—` for SQLite (embedded file, no connection); oracle `?` — the store exists now (**F-68**) but transport security is undecided (`M14.22`). mssql `•` since 2026-08-29 (**F-67** closed): `tests/ssl_live.rs` proves the trust/no-trust *mechanism* works (`TrustServerCertificate=false` reproducibly rejects `azure-sql-edge`'s self-signed certificate; `=true` accepts it), and the certificate-parsing code in that dependency chain — which used to carry three unpatched CVEs reaching the shipping `fhir-mssql-store` crate — is current: the driver switched from `tiberius` to `mssql`, a fork maintained to carry the fixes forward, resolving `rustls-webpki 0.103.15` |
| `O10.10` supply-chain evidence | • | • | • | • | • | • | `deny.toml` + CI in all six |
| `O10.12` CI runs target engine | • | • | • | • | • | • | See [Hosted CI](#hosted-ci) for the engines and run IDs. Local Azure SQL Edge results do not establish SQL Server 2022 conformance. |
| `T11.1` corpus round-trip | • | • | • | • | ? | ? | |
| `T11.2` live gate | • | • | • | • | • | • | green on all six in hosted CI; counts under [Hosted CI](#hosted-ci). Oracle runs `--test-threads=1`: its tests share one schema (`M14.5`) |
| `T11.6` concurrency adversarial | • | • | • | • | • | ~ | Every part runs live on all six: torn reads, racing writers, guarded writes, conditional creates. On the four later ports sixty writes of one id, six at a time, must all succeed (`times_rise_with_versions_when_writers_wait`, 2026-12-25). Oracle stays partial: of two unguarded first creates of an id, one is refused (`M14.42`). |
| `T11.7` redaction | • | • | • | • | • | • | `redaction.rs` on all six. Oracle live job 49172782606 passed `phi_reaches_neither_the_log_nor_the_error` with a log sink sentinel. SQL Server coverage stops at `DEBUG` because driver packet tracing can include raw rows. |
| `T11.8` audit assertions | • | • | • | • | • | • | All six ports assert `M3.15`–`M3.18` guarantees including live single-column per-algorithm tamper isolation across `sha256`, `sha3-256`, and `hmac-sha256` (`foreign_verifier_*`), disclosure logging, append-only triggers, erasure, `chain_witness`, `emit_checkpoint`, and key-rotation `resign_history` (`mysql_store.rs`, `mariadb_store.rs`, `mssql_store.rs`, `integrity.rs` on oracle) |
| `T11.9` fuzzing run | ? | ? | ? | ? | ? | ? | targets committed; not shown to run in CI |
| `T11.13` skips fail where promised | • | • | • | • | • | • | sqlite needs no server, so nothing skips; mysql and mariadb use `common::dsn()` which panics loudly when `FHIR_MYSQL_REQUIRE_DB` / `FHIR_MARIADB_REQUIRE_DB` is set without a reachable server (verified 2026-12-15); mssql and oracle likewise assert `!require_db()` before skipping. Once connected, real failures panic rather than being swallowed |
| `T11.14` ignored tests tracked | • | • | • | • | • | • | Oracle's eleven ignored tests have now been **replaced** with Oracle-asserting ones (**F-08**); the crate has 48 tests, 0 ignored |
| `T11.15` tests are deterministic | ? | • | ? | ? | ~ | ~ | sqlite: three consecutive full-parallelism runs of the store crate's suite (35 unit + 104 integration) passed on 2026-12-11 under a load average of 75 to 115, on the uncommitted 0.6.13 tree, after the hang fixed in `7525826`; the map and gen crates were not repeated. New requirement (**F-52**). mssql's `mssql_ddl.rs` specifically was flaky two runs in three, fixed, and now passes 5/5 in isolation — but running the *full* live suite (`scripts/db.sh test`, no `--test-threads=1`) against `azure-sql-edge` reproduced live-server contention twice while verifying the `upgrade`/`backfill_norm` work (**F-15**): a different unrelated test deadlocked (SQL Server error 1205) on one run, four `upgrade.rs` tests failed on another — both times every failing test passed cleanly rerun alone with `--test-threads=1`. So `~`, not `•`: individual tests are deterministic, the suite as a whole is not safe to run at full parallelism against one shared server instance. oracle is `~` for the same reason: 20/20 green serially, but every test shares the one uppercase `R5` schema (`M14.5`), and a full-parallelism run against a fresh container failed 6 of 7 — run `--test-threads=1`. The others are `?` — not suspected, but no port has been run repeatedly enough to say |
| `T11.16` restore drill | ~ | • | ~ | ~ | ~ | ~ | Full-R5 keyed restores on SQLite 3.54.1 and PostgreSQL 18.7. MySQL 8.4.13, MariaDB 11.4.13, and Oracle 26ai Free 23.26.2.0.0 restored keyed Patient slices; Azure SQL Edge 15.0 restored a native whole-database backup of the same slice. SQLite has a regression test. See [F-104](audit.md#f-104). |
| `PR12.4` transactional principal recording | • | • | • | • | • | • | Every state change (`put`, `delete`, `purge`, and the `_audited` variants) commits `Audit` (`actor`, `actor_source`, `client`, `request_id`, `reason`) in the history row inside the same transaction as the write |
| `X15.1` shared core identical | • | • | • | • | • | • | `scripts/check-shared-core.sh`, token-based (`X15.1a`, F-48). Gated in CI since `gates.yml` and its inputs were committed (`60bfcbe`); the per-family CI consolidation followed on 2026-08-06, closing **F-49** |
| `X15.2` canonical form in Rust | • | • | • | • | • | • | **F-07** fixed — `canon.rs` ported into pg; gate now has 0 exemptions |
| `X15.6` annex covers checklist | • | • | • | • | • | • | pg written (F-14), mssql/oracle rewritten (F-16); sqlite, mysql, and mariadb annexes updated to cover all 12 `X15.6` items and match `ddl.rs` |
| `X15.9` annex ratified | • | • | • | • | • | • | all six dialect annexes ratified 2026-12-16 |
| `X15.10` cross-port logical content | • | • | • | • | • | • | `scripts/check-cross-port-conformance.sh` (CI-gated in `gates.yml`, mutation-checked) shreds 158 R3/R4/R5 corpus + edge resources across all six map crates, strips and verifies 5,154 `U1`–`U5` adjunct cells, checks identical logical rows, and cross-reconstructs across ports |
| `X15.11` cross-port chain verify | • | • | • | • | • | • | **F-07** fixed; `scripts/check-cross-port-conformance.sh` verifies identical canonical chain preimages/digests across all six map crates, and every port's store suite recomputes SHA-256, SHA3-256, and keyed HMAC-SHA-256 from exported raw history columns (`chain_portability.rs`, `sqlite_store.rs`, `mysql_store.rs`, `mariadb_store.rs`, `mssql_store.rs`, `integrity.rs`) |
| `W16.3` crate description | • | • | • | • | • | • | F-02 fixed |
| `W16.6` CI checks shared core | • | • | • | • | • | • | `scripts/check-shared-core.sh` — F-10 fixed |
| `W16.8` docs not substituted | • | • | • | • | • | • | READMEs rewritten (F-01); books' engine substitution corrected (F-56; oracle's missing banner added under F-83) |
| `W16.9` examples runnable | • | • | • | • | • | • | READMEs now show library usage; signatures checked against source |
| `W16.15` git remote correct | • | • | • | • | • | • | **F-11** resolved by the monorepo merge — one remote, `fhir-rust/fhir-rust` |

## A correction

An earlier revision of this table marked `T11.8` as `?` for sqlite, mysql, and
mariadb on the reasoning "`audit.rs` on pg only". That was wrong: all three
assert chain verification, disclosure logging, append-only enforcement, and
erasure — inside their `*_store.rs` files rather than in a file named
`audit.rs`. Judging coverage by filename over-reported the gap.

The row now reads `•` across all six ports: all six now implement and
live-test `chain_witness`, `emit_checkpoint`, and `resign_history` alongside
independent per-algorithm tamper isolation across `sha256`, `sha3-256`, and
`hmac-sha256`. Over-reporting a gap is a smaller error than
under-reporting one, and this table is the document that is supposed to be
checkable.

## How to read the `?` column

`?` is not a soft `•`. It means the requirement is plausibly satisfied by shared
code and **nothing in that port's test suite demonstrates it**. The matrix
records evidence by port for the concurrency and audit guarantees
(`db:R4.5`, `H5.4`, `T11.6`, `T11.7`, and `T11.8`) mapped in §13.

The documentation pass did not change a single `?` in those rows — it fixed
documentation, metadata, annexes, and pipelines, none of which is evidence about
concurrency or audit behaviour. **Writing the tests did.** Porting
`roundtrip_types.rs`, `concurrency.rs`, and `redaction.rs` to sqlite, mysql, and
mariadb turned eleven `?` cells into `•` and found five defects doing it
(**F-20** to **F-24**), four of them High.

## What would move each port up a level

- **`fhir-sqlite` → Reference.** `concurrency.rs`, `redaction.rs`,
  `upgrade` + `backfill_norm` (**F-15**), `chain_witness`, `resign_history`,
  atomic `transact` / `transact_audited` (`BEGIN IMMEDIATE`), and full `T11.8`
  audit assertions (`per_algorithm_tampering_...`, `chain_witness_...`,
  `resign_history_...`, and atomic rollback/snapshot tests) are now complete.
  Remaining: `T11.15` repeated-run determinism (`bench.rs`, **F-64**) and owner
  promotion review.
- **`fhir-mysql`, `fhir-mariadb` → Reference.** All four suites are ported and
  green; doing so found **F-20**, **F-21**, **F-23**, **F-24**, and — writing
  the upgrade path — **F-28**. `upgrade` and `backfill_norm` now exist and are
  verified live, closing **F-15** here. Conditional create and delete, `transact_audited`,
  `get_all` and `refs_of` came on 2026-12-25 (per-algorithm
  tamper isolation, `chain_witness`, `emit_checkpoint`, and `resign_history`
  are now live-tested in `mysql_store.rs` and `mariadb_store.rs`).
- **`fhir-mssql` → Reference.** Reached Store this pass (**F-65**): a real
  store with search, live-tested, including `R4.5` — fixed in a
  same-day follow-up once the first attempt (`READ_COMMITTED_SNAPSHOT` alone)
  was tried live and found insufficient; `SET TRANSACTION ISOLATION LEVEL
  SNAPSHOT` backed by a dedicated database is what actually works. `O10.7`'s
  verification mechanism was confirmed live (**F-67**), and the same pass
  found the four TLS advisories `deny.toml` had been ignoring reaching the
  shipping store crate, not just a dev-dependency as previously believed —
  `native-tls` was tried as a fix and failed the handshake on this host, so
  the risk was accepted formally by the owner (2026-08-28), then closed
  outright the next day by switching the driver from `tiberius` to `mssql`,
  a fork maintained to carry the fixes forward — `O10.7` is now claimed.
  `upgrade`/`backfill_norm` are also now done, closing this port's
  share of **F-15** — live-verified by `tests/upgrade.rs` (16 tests), and
  genuinely atomic (`M14.35`) unlike `fhir-mysql`/`fhir-mariadb`'s equivalent,
  What remains, in rough order:
  the Schema-level claim over full SQL Server, which hosted CI now exercises
  (`M14.31`, [Hosted CI](#hosted-ci)); `M14.16`'s `<col>_h`/`<col>_idx`
  adjunct indexing and search confirmation (`U4a`/`U6`/`U7`) are now live-verified.
- **`fhir-oracle` → Reference.** Reached Store this pass (**F-68**): Oracle
  Instant Client installed on the host, a real `scripts/db.sh` and
  `tests/oracle_store.rs` built, and four real defects found and fixed by
  running the store live for the first time (uppercase-schema case-folding,
  `R4.5`'s `SET TRANSACTION READ ONLY` failing with `ORA-01466`, a
  double-schema-qualification bug, and a timestamp-binding bug). Live job
  49172782606 exercised racing writers and redaction. The writer test
  permits refusals (`T11.6`). Transport security (`O10.7`) remains undecided
  (`M14.22`). (`upgrade`/`backfill_norm` were on this list until
  2026-08-09 — done and live-verified, closing **F-15**'s last port.)
- **`fhir-postgresql` → clean Reference.** The chain pre-image now comes from
  `canon.rs` (**F-07** fixed, `M14.12`), the dead `_norm` SQL function is gone
  (**F-18** fixed), and the TLS default verifies (**F-17** fixed 2026-08-03,
  `tests/ssl_default.rs` — an earlier revision of this bullet still called it
  an open owner decision while the `O10.7` row above said it was fixed,
  **F-74**). As in the other stores, a reference chain requires an explicit
  target type and supports one hop. Deeper chains are refused.

---

Part of the [fhir-databases specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
