# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

This file did not exist before 2026-08-29. This crate is the FHIR® REST
surface — it inherited the name `fhir-store` briefly before being renamed
(**F-37**), and had no changelog under either name.

## 0.8.1 — 2027-01-01

- `start` logs a warning when `FHIR_AXUM_PASETO_AUDIENCE` is not set, and the
  README documents it and `FHIR_AXUM_PASETO_ISSUER` (SV3.5a).
- The history rows it writes are chained in a new form (`M3.16`). Rows written
  before still verify; an older program reports the new rows as breaks.

- Uses the database ports 0.9.1, which fix R3 `Patient?deceased` (F-241),
  accept `contained` resources whose type is not installed (F-242), search
  `Timing` and `Range` elements (F-251), and refuse a search parameter that
  they could compile only in part (F-251).
- Every existing database needs `fhir_axum-cli upgrade` once, because the maps
  changed. Back it up first.
- New `fhir_axum-cli upgrade` command: moves an installed schema to the mounted
  map. It refuses to drop anything without `--allow-destructive` (SV1.2b).
- **Changed:** the disclosure log has a record for every resource that a search,
  a type or system history, or an `$export` file returns, not only for the
  request (SV3.12). The log grows accordingly.
- **Changed:** `PUT` with `If-None-Match: *` answers `412` where the resource
  exists, where it replaced it; other `If-None-Match` values on `PUT` are
  refused with `400` (SV2.22).
- **Changed:** `$export` gives absolute addresses built from
  `FHIR_AXUM_BASE_URL`, keeping its path; without it they begin with the
  listener's address (SV2.15).
- **Changed:** an export's lifetime is counted from when its job ends, so one
  that runs longer than that is no longer lost (SV2.15).
- **Changed:** `check` and `start` refuse a `FHIR_AXUM_ASSETS` (default
  `assets`) that is not a directory, and `INTERNAL_PORT` (SV4.1).
- A body that gives a key twice is refused with `400`, not stored with the
  last value (SV2.3b).

## 0.8.0 — 2026-12-30

Written on 2026-12-31, after the release.

- Uses the database ports 0.9.0. **Breaking:** a write refuses input that 0.7
  accepted: a partial `instant`, an extension `url` or primitive value of the
  wrong form, and an invalid `contained` resource (`V9.1a`, **F-190**).
- All 18 maps changed. An existing database needs the port's `upgrade` once
  before the server will start on it. 0.8.0 has no command that runs it.
- `Patient?deceased` now searches on R4 and R5, and so does `deceased` on R5
  `Person` and `Practitioner` (`P6.1`, F-38).
- Known defect, fixed in 0.8.1: on R3, `Patient?deceased=true` misses patients
  recorded with a death date (F-241).

## 0.7.3 — 2026-12-29

- Refreshed workspace lockfile for `fhir-{mariadb,mssql,mysql,oracle}` `0.8.3`
  (no runtime behavior changes).

## 0.7.2 — 2026-12-29

- `check` now also validates `FHIR_AXUM_EXPORT_DIR`, `FHIR_AXUM_DB`,
  SNOMED CT environment settings (without loading RF2 files), and non-UTF-8
  `FHIR_LOCO_*` variable names consistently with `start` (SV4.1).
- Shared R5 request contract checks same-row restricted `Patient?email` and
  `Patient?phone` search filters (P6.1, F-38).
- The shared R5 request suite checks `Appointment?requested-period`
  across repeated periods, gaps and open bounds (SV2.13). Existing R5
  databases need the store's `upgrade` for the new map.
- Unsupported filters on a chain to an excluded target type now return
  HTTP 400 (SV2.13, F-238). The shared R5 suite also checks one-hop
  chains, forward and reverse includes, and page boundaries (SV2.16).

- SQLite and the five live server tests now share R5 checks for search,
  reconstruction and version history (SV1.10, SV2.13, SV2.17a, SV2.21).
  The outage test waits for the relay to close pooled connections before
  checking readiness (SV1.10b).

- Export downloads return 500 for file or worker failures and keep 404 for
  absent output (SV2.4, SV2.7).

- `check` now validates service settings and mounted keys before reporting
  success. Both `check` and `start` reject unreadable listener settings
  (SV4.1). Help lists the supported service commands.

