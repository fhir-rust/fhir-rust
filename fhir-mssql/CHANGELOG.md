# Changelog

> ## ⚠ This changelog is inherited, and most of it did not happen here
>
> It is `fhir-postgresql`'s history with the crate name substituted. When these
> entries were written this port had no store and no driver; it has both since
> 2026-08-04 (**F-65** — a real `tiberius` store, live-verified against
> `azure-sql-edge` by 33 tests, including `upgrade`/`backfill_norm`). Entries
> below about a connector, TLS to the database, a live corpus round-trip,
> `jsonb`, or advisory locks still describe work that was **done in
> `fhir-postgresql`, not here**. Audit **F-62**; banner corrected 2026-08-06
> (**F-75** — an earlier revision said "no store and no driver" in the present
> tense long after F-65, and pointed readers to the *Unreleased* section
> below as "what is true of this port" when that section is itself inherited
> fiction).
>
> A changelog is the strongest claim a project makes — it says a thing shipped —
> and these say a security fix shipped that this port never had. They are kept
> rather than deleted because deleting them would destroy the record of where
> the shared code came from, and because the shared half (the generator, the
> shred/reconstruct engine, the fold) genuinely does change with these releases.
>
> **What is true of this port** is in the [conformance
> matrix](../spec/databases/conformance-matrix.md) and this port's own
> `tasks.md` — not in any entry below, including *Unreleased*.

## 0.9.1 — unreleased

- The audit chain covers every audit column (`M3.16`, `fhir-store` 0.6.0).
  Rows written before still verify. Upgrade every program that verifies the
  chain together with those that write it: an older one reports the new rows
  as breaks.

- R3 `Patient?deceased` now counts `deceasedDateTime`. `deceased=true`
  missed every patient recorded with a death date (`P6.1`, F-241).
  `deceasedBoolean: false` does not count, as from R4. Run `upgrade` once on
  existing R3 databases, because the R3 map changed. R4 and R5 maps are
  unchanged. That `upgrade` needs `allow_destructive`: it drops the derived
  column `patient.deceased_date_time_h`, which only the faulty search used.
  No stored value is lost.
- A search parameter that uses `exists()` in any other shape is now left
  uncompiled, with a reason, instead of comparing the element's value.
- A `contained` resource whose type is not installed is accepted again. It is
  checked against the release's bundled map, where 0.9.0 refused it as an
  unknown resource type (`V9.1a`, F-242).
- A search parameter that could be compiled only in part is now refused by
  name. It searched the rest and left out matches without saying so (`P6.1a`,
  F-251).
- `Timing` dates and `Range` bounds are now searched (`P6.1b`, F-251). Run
  `upgrade` once on every existing database, because the maps changed.
- `_sort` by a parameter that searches more than one element is refused. It
  ordered by the first element only (`P6.3d`, F-252). This includes date
  parameters with several forms, such as `Observation` `date`, and `name`
  on `Organization`.
- A versioned reference, such as `Patient/p1/_history/2`, can be searched by
  its whole text (`P6.2j`, F-267).
- A write is refused when a contained resource contains another, or when a
  nested extension is not an array of objects that each have a `url`
  (`V9.1a`, F-270). Nothing checked what was inside them.
- `log_access_batch` writes all its records or none (`PR12.6`, F-255).

## 0.9.0 — 2026-12-30

Written on 2026-12-31, after the release.

- **Breaking:** a write refuses input that 0.8 accepted (`V9.1a`, **F-190**):
  - an `instant` that is not a full date and time to the second with a time
    zone, or whose offset is past 14:00;
  - in an extension, a `url` with white space, or a primitive `value[x]` that
    is not valid for its type;
  - a `contained` resource that is not valid for its own type, for example
    with an unknown element or a code outside a required binding.

  Stored resources are still read, and `upgrade` carries them without these
  checks.
- Run `upgrade` once on every existing database. The R3, R4 and R5 maps all
  changed. No table or column is added or dropped, and R4 and R5 gain search
  indexes.
- `Patient?deceased` now searches on R4 and R5, and so does `deceased` on R5
  `Person` and `Practitioner`. A recorded death date counts as deceased
  (`P6.1`, F-38).
- Known defects, fixed in 0.9.1: on R3, `Patient?deceased=true` misses
  patients recorded with a death date (F-241); and a `contained` resource whose
  type is not installed is refused as unknown, which affects a narrowed map
  (F-242).

## 0.8.3 — 2026-12-29

- Updated live refusal test `string_token_reference_and_chain_queries_select_the_right_patients`
  to check uncompiled `Patient.deceased` now that `Patient.email` compiles (P6.1, F-38).

## 0.8.2 — 2026-12-29

- Compiled scalar `where(col='literal')` search paths (`email`, `phone`,
  `relatedArtifact` discriminators) with row-local `RowFilter` enforcement
  across direct search, chained references, and `_include` (`refs_of`), and
  refused unsupported `where(extension(...).exists())` in R5
  `QuestionnaireResponse.item-subject` (P6.1, F-38, F-240). All three maps
  regenerated.
- Extended `backfill_norm` to populate standalone adjunct columns (no paired
  `_norm`) during `upgrade` (O10.4a, U4a, F-239).
- R4 `InsurancePlan.name` matches the name or any alias (P6.1). Run
  `upgrade` once on existing R4 databases to backfill the alias search
  keys (O10.4a). The backfill now writes the bounded key and the
  exact-match digest with the folded value (F-239).
- R5 `Appointment.requested-period` now searches each requested period
  (P6.1, P6.2a). Run `upgrade` once on existing R5 databases to add the
  index and update the map checksum. R3 and R4 maps are unchanged.
- Chained searches now reject unsupported parameters and modifiers even
  when the reference excludes the requested target type (P6.5, F-238).
  Valid searches for an excluded type still match nothing.

- `cargo install fhir-mssql-gen` retains release overflow checks (RCA-ENF-4).
- Generator tests check corpus membership and report validation exceptions
  separately from strict round trips (T11.1, T11.11). No schema upgrade is needed.

## 0.8.1 — 2026-12-27

- History page allocation and timestamp rounding now use the shared implementation in
  `fhir-store` 0.5.1. This release requires no schema upgrade.

## 0.8.0 — 2026-12-26

- **Breaking (MSRV):** raised `rust-version` from `1.98` to `1.99` (`RV1.1`,
  `RV1.6`, following Rust stable `1.101.0`).
- **Changed:** upgraded `mssql` driver from `3.0` to `4.3.1` (`aws-lc-rs`
  provider with `prefer-post-quantum`, dropping `ring` completely from the build
  graph; `deny.toml` now bans `ring` here too).
- Updated `fhir-store` to `0.5.0`, crate README dependency lines to `0.8`, and
  `Cargo.lock` (`tokio 1.55.0`, `thiserror 2.0.24`, etc.).
- No `upgrade` is needed.

## 0.7.8 — 2026-12-25

- More tests: an `upgrade` that refolds more values than one batch holds, and two types
  that each hold the other (**F-212**).
- Nothing changes in how it works, and no `upgrade` is needed.

## 0.7.7 — 2026-12-25

- **Changed:** a fetch, a search and the audit checks begin and end their snapshot in two
  statements rather than four, which saves two round trips each.
- **Changed:** when stored rows do not fit the map, the error says how many rows were
  used and how many are stored.
- More tests, among them of ids that end in a space, and of a column that does not stay
  empty during an `upgrade` that moves its data: it is not dropped (**F-212**).
- No `upgrade` is needed.

## 0.7.6 — 2026-12-25

- **Added:** `get_all` reads many resources from one moment, in the order asked for,
  and reads each table once rather than once per resource (`P6.7`). `get_versioned`
  reads one with its version.
- **Added:** `refs_of` finds what a set of resources refers to by one search
  parameter, for `_include`. `access_log_for` lists who has looked at a resource.
- **Added:** `installed_map`, `map` and `chain_key_id`; `emit_witness` is public.
- **Changed:** an error that says the server is away, closing or full is
  `StoreError::Pool`, so that a caller can tell what is worth trying again. It was
  `Db`.
- **Fixed:** `connect` reports why the server refused, at once. It tried again for 30
  seconds and then said `Timed out in bb8` (`M14.41`).
- **Changed:** a request waits at most 20 seconds for a connection, was 30.
- **Fixed:** `status` says that an erased resource is deleted (**F-229**). It said active.
- **Fixed:** `conditional_create` refuses a resource of another type than the criteria are
  for (`H5.4g`, **F-230**). It created it, and once more on every repetition.
- No `upgrade` is needed.

## 0.7.5 — 2026-12-25

- **Added:** `conditional_create` and `conditional_delete`, each with an `_audited`
  form (`H5.4b`, `H5.4d`, `H5.4e`). Of several creates with the same criteria, one
  creates and the others find its resource.
- **Added:** `transact` and `transact_audited` do several writes as a whole or not
  at all.
- **Added:** `history_page`, the newest versions of one type or of all, and `status`,
  whether an id is live, deleted or unknown.
- **Run `upgrade` once on an existing schema.** It adds one index to each history
  table, for `history_page`. Everything works without it, but a history page then
  reads whole tables.

## 0.7.4 — 2026-12-25

- **Added:** `put_audited` and `delete_expected_audited` write or delete only at
  the version the caller expects, and otherwise answer `StoreError::Conflict` and
  change nothing (`H5.4a`, `H5.4c`). So two people editing one resource cannot
  overwrite each other unnoticed. `delete_audited` reports whether there was
  anything to delete.
- **Fixed:** a version's time is taken after the wait for another writer, and is
  never earlier than the previous version's. A client polling history with `_since`
  could miss a version (`H5.4f`, **F-226**).
- No `upgrade` is needed.

## 0.7.3 — 2026-12-25

- **Fixed:** a dateTime whose offset puts it before the year 1 is stored; it was refused
  (`M3.6d`, **F-225**).
- **Tests:** text, dates, decimals and attachments that a database could change
  are stored and read back. No `upgrade` is needed.

## 0.7.2 — 2026-12-24

- **Fixed:** the generator stops when the directory `FHIR_MSSQL_SPEC_DIR` names is not
  there. It used other definitions instead, without saying so (**F-220**).
- **Documentation:** the crate READMEs name the current version and describe the
  store, which they said did not exist (**F-223**).
- More of the store's failure paths are tested (**F-212**). No `upgrade` is needed.

## 0.7.1 — 2026-12-23

- **Fixed:** an `integer` written `-0` is refused. It was stored and came back as
  `0` (`V9.1a`, `db:R4.2`, **F-217**).
- **Changed:** a search for a bare code (`code=8480-6`, `identifier=12345`) and
  one on `_lastUpdated` read an index instead of the whole table (`P6.4`,
  `M14.44`, **F-216**). An existing schema gains this with one `upgrade`,
  which builds the new indexes and drops the ones they replace; allow time for
  that on a large database. A search for a system alone (`identifier=http://example.org/mrn|`)
  no longer has an index.

## 0.7.0 — 2026-12-23

- **Upgrade needed:** the relational map and the fold changed, so every existing
  schema needs one `upgrade`. Until it has finished, `init` and the new
  `search_ready` refuse the schema, because searches would miss names (`L13`,
  **F-186**). Make a backup first.
- **Breaking:** `resign_history` takes a `ResignPolicy`. `Strict` refuses rows
  that no held key vouches for; the caller can accept them only by stating their
  exact counts (`M3.16d`). `Got` and `PutOutcome` gain `last_updated`.
- **Changed:** a `put` checks the lexical form of `positiveInt`, `unsignedInt`,
  `time`, `uri`, `oid`, `uuid`, `id`, `code`, `base64Binary` and `integer64`,
  and refuses what breaks it. Some resources that were accepted are now refused;
  stored ones still read (`V9.1a` to `V9.1c`, **F-190**, **F-211**).
- **Fixed:** a Greek name is found whichever sigma the prefix ends in (`L6`,
  **F-189**).
- **Fixed:** `upgrade` drops the indexes of a column before the column
  (**F-188**).