- **Changed:** added `[profile.dist]` (`lto = "thin"`, `strip = "symbols"`),
  `[package.metadata.deb]` (`fhir_axum-cli`, `fhir_axum-init`, and 18 relmap
  assets in `/usr/share/fhir-axum/assets`), `authors`, and `homepage` metadata
  for root `cargo-dist` (`0.33.1`, `dist-workspace.toml` and
  `.github/workflows/release.yml`) and `bin/cargo-dist-apt`, alongside
  `.github/workflows/fhir-axum-release.yml`.

## 0.7.1 — 2026-12-27

- Search now pages through reverse references and enforces the 1,000
  limit on distinct resolved resources across both directions (`SV2.16`).
- Each router uses its own service URL after startup retries. IPv6 listener
  URLs include brackets (`SV2.21a`).
- Verified export behavior when a listed resource disappears before reading
  the page (`SV2.15`).

## 0.7.0 — 2026-12-26

- **Breaking (MSRV):** raised `rust-version` from `1.98` to `1.99` (`RV1.1`,
  `RV1.6`, following Rust stable `1.101.0`).
- **Changed:** upgraded `axa` from `0.26` to `0.31` (timed-out write methods
  now answer `504 Gateway Timeout` while read-only timeouts remain `408 Request
  Timeout`, per `SV2.4a`, preventing browser auto-retry of timed-out writes),
  `snomed` from `0.60.0` to
  `0.67.1`, `pasetors` from `0.8` to `0.9` (explicitly using
  `pasetors::version4::PublicToken` for `v4.public` verification and test
  signing, since `pasetors::public` moved to `v6`), and all six database ports
  to `0.8.0` (which removes `ring` completely from the build graph; `deny.toml`
  now bans `ring` without any exclusion).
- Updated `Cargo.lock` (`uuid 1.30.0`, `thiserror 2.0.24`, etc.).

## 0.6.3 — 2026-12-26

- **Added:** `*_FILE` secret-mount support (`FHIR_AXUM_PG_DSN_FILE`,
  `FHIR_AXUM_MYSQL_DSN_FILE`, `FHIR_AXUM_MARIADB_DSN_FILE`,
  `FHIR_AXUM_MSSQL_DSN_FILE`, `FHIR_AXUM_ORACLE_CONNECT_FILE`,
  `FHIR_AXUM_ORACLE_R{3,4,5}_PASSWORD_FILE`,
  `FHIR_AXUM_PASETO_PUBLIC_KEY_FILE`, `FHIR_AXUM_PASETO_PUBLIC_KEYS_RETIRED_FILE`,
  and `<PREFIX>_CHAIN_KEY_FILE` / `<PREFIX>_CHAIN_KEYS_RETIRED_FILES` across all
  six backends, including PostgreSQL). Setting both the direct variable and its
  `_FILE` counterpart is refused, and secret files readable by group or other
  are refused on Unix (`SV3.5`, `SV4.1`).
- **Added:** `fhir_axum-init [r3] [r4] [r5]` binary for idempotent schema
  initialization using the same backend configuration, `*_FILE` secret mounts,
  and release verification (`SV1.2a`) as `fhir_axum-cli`.

## 0.6.2 — 2026-12-25

- A test that the server's log never holds what a client stored or searched for, at any
  level (`T11.7`, `O10.2`). Only the database ports had one. It found nothing.
- A test that an export leaves out what is deleted while it runs, and that a cancelled
  one gives up its place under the limit (`SV2.15`, `SV2.15c`).
- The database ports are at 0.7.8.

## 0.6.1 — 2026-12-25

- **Fixed:** clinical requests now receive `Retry-After: 2` on a `503` when the store
  has yet to initialise or cannot record a disclosure. The server still
  withholds the content on a failed disclosure by default (`SV2.4`, `SV3.12`,
  **F-234**).
- More tests: exports that cannot be written or read, a database that does not answer at
  the start (its password is not shown), and all five database servers (**F-212**).

## 0.6.0 — 2026-12-25

- **Added:** `FHIR_AXUM_BACKEND` can be `mysql`, `mariadb`, `mssql` or `oracle`
  (`SV1.10`), each with its own connection setting. The README lists them. Oracle
  needs Oracle Instant Client where the server runs, and takes one password for each
  FHIR version (`SV1.10a`).