- **Fixed:** a stored number out of range no longer breaks numeric searches; it
  matches none (**F-194**).
- **Fixed:** long text outside the basic plane is stored, a token that is not a
  boolean matches no boolean, and a repeated sort key is harmless (**F-195**).
- **Security:** this version also has security fixes, so upgrade. Their detail goes
  into the audit register (`spec/databases/audit.md`) after the release.

## 0.6.14 — 2026-12-16

- **Search & DDL (`M14.16`, `P6.4a`, `U4a`, `U6`, `U7`, `U8`, `Uri :below`):**
  `fhir-mssql-map::ddl::index_columns` now substitutes `<col>_idx` / `<col>_h`
  adjuncts when indexing `NVARCHAR(MAX)` columns, `MsSqlStore::upgrade`
  reconciles missing/stale search indexes (`P6.4a`), and `mssql_search.rs`
  now queries `_h` digests (`U4a`/`U6`) and `<col>_idx` bounded prefixes (`U7`,
  including `Uri :below`) with source `NVARCHAR(MAX)` confirmation (`>450`-char
  folded `Str` prefixes refused cleanly). Live-verified on Azure SQL Edge and
  mutation-checked (`T11.10`) via
  `search_semantics::digest_and_bounded_adjunct_collisions_are_rejected_by_source_confirmation`.
- **Audit (`M3.16c`, `M3.16d`, `T11.8`):** added `MsSqlStore::chain_witness`,
  `MsSqlStore::emit_checkpoint` (including after `purge`), and atomic
  `SNAPSHOT` `MsSqlStore::resign_history`, live-verified on Azure SQL Edge
  (`mssql_store::chain_witness_is_deterministic_keyed_and_detects_truncation`,
  `mssql_store::resign_history_retires_a_compromised_key_and_refuses_unkeyed_or_tampered_chains`).
- **Spec (`X15.9`):** ratified `spec/14-mssql-dialect.md`.
- **Tests & Dev Tooling (`P6.2g`, `M3.12`, `X15.10`, `X15.11`, `T11.8`):**
  added `search_semantics::escaped_separators_are_literal`,
  `roundtrip_types::primitive_extensions_and_null_padded_arrays_survive_a_round_trip`,
  and `mssql_store::foreign_verifier_recomputes_chain_and_isolates_each_algorithm`
  (3/3 live on Azure SQL Edge via `FHIR_MSSQL_PORT=21433`), included `fhir-mssql`
  in `scripts/check-cross-port-conformance.sh`, and added `FHIR_MSSQL_PORT`
  support to `fhir-mssql/scripts/db.sh`.

- **Enforce `M14.14` 255-byte `ords` bound before SQL (`M3.4a`, closes **F-177**).**
  `fhir-mssql-map::ddl::ORDS_MAX_BYTES` is `Some(255)` matching `[ords] VARBINARY(255)`,
  and shared `shred.rs` refuses ordinal paths above 255 bytes before SQL,
  naming the resource and element path (`fhir-mssql/spec/14-mssql-dialect.md`
  `M14.14` updated). Verified offline via `gen/tests/main/ords_bound.rs` and
  `MsSqlStore::put` unit test `put_refuses_over_255_byte_ordinal_path_before_sql`,
  plus the live `azure-sql-edge` store suite on arm64 (70 passed, 0 failed,
  including `store_paths::ordinal_path_255_fits_and_256_fails_before_sql`; SQL
  Server 2022 runs in hosted CI per `O10.12`).
- **Fixed** (`V9.4`): `shred.rs` now validates structurally inside complex
  elements (`walk_obj`) before running `check_coded` (`gen/tests/main/required_bindings.rs`).
- **Examples:** added runnable DSN-gated `examples/quickstart.rs` in
  `fhir-mssql-store` (`#![forbid(unsafe_code)]`; skips explicitly when
  `FHIR_MSSQL_TEST_DSN` is unset) and verified live against `azure-sql-edge`.

## 0.6.13 — 2026-12-15

- Restored the live test for a failed install after the idempotent
  `init` change (G2.5, F-166). The test checks the statement number,
  total and failed DDL when the checksum is missing. All 69 store
  integration tests passed on SQL Server 2022. No runtime or schema change.

## 0.6.12 — 2026-12-13

- **A code outside a `required` value set is refused on write (`V9.4`,
  `M3.7a`, closes **F-172**).** `"gender": "banana"` was stored. The
  generator now extracts each `required` value set the release enumerates
  into the map, and `shred` refuses a `code`, `Coding` or
  `CodeableConcept` outside it, naming the path and the value set but not
  the code. A `CodeableConcept` needs one coding in the set; text alone is
  accepted. Value sets the release cannot enumerate (BCP-47, MIME types, and
  in R5 the terminology.hl7.org code systems) are not checked (**F-176**).
  The map assets are regenerated; apart from the new binding fields they are
  identical, so the schema is unchanged and `upgrade` has nothing to do.
  Resources already stored are not re-checked: `upgrade` now uses the new
  `shred::shred_stored`, which also skips the id check, so a store holding
  such a resource upgrades (`V9.4a`, `db:R4.6a`). New public API:
  `shred_stored`, `without_bindings`, `model::{BoundSet, Binding, Bound}`,
  `ResourceMap::value_sets` and `Elem::binding` (both `serde(default)`).
  Tests: `gen/tests/main/required_bindings.rs`, mutation-checked.

- **A resource id outside the FHIR® `id` production is refused on
  write (`db:R4.6`, closes **F-173**).** `shred` now checks
  `[A-Za-z0-9\-\.]{1,64}`, not only that the id is a string, so `put` and
  every other write return a shred error for an empty id, `a/b`, a space,
  `_`, a non-ASCII letter or more than 64 characters. Through `fhir-axum`,
  `PUT /Patient/a%2Fb` was answered `201`. A resource stored under such an
  id before this release stays readable, searchable and deletable
  (`db:R4.6a`); copy it to a valid id, then delete it. Shared core, identical
  in all six ports.

- **Fixed** (`P6.3c`, F-171): `search` refuses a negative `count` or
  `offset` with `StoreError::Unsupported` instead of handing it to the engine.
  An offline unit test covers it, mutation-checked; not run against a live
  server.