- **Added:** a chain key for each of them, such as `FHIR_MYSQL_CHAIN_KEY`.
- **Changed** (library): `AnyStore` and `BackendConfig` have more variants and are
  `non_exhaustive`. Settings for SQLite and PostgreSQL are unchanged.
- **Fixed** on PostgreSQL: `GET /_history` could show half of a transaction (**F-228**,
  `fhir-postgresql` 0.7.6).

## 0.5.1 — 2026-12-24

- More tests of start-up and database failures (**F-212**), and an error path that
  could not occur is removed. No change in behaviour.

## 0.5.0 — 2026-12-23

- **Changed:** a schema whose `upgrade` is needed or unfinished stops the start
  (`L13`, **F-186**). Run the store's `upgrade` first.
- **Changed:** responses carry the stored time in `meta.lastUpdated`, `Location`
  names the version, and `fullUrl` is absolute. Set the new `FHIR_AXUM_BASE_URL`
  to the URL clients use (`SV2.21a`, **F-200**).
- **Changed:** more than one `If-None-Exist` header is a `400`, and `q=0` on the
  type the server sends is a `406` (**F-200**).
- **Fixed:** a busy or unreachable database answers `503` with `Retry-After`, and
  `/metrics` counts requests that time out (**F-199**). A `408` on a write does not
  mean that it was not stored (`SV2.4a`).
- **Fixed:** search pages are read together, and `_revinclude` runs for up to 100
  matches at a time (**F-192**).
- **Added:** SQLite history is signed when `FHIR_SQLITE_CHAIN_KEY` is set, as
  PostgreSQL's is with its own variable. The start logs a warning when no key is
  set, and a chain checkpoint for each release (`M3.16b`, `M3.16c`).
- **Security:** this version also has security fixes, so upgrade. Their detail goes
  into the audit register (`spec/databases/audit.md`) after the release.

## 0.4.9 — 2026-12-22

Not published on its own; 0.5.0 contains it.

- No change to the crate's code. The `fhir` dev-dependency is now path-only:
  `fhir` 5.1.0 depends on this crate (feature `server`), and a versioned
  dev-dependency would be a publication cycle.

## 0.4.8 — 2026-12-21

- No change to the crate's code. 0.4.7 was published without its changelog
  entry, so the tree no longer matched the published crate (`O10.11`).

## 0.4.7 — 2026-12-21

- **Dependencies:** dev-dependency `fhir` from `4.2.11` to `5.0.0` (the
  generator left the library; no API this crate used changed). No change to
  the crate's own code.

## 0.4.6 — 2026-12-20