- **Fixed** (docs): the three crate READMEs said the schema has check
  constraints. It has none (F-167); they now say what the foreign keys are:
  each child table tied to its resource row, never one resource to another
  (`M3.10`).

## 0.6.11 — 2026-12-10

- **Fixed** (`G2.5`, **F-166**): `MsSqlStore::init` is idempotent. A second
  call with the checksum already installed does nothing and returns `0`, and a
  schema installed from a different checksum is refused before any statement
  runs. Until now a second call failed on the first `CREATE TABLE` whatever
  the checksum, so a program that called `init` at every start stopped at its
  second run. An install that failed before recording its checksum is still
  reported as before. Test `init_is_a_no_op_for_the_same_artifact_and_refuses_another` replaces `a_failed_install_reports_how_far_it_got`, whose collision no longer happens; the "statement N of M" report is therefore no longer reached by a test in this port. Passed against SQL Server 2022 in the hosted run on `32e46cc` (2026-12-10); not run locally.

## 0.6.10 — 2026-12-10

- **Fixed** (`SV2.7`, `T11.7`, **F-138**, **F-161**): `StoreError::Unsupported`
  for unknown resource types and shared-core `shred::shred` (`resourceType`
  mismatch) no longer echo submitted values; resolved remaining rustdoc
  intra-doc link warnings across `-map` and `-gen`.
- **Fixed** (**F-157** follow-up, `P6.2i`): point `DATETIME2(6)` (`Timestamptz`)
  columns are no longer wrapped in redundant `CAST(... AS DATETIME2(6))`
  expressions during sub-day searches, and `DATE` columns are cast at most once.
- **Changed:** pinned `serde_json` dependency floor to `1.0.157`
  (`RUSTSEC-2026-0649` / `-0650`) and updated `jiff` (`1.1`), `serde`
  (`1.0.230`), and `fhir-store` (`0.3.9`).
- **Tests:** added `l15a_multilingual_search_and_reconstruction` (`F-103`,
  `L15a`) to `search_semantics.rs` (awaits live SQL Server execution).

## 0.6.9 — 2026-12-07

**Fixed** (**F-157**, `P6.2i`): a date search with a time of day no longer cuts it
to a day. `birthdate=2018-06-15T12:00:00Z` no longer matches a stored
`2018-06-15`, and `lt` that instant now does. No schema change or backfill.

## 0.6.8 — 2026-12-07

**Fixed:** the build broke with `serde_json` 1.0.155 and later. The map crate
called `Number::from_string_unchecked`, a hidden function that release removed
from `Number`. It now parses the stored text with `str::parse`, which keeps a
decimal's digits (`M3.6`).

**Changed:** a stored numeric value that is not a JSON number is now an
integrity error on read. It was copied into the response before. No schema
change or backfill.

## 0.6.7 — 2026-12-06

**Fixed** (**F-119**, `P6.2i`): a point date written as `2018`, `2018-06` or `2018-06-15`
covers that whole span. `eq` means contained in the searched range, so
`birthdate=2018-01-01` no longer matches a stored `2018`, and `gt`, `ge` and `eb`
use the end of the span. No schema change or backfill.

**Fixed** (**F-155**, `M3.18a`): purging an id a second time no longer deletes the
earlier erasure's tombstone. With nothing else to erase, `purge` now changes
nothing and reports `existed: false`.

**Fixed, critical** (**F-151**, `M14.43`): an id ending in a space named another
resource, because SQL Server pads strings to compare them. Writing `p1 `
replaced `p1`, and deleting `p1 ` deleted it. Such ids are now refused or find
nothing. A resource already stored under one is reached by the id without the
spaces.

Fixed (**F-152**, `M14.43`): exact search no longer matches values that differ
only by trailing spaces.

Fixed (**F-150**, `P6.2g`): search honours the escapes `\|`, `\$` and `\\`, so a
value containing them can be found. A client that relied on a literal backslash
before one of these must now double it.

TLS now prefers the hybrid post-quantum key exchange `X25519MLKEM768`: the
rustls provider is aws-lc-rs, not `ring` (`O10.7a`,
[inventory](../doc/post-quantum-cryptography.md)). Classical groups stay on
offer. **Building now needs a C compiler.** An application that also links
`ring`, and installs no rustls provider, may have to call
`CryptoProvider::install_default`.

Only `Encrypt=strict` gains the hybrid; `mssql` still links `ring` (`M14.40`).

Fixed: `installed_checksum` reports a failed read as an error, not as "not installed" (**F-132**).

Fixed: a quantity search no longer drops a `system` or `code` it has no column for; on a `Money` element only `urn:iso:std:iso:4217` is accepted as the system (`P6.2f`, **F-133**).

Fixed (**F-142**, `M14.42`): a search needing more than 2,098 bound values is refused with `StoreError::Unsupported`, naming the limit. It used to fail with a server error.

Fixed (**F-143**, `R4.5a`): search counts and pages in one snapshot, so `_total` can no longer disagree with the page because of a concurrent write.

Fixed (**F-144**, `O10.4d`): the `reshred_moved` upgrade locks each resource before reading it; a concurrent write could be overwritten with older content.

Fixed (**F-145**, `O10.4e`): the `reshred_moved` upgrade rewrites only resources holding data in a moved column; one saved in the new layout during the upgrade could lose the relocated element. `reshredded` now counts just those. **Stop writers still on the old layout during the upgrade.**

Fixed (**F-146**, `M14.25a`): a pooled connection is reset to `READ COMMITTED` on checkout; an abandoned `get` or search could leave it in `SNAPSHOT` isolation for the next caller.

## 0.6.6 — 2026-12-03

Requires `fhir-store` 0.3.7. Release gates (`agents/release.md` §§1–4) were run before publishing.

Search fixes in this port's SQL builder. No schema change, no migration and no
backfill. Several searches now return a **different result set** than before:

- `date=gt`/`ge` no longer match resources that have no date or Period at all.
- A Period with an end but no start is now open towards the past: it matches
  `lt`/`le`, and `eq`/`ne` treat it as overlapping from the beginning of time.
- A partial-precision `Period.end` (`2018-02`) now covers the whole month,
  day or year, so `date=2018-02-15` finds it and `eb2018-02-15` does not.
- `\,` and `\\` in a search value are now a literal comma and backslash
  (`family:exact=Smith\, Jr`) instead of splitting the value.
- `_sort` on a number or quantity orders numerically, not as text.
- `[` in a string search term is a literal, no longer a `LIKE` wildcard.
- A destructive `upgrade` issues its `DROP TABLE` statements in a
  deterministic order (children before base tables, as before).

**Search results change; no schema or data migration is needed.**

- A page cursor (`after_id`) is accepted only with no sort, `_id` or `-_id`
  (`P6.3a`, F-122). It always selected `id > after_id`, so sorted paging
  repeated some rows and skipped others, `-_id` included. `-_id` now selects
  ids before the cursor; any other sort with a cursor is an `Unsupported`
  error. Page such a sort by `offset`.
- A `dateTime` search value spans one unit of its own precision (`P6.2e`,
  F-124): `…00.123Z` matches `[00.123, 00.124)`, no longer up to
  `01.123`.

## 0.6.5 — 2026-11-30

Shared-core search and shred fixes landed across all six ports (date and boolean search, `_id`/`_lastUpdated` modifiers, calendar-date validation, minimum-cardinality edge cases), and the bundled R3/R4/R5 relmaps were regenerated to carry reference target `types` (G2.2; additive, no existing key changed; L12, O10.4a). Integration tests are folded into one `tests/main.rs` per crate, which changes the packaged files (O10.11), so this is a version bump. **Known gap (pre-existing):** `LIKE` does not escape `[`, which T-SQL treats as a wildcard class.

## 0.6.3 — 2026-11-27

Writes now enforce minimum cardinality (`V9.1`, **F-111**): a resource
missing an element whose `ElementDefinition.min` is 1 or more is refused,
naming the path, before anything is written. Bundled maps regenerated (R3,
R4, R5) to carry the new `required` flag; an older map carries none and
enforces nothing.

**0.6.3** (workspace version): bumped because `fhir-mssql-map`, `-gen` and `-store` had diverged from the published 0.6.2 (O10.11).

**Behaviour change: corrupt stored values now fail the read (RCA-IN-6).** The
store used to replace a stored column that was missing or would not decode with
a default (`""`, `0`, `'?'`, an empty leaf, `-1`). Reads of history, `vread`,
audit verification, countersigns, search ids, and extension, deep and contained
rows now return a store error naming the column. NULL stays a value only for
NULL-able columns (`resource`, `url`, `v_text`, `v_num`, `v_bool`, the hash and
MAC columns). An unknown `v_kind`, a leaf whose kind column is NULL, a `COUNT`
or `EXISTS` probe that returns no row, a `[path]` catalog row with no
`max_length`, and a history `op` that is not one character are errors. The next
`version_id` is `1` only for a history table with no row for the id; an
unreadable tip is an error, not `0 + 1`.

## 0.6.2 — 2026-10-16

Maintenance release; no behaviour change. Dependencies refreshed (`hmac` 0.13, `sha2` 0.11, `sha3` 0.12, `getrandom` 0.4, `serde_json` 1.0.154, `tokio`, `zeroize`). `bb8` 0.9: the connection manager now uses native async-fn-in-trait, so the `async-trait` dependency is dropped.

## 0.6.1 — 2026-09-02