- **Dependencies:** bumped `axa` from `0.25` to `0.26.1`, `snomed` from
  `0.59.0` to `0.60.0`, dev-dependency `rusqlite` (`bundled`) from `0.43` to
  `0.44`, and sibling path dependency floors (`fhir` `4.2.11`,
  `fhir-sqlite-{map,store}` `0.6.16`, `fhir-postgresql-{map,store}` `0.6.12`),
  and updated `Cargo.lock` (including `jiff` `1.1.1`; superseding Dependabot
  PRs #180–#183).
- **Tests:** folded stateless integration test suites (`config.rs`,
  `terminology_identity.rs`) and `requests` into `tests/main.rs`. The eleven
  `OnceLock`-initializing suites (`mount.rs` via `store::init` and the ten
  `app::boot` binaries) remain separate because `STORES`, `VERIFIER`, and
  `TERMINOLOGY` are process-lifetime `OnceLock`s. Fixed
  `tests/export_restart.rs` parsing when libtest prints the `... ` prefix on
  the same line as child `JOB_ID=` stdout under Rust `1.98`, and added unit
  tests in `controllers::fhir::negotiation_tests` covering `SV2.3a` refusal and
  precedence branches.

## 0.4.5 — 2026-12-16

- **Fixed** (**F-174**, `SV2.3a`): enforced FHIR® HTTP content negotiation and
  `PUT` body identity rules:
  - `Accept` / `_format` negotiation returns `406 Not Acceptable` with an
    `OperationOutcome` when an unsupported media type or format (or `q=0`
    exclusion) is requested, and accepts `application/fhir+json` / `application/json`
    (`_format=json`) on FHIR routes and `application/fhir+ndjson`
    (`_format=ndjson`) on Bulk Data output downloads.
  - `POST` and `PUT` require `Content-Type` `application/fhir+json`,
    `application/json+fhir`, or `application/json` (UTF-8), returning `415
    Unsupported Media Type` with an `OperationOutcome` otherwise.
  - `PUT /{version}/{type}/{id}` now refuses a resource body omitting `"id"`
    with `400 Bad Request` (`issue[0].expression = ["<Type>.id"]`).
- **Fixed** (`SV2.5a`, `H5.4e`): unified `If-Match: W/"0"` and
  `conditional_create` behavior for deleted resource IDs between `fhir-sqlite`
  and `fhir-postgresql` (`PUT` recreates at `v + 1` with `201`; `DELETE` returns
  `204`).

## 0.4.4 — 2026-12-13

- **Fixed** (`V9.4`, closes **F-172**): a create or update with a code
  outside a `required` value set, such as `"gender": "banana"`, now
  answers `422` with an `OperationOutcome` naming `V9.4` and the value
  set, and nothing is stored; it answered `201`. The check is in the stores'
  shared shredder (the same releases as below). What it does not cover is
  **F-176**. Test
  `requests::fhir::a_code_outside_a_required_value_set_is_refused`.

- **Fixed** (`db:R4.6`, closes **F-173**): `PUT` under an id outside
  `[A-Za-z0-9\-\.]{1,64}` now answers `422` with an `OperationOutcome`
  naming `R4.6`, and nothing is stored. `PUT /r5/Patient/a%2Fb`,
  `bad%20id`, `x_y` and `%C3%A9` each answered `201`. The check is in the
  stores' shared shredder, so this release requires `fhir-sqlite` 0.6.13 and
  `fhir-postgresql` 0.6.11. Resources stored under such an id before stay
  readable and deletable (`db:R4.6a`). Test
  `requests::fhir::an_id_outside_the_fhir_id_production_is_refused`.

## 0.4.3 — 2026-12-10

- **Fixed** (`SV2.6`): the refusals that come from the layers around the
  handlers now carry an `application/fhir+json` `OperationOutcome`. A method
  the path does not serve (`405`), a body over the limit (`413`), an unrouted
  path (`404`) and a refused cross-site write (`403`) answered
  `application/problem+json`, which a FHIR® client cannot read. The status and
  the other headers (`Allow`, the request id) are unchanged, and the text names
  the kind of refusal only (`SV2.7`). New middleware `app::fhir_errors`; test
  `refusals_outside_the_handlers_carry_an_operation_outcome`, which fails on
  all three statuses with the layer removed (`T11.10`). A request timeout is
  mapped the same way and is not tested.

## 0.4.2 — 2026-12-10

- **Fixed** (`SV2.20`): `$expand` with an `offset` past the end returned `500`
  after the upgrade to `snomed` 0.59, which refuses it itself as
  `FhirError::InvalidPaging`; it is a `400` `OperationOutcome` again. Caught by
  `tests/in_process.rs` (2026-12-10). Likewise a non-SNOMED value set URL, which
  0.59 reports as an unsupported *system*, is again refused as "not a SNOMED CT
  implicit value set" (`tests/requests/terminology.rs`).
- **Changed:** `snomed` 0.56.1 → 0.59.0; lockfile refreshed (`rustls` 0.23.48,
  `tokio-postgres` 0.7.19, `deadpool-postgres` 0.15.0); the live
  PostgreSQL CI job now runs PostgreSQL 19.

- **Added** (`SV3.12`, `PR12.5`): specified fail-closed disclosure logging
  (and `FHIR_AXUM_DISCLOSURE_FAIL_OPEN` opt-out) across all clinical disclosure
  sites (`read` incl. `304`/`404`/`410`, `vread`, conditional create, `search`,
  `_history`, `$export-file`), updated `README.md`, and verified all paths in
  integration tests.
- **Added** (`SV4.2`): bounded concurrent in-flight request load shedding via
  `FHIR_AXUM_MAX_IN_FLIGHT` (default `512`, `>= 1`), returning `503 Service
  Unavailable`, `Retry-After: 1`, and an `application/fhir+json`
  `OperationOutcome` before reaching storage.
- **Fixed** (`SV2.5`, `SV2.5a`): `If-Match` rejects duplicate headers and
  non-canonical values (`W/1`, `"1"`, `1`, `W/"1`, `W/1"`, `W/"+1"`), requiring
  exact weak ETag `W/"<digits>"`.
- **Fixed** (`SV2.6`, `SV2.7`, **F-138**, **F-161**): non-integer `vread` version ids return a `400`
  `application/fhir+json` `OperationOutcome` without echoing the submitted
  segment, after `SV2.2` version routing; malformed JSON request bodies no
  longer format `serde_json::Error` `arbitrary_precision` payloads into
  `OperationOutcome.diagnostics`.
- **Fixed** (`SV2.16`): forward `_include` validates its optional 3rd
  target-type segment against mapped resource types and allowed reference
  targets, refusing invalid values with `400` without echoing them.
- **Added** (`SV2.8`–`SV2.10`, `SV2.13`, `SV2.22`): `/metadata` now emits
  `conditionalRead: "not-match"` and per-resource `searchParam` entries derived
  from compiled `RelMap` search definitions plus `_id` and `_lastUpdated`
  (omitting deferred zero-target parameters), validated with `fhir::validate::Validate`
  across R3/R4/R5 and checked against `doc/fhir-feature-support.md` by
  `metadata_and_feature_support_doc_agree`.
- **Added** (`SV2.6`, `V9.3`): element-level `422` validation failures and
  `400` body-identity refusals now populate `OperationOutcome.issue[0].expression`
  with the failing FHIRPath location and map causes to specific FHIR `IssueType`
  codes (`required`, `value`, `invariant`, `structure`) without echoing submitted
  values (`SV2.7`), verified by
  `validation_and_identity_failures_carry_fhirpath_expression_and_issue_code`.
- **Fixed** (`SV2.20`, **F-164**): `ValueSet/$expand` now emits
  `expansion.identifier` (`urn:uuid:…`, required `1..1` in STU3 and `0..1` in
  R4/R5), verified against `fhir::{r3,r4,r5}::resources::ValueSet` alongside
  R3/R4 omission of R5-only `$lookup` `definition`.
- **Changed:** updated `jiff` (`1.1`), `serde` (`1.0.230`), `fhir` (`4.2.10`),
  `fhir-sqlite` (`0.6.11`), and `fhir-postgresql` (`0.6.10`) dependencies, and
  updated the `SV2.18` `POST /{version}` `501` `transaction` Bundle refusal
  text and spec note so it cites unbuilt HTTP Bundle entry dispatch rather than
  claiming `SqliteStore::transact_audited` is unsupported.
- **Added** (`SV2.20`): added pure RF2 release-identity inspection
  (`terminology::detect_release_identity` and `check_version_evidence` over
  active `ModuleDependency` `900000000000534007` rows) without altering
  existing `SV2.20` startup behavior.
- **Tests** (`SV2.15a`, `M3.18`, `SV2.20`): added multi-process `$export`
  orphan cleanup across a real OS process restart (`tests/export_restart.rs`),
  end-to-end HTTP `purge` boundary verification (`tests/purge_surface.rs`), the
  synthetic clinical-safety acceptance suite (`tests/clinical_acceptance.rs`),
  loaded/unloaded bidirectional terminology support drift checks in `fhir.rs`,
  multi-release `R3`/`R4`/`R5` terminology wire-contract tests
  (`tests/terminology_releases.rs`, mutation-verified), three-outcome SNOMED CT®
  release-identity fixture tests (`tests/terminology_identity.rs`,
  mutation-verified), deterministic two-size `$expand` paging correctness and
  release benchmark suite (`tests/terminology_bench.rs`), and CLI / empty-mount
  / export / terminology error-path tests (`tests/cli.rs`, `export.rs`,
  `terminology.rs`).

## 0.4.1 — 2026-12-07

**Fixed** (**F-159**, `SV1.2a`): the server refuses to start with a map asset for
another release, or one the installed schema was not generated from. If it now
refuses, run the store's `upgrade`, or point `FHIR_AXUM_ASSETS` at the assets
the schema was installed from.

**Fixed** (**F-157**): through `fhir-sqlite` 0.6.10, a date search with a time of
day no longer matches or misses a stored day wrongly.

## 0.4.0 — 2026-12-07

**Security:** requires `serde_json` 1.0.157 or later (RUSTSEC-2026-0649 and
RUSTSEC-2026-0650). With an earlier version, an authenticated client could end
the server process with a small, deeply nested request body. `fhir-loco` is
affected too: run `cargo update -p serde_json` and rebuild.

**Renamed from `fhir-loco`, and no longer built on Loco.** The crate is now plain
Axum with [`axa`](https://crates.io/crates/axa) 0.25. The FHIR® API is
unchanged except as listed here.

To move from `fhir-loco` 0.3.13:

- Rename every `FHIR_LOCO_*` variable to `FHIR_AXUM_*`. The server refuses to
  start while an old one is set.
- Replace `LOCO_ENV` with `APP_ENV`. **A release build without it is
  production.** The YAML files in `config/` are gone: use environment variables.
- The binary is `fhir_axum-cli`; `task`, `db` and `health` have nothing to do.
- Metrics are `fhir_axum_http_*`. The refusal header is `x-fhir-axum-reason`.
- The CapabilityStatement names the software `fhir-axum`.

Behaviour that changed:

- A read with a matching `If-None-Match` is now `304` (`SV2.22`).
- Responses carry security headers and `x-request-id`; production adds HSTS.
- A browser's cross-site write is refused with `403`.
- Compressed request bodies are decoded; the body limit counts decoded bytes.
- Unmatched methods and framework refusals are problem details (RFC 9457).
- Open connections are capped at 10,000, and slow or idle connections time out.

## 0.3.13 — 2026-12-06

**Changed** (**F-156**): a conditional create or delete with an empty search value,
such as `?family=`, is now refused instead of acting on a lone resource.

Search now honours the escapes `\|`, `\$` and `\\` (**F-150**, `P6.2g`).

With the SQLite backend, the data files now run in WAL mode (**F-131**), so
each has `-wal` and `-shm` files beside it.

### Fixed

- History entries' `response.lastModified` is now an RFC 3339 instant in UTC,
  usable as `_since` (`SV2.17`, **F-128**). It was the backend's stored text.
- `/metadata` is now valid in each release's model (**F-126**): it has a
  `date`; under R3 it has `acceptUnknown`, and its operations are on `rest`
  with Reference definitions; an empty `searchInclude` is omitted. **R3 clients
  that read operations from `rest.resource` must now read `rest.operation`.**

Fixed (**F-138**, `SV2.7`): error responses no longer repeat submitted values, such as ids, `If-Match` text or parameter values. **The `diagnostics` text changed**; a client that matched on it must not.

Fixed (**F-139**, `SV2.17a`): instance `_history` serves `_count` and `_since`. **Any other parameter, `_format` included, is now refused with `400`** where it was ignored.

Fixed (**F-140**, `SV2.21`): search results, included resources, history entries and `$export` lines now carry `meta.versionId`. **Their bytes differ from before** for the same stored data.

Fixed (**F-141**, `SV2.15b`): export files are streamed instead of read into memory.

Changed (**F-141**, `SV2.15c`): at most `FHIR_LOCO_EXPORT_MAX_JOBS` exports run at once (default 4). **A kick-off over the limit is now `503` with `Retry-After`.** New direct dependency: `tokio-util`.

## 0.3.12 — 2026-12-03

Mounts `fhir-sqlite` 0.6.7 and `fhir-postgresql` 0.6.6, whose search fixes (**F-112**–**F-118**) can change what a search returns from the same data. Dependency updates.

### Fixed

- `DELETE /{version}/{type}/{id}` honours `If-Match` (`SV2.5a`, **F-120**). It
  was ignored, so a client holding a stale version deleted newer data. A stale
  version is `412` and deletes nothing; an unparseable header is `400`.
- Searchset Bundles carry `self` and, when more matches exist, `next` links
  (`SV2.12a`, **F-123**). Without `next`, a client following links stopped
  after the first page.
- A failed deletion of export files, on cancel, expiry or a failed export, is
  logged and retried by later sweeps (`SV2.15a`, **F-125**). The job was
  forgotten and removal reported as done, leaving patient data on disk. Access
  is still revoked at once.

### Changed

- Create, conditional create and conditional delete refuse a request carrying
  `If-Match` with `400` instead of ignoring it (`SV2.5b`).

## 0.3.11 — 2026-12-01

`$expand` with no `count` now refuses an expansion over 1000 concepts with `too-costly` instead of returning a truncated first page; token verification reports a claims failure (expired, wrong `iss`/`aud`) in preference to another key's signature failure during rotation; a bad `FHIR_LOCO_EXPORT_TTL_SECS` is a 500, not a 404 (TTL `0` is valid: exports expire at once). Mounts the regenerated relmaps and shared search fixes of the 0.6.x ports. Version bump to clear O10.11: 0.3.10 is published and the source moved. (0.3.10 shipped without a changelog entry.)

## 0.3.9 — 2026-11-27

### Added

- SNOMED CT® terminology operations (`SV1.11`, `SV2.20`): `GET`
  `CodeSystem/$lookup`, `CodeSystem/$subsumes` and `ValueSet/$expand` over an
  RF2 release loaded at boot from `FHIR_LOCO_SNOMED_RF2`, with optional
  `FHIR_LOCO_SNOMED_VERSION` and `FHIR_LOCO_SNOMED_LANGUAGE_REFSET`. Backed by
  the `snomed` 0.56.1 crates, which have no dependencies of their own. Unset,
  the routes answer `404` and the CapabilityStatement does not declare them.

### Security

- Every FHIR and `$export` route now refuses a request without a verified
  PASETO credential with `401` before any handler runs (`SV3.1`). The read
  handlers (`read`, `vread`, `search`, the three history scopes) previously
  checked the token only inside the disclosure logger, which recorded the
  attempt and then returned the resource. Refused attempts are still written
  to the access log (`PR12.5`). `/{version}/metadata` is gated too: SV3.1's
  "every request" applies to the CapabilityStatement (owner decision
  2026-11-26).

- A read whose disclosure cannot be recorded is refused with `503` and no
  content (`PR12.5`), instead of being served with only an error log.
  `FHIR_LOCO_DISCLOSURE_FAIL_OPEN=true` restores serving, read once at boot
  and logged as a warning. A refused credential still answers `401`.

- A resource missing a required element (`V9.1`) is refused with `422` and
  an OperationOutcome naming the element (`V9.3`), instead of being stored
  (SQLite and PostgreSQL maps now carry minimum cardinality, **F-111**).

### Fixed

- A refused credential (`401`) now carries an `OperationOutcome` as
  `application/fhir+json` (`SV2.6`, `SV2.3`) instead of a `text/plain` body,
  from the `require_credential` gate, the mutating handlers and the export
  routes alike; `WWW-Authenticate: Bearer` is unchanged and the body names
  only what was wrong with the request (`SV2.7`). Thanks to maxfunke (#142).

- Exported NDJSON files no longer outlive a restart: at boot, job
  directories left by a previous process are deleted (UUID-named ones
  only), and expired jobs are swept on a timer rather than only at the next
  kick-off.
- A read keeps the stored `meta` (`security`, `tag`, `profile`) and adds
  `versionId` to it, instead of replacing `meta` with `{versionId}`.
- `read` and conditional create take body and version from one store call;
  `vread` reads once instead of twice.

## 0.3.9 (earlier note) — 2026-11-24

Version bump only: the tree had diverged from the published 0.3.8 (O10.11); no behaviour change beyond what is already in the source.

## 0.3.8 — 2026-11-15

Maintenance release. Manifest requirements raised: `loco-rs` 1.2 -> 1.3, `tokio` 1.53 -> 1.54, `rstest` 0.27 -> 0.28; lockfile refresh.

## 0.3.7 — 2026-10-16

Maintenance release. Lockfile refresh (`tokio`, `zeroize`, `uuid`, `insta`), and `RUSTSEC-2024-0449` (`unsafe-libyaml` unmaintained, via `loco-rs`) recorded in `deny.toml` with its reasoning.

## 0.3.6 — 2026-10-05

Dev-dependency and lockfile maintenance: `rstest` 0.26 -> 0.27 (the manifest
requirement moves, which is why this is a version and not only a lockfile
change; Dependabot #89 changed the lockfile alone and could not satisfy
`--locked`), `clap` 4.6.7 and `thiserror` 2.0.21 in the lockfile (#90, #91).
No change to the REST surface. Not yet published.

## 0.3.5 — 2026-10-04

Dependency maintenance only: `loco-rs` 1.0 -> 1.2, lockfile refreshed
(including `rustls` 0.23.45, RUSTSEC-2026-0285, and the `fhir-sqlite`
`getrandom` 0.4 move). No change to the REST surface.


## 0.3.4 — 2026-09-04

`spec/index.md`'s "honest summary" paragraph was corrected in a repo-wide
documentation audit: it had drifted stale, still naming `SV2.14`, `SV2.15`,
`SV3.11`, and `SV4.3` as unmet a month after each was met (and now
`SV2.19`, shipped in 0.3.3, moves the same way if restated as-is). Fixed by
no longer restating a status that can drift a second time — the paragraph
now points at each id's own status line instead. Accurate against the
source tree, but the already-published 0.3.3 artifact still carried the
stale paragraph, since crates.io versions are immutable.
`check-published-match.sh` caught it on the next hosted run (O10.11),
exactly as designed. No source change beyond `spec/index.md` and this
entry.

## 0.3.3 — 2026-09-03

**Conditional delete** (`SV2.19`): `DELETE /{version}/{rtype}?params` is
now served — a routing gap on top of a store capability that already
existed on both mountable backends (`fhir-postgresql`, `fhir-sqlite`),
proposed in `tasks.md`'s capability roadmap and closed the same day. No
match and single match both answer `204` (deletion is idempotent, the
same rule instance-level `DELETE` already followed); more than one match
answers `412` with the same reason shape `SV2.14`'s conditional create
uses; no criteria at all is refused with `400` rather than treated as
"delete the type's one resource if it has exactly one" — silently
allowing that turns a missing query parameter into a request that can
delete an entire type. The `CapabilityStatement` declares
`conditionalDelete: "single"`. Verified end to end against both mounted
backends: `conditional_delete_serves_all_outcomes` (SQLite, all three
store outcomes plus the no-criteria refusal) and a new slice in
`tests/pg_backend.rs` against a live PostgreSQL 18 container — not
assumed from the shared code path, since the postgres backend's own
`FHIR_LOCO_TEST_PG=1` suite self-skips without it (the exact trap
`spec/databases/audit.md`'s `T11.12` names). `cargo fmt`/`clippy -D
warnings` clean.

## 0.3.2 — 2026-09-02

`rstest` 0.25 → 0.26 (already reflected in `Cargo.lock`; the manifest
requirement was fixed to match in a prior commit that missed bumping this
crate's own version). `AGENTS.md` and `CLAUDE.md` added since 0.3.1
published. Released as a patch because 0.6.0/0.3.1-era `fhir-postgresql`
and `fhir-sqlite` path dependencies moved and this crate embeds their
build graph — `O10.11` requires the published version to match its
source, and this is exactly the gap `check-published-match.sh` closed the
same day (F-98/F-102) — this release is verified against the *fixed*
gate, not the one that missed it. `cargo fmt`/`clippy -D warnings` clean;
full test suite (41 tests across `config`, request/response, home, and
the Postgres backend) green.

## 0.3.1 — 2026-08-29

Companion release for `fhir-sqlite` 0.6.1 and `fhir-postgresql` 0.6.1
(`sha2`/`sha3` dependency bumps): this crate's own `Cargo.lock` needed
regenerating too, since it embeds `fhir-sqlite-store`/`-map` and
`fhir-postgresql-store`/`-map` as path dependencies and therefore shares
their build graph. Dependabot cannot see this — its updates are scoped to
one directory and it has no way to know a *sibling* workspace's lockfile
also needs regenerating. `cargo check --locked` now passes (it failed
before this release, exactly the gap this patch closes); the request
suite (in-process against `fhir-sqlite`, no server) re-run, all green. No
source change beyond the regenerated lockfile.

## 0.3.0 — 2026-08-29

**MSRV declared for the first time: 1.96.** `RV1.4` was unmet here until now
— the six ports promised 1.90 and CI built on exactly that toolchain, but
this crate's own floor had never been measured. Measured against loco-rs
and axum with `cargo +1.96 check --all-targets --locked` before being
written down, per `RV1.5` (current `RV1.1` ceiling, spec
`spec/rust-msrv-n-minus-2/`). CI gained a matching `msrv` job
(`.github/workflows/fhir-loco-ci.yml`).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