`hmac` 0.12 → 0.13 and `sha3` 0.10 → 0.12 (both workspace-inherited).
Released as a patch because 0.6.0 was already published and both moved
after that publish: `O10.11` requires the published version to match its
source, and this is exactly the gap `check-published-match.sh` closed the
same day (F-98/F-102) — this release is verified against the *fixed*
gate, not the one that missed it. `cargo fmt`/`clippy -D warnings` clean;
`cargo deny` advisories ok; the full live suite (40 tests, including
`ssl_live.rs`) re-run against `azure-sql-edge` (this host's arm64
substitute for `mcr.microsoft.com/mssql/server`, which segfaults under
emulation here — `scripts/db.sh`'s own documented workaround), all green.

## 0.6.0 — 2026-08-29

**Security — the SQL Server driver changed from `tiberius` to `mssql`,
closing F-67.** `tiberius` 0.12.3 — its last release — pinned
`tokio-rustls 0.24`/`rustls 0.21`/`rustls-webpki 0.101.7`, four unpatched
advisories deep (RUSTSEC-2026-0098, -0099, -0104, and RUSTSEC-2025-0134),
all reaching this crate as a normal, shipping dependency, not merely a
dev-dependency of the DDL test. Investigated at length starting 2026-08-02
(`M14.34`): a from-scratch driver, a fork of an existing unreviewed PR
(`prisma/tiberius#419`), and a newer alternative crate (disqualified —
its own description advertised offensive/exploitation tooling) were each
priced and set aside, and the owner formally accepted the risk 2026-08-28.
That changed the next day: `mssql` (github.com/joelparkerhenderson/mssql-rust)
is a fork of `tiberius` published 2026-08-29 specifically to carry forward
the fixes tiberius itself stopped shipping. Switching to it resolves
`rustls-webpki 0.103.15` — none of the four advisory packages remain
anywhere in this crate's dependency tree, and `deny.toml`'s ignore list is
now empty. No public API changed; the fork kept `tiberius`'s. `O10.7` is now
claimed as well as diagnosed. Full live suite re-verified green under the
new driver: 40 tests in `fhir-mssql-store` (`mssql_store.rs`,
`concurrency.rs`, `redaction.rs`, `roundtrip_types.rs`, `ssl_live.rs`,
`upgrade.rs`) plus `fhir-mssql-map`'s `mssql_ddl.rs`, all against
`azure-sql-edge`.

**MSRV raised 1.90 → 1.96** (spec `spec/rust-msrv-n-minus-2/`, `RV1.1`
amended from N-3 to N-2, 2026-08-29). Verified with `cargo +1.96 check
--all-targets --workspace --locked` before being declared, per `RV1.5`.

## 0.4.0 — tamper evidence that survives the database (2026-07-27)

**Breaking:** `ChainBreak` gained an `algorithm` field, so a break is
reported per algorithm rather than once. It is now `#[non_exhaustive]`, so
the next field is a patch rather than another break. Installed schemas need
`fhir-mssql init --upgrade` for the new digest, tag, and counter-signature
columns; existing rows keep verifying, with the new chains reported as
beginning where their first digest appears.


**Changed — hash chains are computed in Rust, not by the database.** True of
this port in the sense that matters: `canon.rs` is shared and identical in all
six (`X15.1`). (When this entry was written nothing here had written a chain;
since **F-65** the store writes and verifies chains live.) The
digests were computed in SQL. They are unkeyed over a published pre-image,
so a database that computes them holds everything needed to forge them — and,
decisively, a MAC can only be introduced where the database is not. A key
stored where an attacker already has write access protects nothing. Writing
and verifying both moved into the application; `pgcrypto` is no longer
required, because nothing hashes in SQL.

**Added — a second chain in a second design family.** History is chained
under SHA-256 *and* SHA3-256. The value is family diversity, not digest
length: SHA-256 is Merkle–Damgård and SHA-3 is a sponge, so the line of
cryptanalysis that took MD5 and SHA-1 — both Merkle–Damgård — cannot take
both. A clinical record may be retained for decades, longer than anyone can
promise a single hash function will stand. Both are FIPS-approved (180-4,
202), and `verify-audit` reports each separately so a reader relies on
whichever their regime recognises (M3.16a).

**Added — a keyed tag, which is what actually resists an attacker.**
`HMAC-SHA-256` (FIPS 198-1) over the same pre-image, keyed from
`FHIR_MSSQL_CHAIN_KEY` and never written to the database or logged. It sits
alongside the digests rather than replacing them, so an outside auditor
holding only the data can still check the chain while forgery still needs
the secret. The key id travels with the tag (`k1:9f86d0…`), so rotation is
additive: retired keys stay loadable via `FHIR_MSSQL_CHAIN_KEYS_RETIRED` and
turning a key over does not invalidate history all at once (M3.16b).

Only a tag mismatch is a finding. A missing tag, a tag naming a key this
process does not hold, and a malformed tag are each reported as what they
are — reporting a key-distribution problem as forgery would burn an incident
response.

**Added — `fhir-mssql chain-witness` and automatic checkpoints.** A tag proves a
row was not rewritten; it says nothing about a row that is *gone*, and a
chain missing its last version verifies perfectly because nothing left
behind refers to what was removed. The witness digests every chain head for
recording off-box. Checkpoints are also emitted as INFO on an
`audit_checkpoint` log target at startup, after every erasure, and each
`--checkpoint-interval-mins`, so a deployment already shipping logs has a
witness for free. The line carries only counts and digests — no PHI — so it
can be retained longer than ordinary logs (M3.16c).

A checkpoint is a witness only if it lands where the database cannot reach.
Logs shipped off-host qualify; a log table in the same database does not.
fhir-mssql cannot enforce that and does not claim to.

**Fixed — the pre-image hashed a timestamp rendered in the session's
TimeZone.** A verifier connecting from a different zone would have
recomputed different bytes and reported every row broken. Both sides now
render UTC explicitly.

**Fixed — the erasure tombstone terminated only one chain**, leaving the
second null at the row an auditor examines hardest. The suite passed;
counting the columns did not.

**Changed — the specification is one file per section.** `spec/index.md` had
reached 39k against a 40k limit; it is now an index over thirteen files.
Requirement numbers are unchanged.

## 0.3.1 — supply chain (2026-07-26)

**Fixed — a published version depended on an unmaintained crate.**
`rustls-pemfile` is unmaintained (RUSTSEC-2025-0134) with no safe upgrade.
The direct use is gone, replaced by `rustls-pki-types`' `PemObject` — the
same code `rustls-pemfile` delegated to — and `axum-server` moves to 0.8,
which drops it as well. 0.3.0 carried it transitively behind the `tls`
feature, so a downstream `cargo deny check --all-features` failed on a
version of fhir-mssql that had already shipped.

The lesson is in the flag: `cargo deny check` does not see an optional
feature's dependency tree, so the supply-chain gate only means what it says
when it runs `--all-features`.

## 0.3.0 — M7, trustworthy under load and under audit (2026-07-25)

Correctness and security work from the hardening review. Specification:
[`spec/`](spec/index.md) §§ 3–13; work breakdown:
[`tasks.md`](tasks.md) M7.

**Fixed — reads could return a resource that never existed.** A read spans
one base table and every child table; those were separate implicit
transactions, so a write landing mid-read reconstructed a mix of two
versions. Every multi-statement read (`get`, `get_all`, `status`,
`search_page`) now runs in one `REPEATABLE READ READ ONLY` transaction
(R4.5), and a search materializes its whole page in a single snapshot. The
new `concurrency` suite reproduces the old behaviour when isolation is
lowered, so the fix is pinned by a test that fails without it.

**Fixed — conditional create could create twice.** `If-None-Exist` searched
and then wrote in two steps, so two concurrent requests with identical
criteria both found nothing and both created — a patient entered twice.
Match and write now share one transaction guarded by a
`pg_advisory_xact_lock` on a hash of the criteria (A7.10). Conditional
delete likewise.

**Fixed — PHI crossed to PostgreSQL in the clear.** *Not in this port:
`fhir-mssql` has no connector to fix, and never had one. This entry is
`fhir-postgresql`'s, and it is the clearest example of why the banner above
exists — it announces a **security fix that did not ship here**.* The original
read: the connector was hard-coded `NoTls`, so `sslmode=require` could not be
honored; connections now go through rustls, honoring `sslmode` and
`PGSSLROOTCERT` (O10.7), and
`serve` refuses a non-loopback bind over an unencrypted database link
without `--allow-insecure-db`. fhir-mssql's `require` validates the server
certificate where libpq's does not — a deliberate deviation, in the safe
direction.

**Fixed — response URLs came from the `Host` header.** `Bundle.entry.fullUrl`
and paging links were built from an attacker-controlled header, always as
`http://`. They now come from `--base-url`, or from the address actually
bound; forwarded headers are honored only under `--trust-proxy` with an
optional `--allowed-host` list (A7.7).

**Fixed — Bundle entries silently ignored their preconditions.**
`ifMatch` is now honored inside batch and transaction entries (412 on
mismatch, no longer flattened to 400); `ifNoneExist`, `ifModifiedSince`, and
`ifNoneMatch` fail the entry with 501 rather than being accepted and
discarded (A7.9).

**Fixed — `urn:uuid` rewriting corrupted non-reference data.** Transaction
processing replaced *any* string equal to a bundle `fullUrl`, including
narrative, `valueString`, and identifiers. Only `Reference.reference` values
are rewritten now.

**Fixed — internal error text reached clients.** `StoreError` now separates
`Unsupported` (client-safe: names the caller's own parameter or modifier)
from `Other` (internal: logged behind an incident id, never returned)
(A7.11). The honest "this search parameter is not supported" messages are
unchanged.

**Fixed — string search missed accented names, and scanned the table
looking for them.** FHIR® requires `string` search to ignore case *and*
accents; fhir-mssql shipped `ILIKE`, which ignores only case, so `family=muller`
did not find `Müller` and neither spelling of a decomposed `é` found the
other. Each string search target now has a folded companion column computed
in Rust at write time, so one implementation defines string equality rather
than one in Rust and one in SQL that must agree for every codepoint (P6.6).
No PostgreSQL extension is required.

The prefix predicate is emitted as a range (`col >= $1 AND col < $2`, upper
bound computed in Rust) rather than `LIKE $1 || '%'`. PostgreSQL extracts a
prefix from a *constant* pattern only, so the `LIKE` form uses the index in
a custom plan and silently falls back to a sequential scan in the generic
plan — fast in every hand-run `EXPLAIN` with a literal, and fast for the
first few executions in production, then not. A test pins this with
`plan_cache_mode = force_generic_plan`, the only setting under which the old
form visibly fails. `:exact` still compares the literal stored string.

`init --upgrade` adds the columns **and backfills them** before returning,
reporting how many values it folded; without that, an upgraded install would
have answered string searches from NULL columns and returned fewer results
with no error.

**Added — edge limits are configurable.** The request timeout, concurrency
cap, body size, `_count` ceiling, `_include` expansion cap, and pool size
were constants compiled into the binary; each is now a `serve` flag. The
right value depends on the deployment, and the previous answer to "this is
too low" was "rebuild it". `--pool-size` beats `FHIR_MSSQL_POOL_SIZE`, so a
typed flag is never silently overridden by an inherited environment.

**Fixed — a read whose audit record failed was served anyway.** Recording a
disclosure was best-effort: a failed insert was logged loudly and the
response returned regardless. That inverts the guarantee — a disclosure with
no record is indistinguishable, afterwards, from a disclosure that never
happened. All four read paths (read, vread, history, search) now propagate a
refusal as 503, so in every audit mode a read that cannot be recorded is not
served (PR12.6).

**Added — `--audit-mode sync|async|off`.** `sync` (the default) commits the
record before responding. `async` queues in memory and writes in batches
through one `INSERT ... SELECT unnest(...)`, trading a round trip per read
for a bounded loss window, which it announces at startup and drains on
graceful shutdown. `off` still requires `--allow-unaudited`. A saturated
queue refuses the read rather than dropping the record.

The spec draft had `async` as the default; it ships as `sync`, because a
fast default would make every deployment silently accept a loss window it
never chose.

Four counters per version on `/metrics` distinguish the two failures that
look alike from a distance: `refused` counts reads turned away to keep the
log honest — the system working as designed — while `lost` counts records
the writer could not commit after the data was served, which is an incident.
Queue depth is derived from the counters rather than tracked separately, so
it cannot report a value they contradict.

**Added — latency as a histogram.** `/metrics` served a cumulative
`fhir_mssql_request_latency_micros_total`, which with a request count gives only
the mean — and a mean cannot distinguish "every request took 40ms" from "99%
took 5ms and 1% took 4 seconds", which is the case an operator is paged for.
`fhir_mssql_request_latency_seconds` is now a Prometheus histogram over the
default 1ms–10s buckets, so `histogram_quantile` answers p99. The old
counter remains as the histogram's `_sum`.

**Added — CI/CD on both forges.** GitHub Actions and Codeberg Woodpecker run
the same gates: fmt, clippy, unit tests, the book, the live-PostgreSQL
suite, and the supply-chain checks. Tagging `v*` builds binaries, generates
a CycloneDX SBOM, and attaches both with SHA-256 checksums to a release —
the bill of materials now ships with the artifact rather than only with the
CI run that produced it. Publishing to crates.io stays manual and
confirmation-gated, because a published version is immutable. See
[`doc/ci.md`](doc/ci.md).

**Added — the declared MSRV is now verified.** `rust-version = "1.90"` was a
claim no job checked; both forges now build on exactly that toolchain, read
from the manifest rather than hard-coded.

**Added**

- Resource ids are validated against the FHIR `id` production on every path
  that accepts one (R4.6).
- Every response carries `Cache-Control: no-store`, `Pragma: no-cache`,
  `X-Content-Type-Options: nosniff`, and `Referrer-Policy: no-referrer`
  (A7.8); a client-supplied `X-Request-Id` is length- and
  character-validated before being echoed or logged.
- `_include`/`_revinclude` expansion is capped at 1,000 resources and adds
  an `OperationOutcome` warning to the bundle when the cap truncates, rather
  than silently returning less clinical context than asked for (P6.7).
- Pool size is configurable via `FHIR_MSSQL_POOL_SIZE` instead of compiled in.
- `crates/fhir-mssql-store/tests/concurrency.rs`: torn reads, racing conditional
  creates, and racing `If-Match` updates (T11.6).

**Added — the audit trail (M3.15–M3.17, §12)**

fhir-mssql still does not authenticate; the perimeter does. But "authentication
is elsewhere" cannot mean "the record of who did what is nowhere": the
perimeter knows the identity, and only the store knows which rows were
touched.

- Every history row carries an **audit envelope** — `actor`, `actor_source`,
  `client`, `request_id`, `reason` — written by the same statement, in the
  same transaction, as the change it describes. An audit record that can be
  lost independently of its change is not an audit record.
- Every **read** appends a disclosure record to `fhir_mssql_access_log`: read,
  vread, history, and search, the last carrying how many resources it
  returned. "Who looked at this patient" was previously unanswerable.
- History is **tamper-evident**: a per-resource SHA-256 chain
  (`prev_hash`/`row_hash`) computed in SQL, so it covers the database's own
  `now()` and cannot race the read of the previous hash. `fhir-mssql
  verify-audit` recomputes every chain and exits nonzero on a break.
- History is **append-only in the database**: a `BEFORE UPDATE OR DELETE`
  trigger on every history table refuses the operation. Rewriting history
  now requires deliberately disabling a trigger.
- The server accepts a principal from a configured header, honored **only**
  behind `--trust-proxy` — without it the header is ignored, not trusted,
  because otherwise any client could name itself anyone.
  `--require-principal` makes an unattributable request a 401. CLI writes
  are attributed to the operator at the keyboard.

**Fixed — `--validate` now covers R3 and R4, not just R5**

The restriction was never fhir-mssql's: the published `fhir` 1.2.0 could not
compile its own `r3`/`r4` features, because the `Validate` derive expanded to
`crate::r5::` paths that are feature-gated away. An R4-only build failed with
4,422 errors. The repository never showed it — Cargo resolves the derive macro
through its `path` dependency, where the fix already existed — so only
crates.io consumers were affected.

Fixed upstream by publishing `fhir-derive-macros` 1.0.1 and `fhir` 1.2.1;
fhir-mssql's floor moves to `fhir = "1.2.1"` with `features = ["r3", "r4"]`, and
`validate_typed` gains the two missing arms.

`validate_tests` in the CLI pins the behaviour for all three versions,
including one assertion about what `--validate` does *not* do: serde ignores
unknown fields, so the typed model tolerates an element the release never
defined. The shredder is what rejects those (plan D12); `--validate` adds type
and cardinality rigour on top.

**Added — resource limits, capability honesty, supply chain**

- A per-request timeout and an edge concurrency limit, shedding as 503 +
  `Retry-After` or 504, both as OperationOutcomes (O10.8).
- The CapabilityStatement now declares `versioning`, `readHistory`,
  `updateCreate`, `conditionalCreate`/`Update`/`Delete`, `referencePolicy`,
  `searchInclude`/`RevInclude`, system-level `transaction`/`batch`, and a
  `security` block stating plainly that fhir-mssql verifies no identity (A7.12).
- CI gains a supply-chain job (cargo-deny, CycloneDX SBOM) and `deny.toml`
  (O10.10).
- `book/src/trust-boundary.md`: what fhir-mssql guarantees, what the deployment
  must provide, and what neither provides yet — with a worked `serve`
  invocation and the `REVOKE` grants that complement the trigger.

**Fixed — `postgres: db error`.** `tokio_postgres::Error`'s `Display` is the
bare string `"db error"`; every SQLSTATE, message, and hint hangs off
`source()`. Operator logs were therefore recording nothing useful about any
database failure. `StoreError::Pg` now renders the full detail — to logs
only, never to a response body.

**Specification** gained the audit envelope and tamper-evident history
(M3.15–M3.18), snapshot reads (R4.5), id validation (R4.6),
accent-insensitive search (P6.6), bounded search cost (P6.7), A7.7–A7.12,
O10.7–O10.10, § 12 *Trust, principal, and audit*, and § 13 *Compliance
mapping* (HIPAA, GDPR, ONC/HTI, IEC 62304).

## Inherited 2.0.0-dev notes (2026-07) — `fhir-postgresql`'s, not this port's

> ⚠ Everything in this section describes the **ancestor project**: the
> PostgreSQL round-trip, the optimistic concurrency, the REST server, and the
> CLI in the bullets below never existed in `fhir-mssql` (`C0.17`, `C0.18`,
> **F-27**/**F-75**). This port's real state is its `tasks.md` and the
> [conformance matrix](../spec/databases/conformance-matrix.md).

A complete rewrite: FHIR resources now live in **fully normalized
relational tables** (typed columns, child tables per repeating element,
`ords smallint[]` ordinal paths) instead of jsonb bodies. The prior
fhirbase-style implementation remains in git history.

- Spec-driven generator: DDL + relational map assets for R5 5.0.0,
  R4 4.0.1, R3 3.0.2 (158/146/117 resource types; 7,355 tables for R5).
- Lossless round trip proven against all 7,399 official spec examples —
  in memory and through live PostgreSQL 18 — plus 10,000 map-driven
  property-test cases (which caught, and fixed, an ordinal ambiguity
  between QuestionnaireResponse's two recursive item paths).
- Extensions, primitive extensions, and element ids stored relationally
  as typed leaf rows; the Reference↔Identifier type cycle spills to a
  relational leaf table; no live data in JSONB.
- Store: transactional create/update/delete with append-only history,
  vread, 404-vs-410 status, optimistic concurrency (If-Match), and
  multi-op all-or-nothing transactions.
- Search: 94.8% of R5 SearchParameters compiled to indexed SQL
  (token/string/date/number/quantity/reference/uri), `_sort`, `_total`,
  paging; strict unsupported-parameter reporting.
- FHIR REST server (`fhir-mssql serve`): every installed version mounted,
  CRUD + history + vread, search with next-link paging, batch and
  transaction Bundles with urn:uuid resolution, generated
  CapabilityStatements, OperationOutcome errors, request ids, Prometheus
  metrics, graceful shutdown, pool wait-timeout → 503 + Retry-After,
  server-side statement timeouts.
- CLI: gen, init (staged-schema, idempotent, checksum-guarded), load
  (optional `--validate` through the typed fhir crate model, R5),
  get/delete/export/search/transform/drop/serve.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
