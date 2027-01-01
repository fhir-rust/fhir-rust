# Changelog

All notable changes to the **repository as a whole** are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Individual crates are versioned independently under
[Semantic Versioning](https://semver.org/spec/v2.0.0.html), and each family
keeps its own changelog with the detail this one summarises:

| Family | Changelog |
| --- | --- |
| Model | [`fhir/CHANGELOG.md`](fhir/CHANGELOG.md) |
| Databases | [postgresql](fhir-postgresql/CHANGELOG.md) · [sqlite](fhir-sqlite/CHANGELOG.md) · [mysql](fhir-mysql/CHANGELOG.md) · [mariadb](fhir-mariadb/CHANGELOG.md) · [mssql](fhir-mssql/CHANGELOG.md) · [oracle](fhir-oracle/CHANGELOG.md) |
| HTTP surface | [`fhir-axum/CHANGELOG.md`](fhir-axum/CHANGELOG.md) |

## 2027-01-01 — ports 0.9.1, `fhir-axum` 0.8.1, `fhir-store` 0.6.0 and `fhir` 6.1.0

Fixes from the [audit of 2026-12-31](docs/audits/2026-12-31.md).

- **Run `upgrade` once on every existing database**, after a backup: all 18
  maps changed. `fhir-axum` now has a command for it, `fhir_axum-cli upgrade`.
- R3 `Patient?deceased=true` includes patients recorded with a death date, and
  `Timing` and `Range` elements are searched.
- A search parameter that cannot be searched in full is refused, and so is
  `_sort` by a parameter that covers several elements.
- `fhir-axum`: the disclosure log has a record for each resource returned, and
  `PUT` with `If-None-Match: *` answers `412` where the resource exists.
- **Upgrade the programs that write and verify the audit chain together.**
  `fhir-store` 0.6.0 writes a new form of the history pre-image. Rows written
  before still verify, and older programs report new rows as breaks.
- `convert::strict` refuses more of what the target release refuses, and
  `fhir fake` draws codes from required value sets, so a seed gives different
  output (`fhir` 6.1.0, `fhir-cli` 0.3.3).

## 2026-12-30 — ports 0.9.0 and `fhir-axum` 0.8.0: stricter writes, new maps

Written on 2026-12-31, after the release. These versions were published before
hosted CI ran on their commit, and six workflows then failed
([audit of 2026-12-31](docs/audits/2026-12-31.md), finding 3).

- **Breaking:** all six database ports 0.9.0, and `fhir-axum` 0.8.0 over them,
  refuse writes that were accepted before: a partial `instant`, an extension
  `url` or primitive value of the wrong form, and an invalid `contained`
  resource (`V9.1a`, F-190).
- All 18 maps changed, so run `upgrade` once on every existing database.
  `fhir-axum` 0.8.0 does not start on a database that has not had it.
- `Patient?deceased` now searches on R4 and R5, and `deceased` on R5 `Person`
  and `Practitioner` (P6.1, F-38).
- `fhir` 6.0.0 and `fhir-r5` 5.0.0 were released the same day. See
  [`fhir/CHANGELOG.md`](fhir/CHANGELOG.md).
- Known defects, fixed in 0.9.1 and `fhir-axum` 0.8.1: R3
  `Patient?deceased` (F-241), and `contained` types outside a narrowed map
  (F-242).

## 2026-12-29 — restricted search paths (F-38), F-239/F-240 closed, SV4.1 check parity

- Compiled scalar `where(col='literal')` search paths (`email`, `phone`,
  `composed-of`, `depends-on`, `derived-from`, `predecessor`, `successor`)
  with row-local `RowFilter` enforcement across all six ports (direct search,
  chains, and `_include`), and tightened `where()` to a strict allowlist so
  R5 `QuestionnaireResponse.item-subject` (`where(extension(...).exists())`)
  is refused rather than silently matching all Reference-valued answers
  (P6.1, F-38, F-240). All 18 maps regenerated: R3 1,343/1,362, R4
  1,621/1,697, R5 1,870/1,972.
- Closed F-239: verified Oracle live migration for R4 `InsurancePlan`
  aliases, extended `backfill_norm` on SQL Server and Oracle to backfill
  standalone adjunct columns (no paired `_norm`), and fixed Oracle empty-fold
  counting and idempotency (O10.4a, U4a).
- `fhir_axum-cli check` now also validates `FHIR_AXUM_EXPORT_DIR`,
  `FHIR_AXUM_DB`, SNOMED CT environment settings, and non-UTF-8 `FHIR_LOCO_*`
  names consistently with `start` (SV4.1).
- R4 `InsurancePlan.name` now searches both the name and all aliases on
  all six ports. Run `upgrade` on existing R4 databases to backfill alias
  keys, including the exact-match keys on SQL Server and Oracle (F-239).
- All six ports now support R5 `Appointment.requested-period` (P6.1).
  Run `upgrade` once on existing R5 databases to add the search index.
- The map check now verifies the search inventory across all six ports and
  lists deferred parameters by release (`scripts/check-map-sizes.py --deferred r5`).
- All six stores now reject unsupported filters in a reference chain
  even when its target type cannot match (P6.5, F-238).
- Added shared R5 HTTP regression tests for reconstruction, history,
  name folding, reference target types, refused modifiers and numeric
  precision on all six backends (F-108 to F-110, SV1.10).
- Removed disk cleanup from the nine dependency audit jobs. Each workspace
  still runs `cargo deny --all-features check`.

- Added an optional glibc server image with verified Oracle Instant Client
  libraries and a disposable Oracle R5 smoke test. The default image stays
  static. The TLS test now runs a pinned helper and mounts only its fixture.
- PostgreSQL and MariaDB launchers now check readiness when reusing a
  running test database.

- PostgreSQL 19 and MariaDB 11.4 test containers now build from signed
  packages on digest-pinned Fedora 45 and AlmaLinux 9 bases. The local
  and CI jobs share recipes. Both architectures can be mirrored to Zot.
- Inactive Woodpecker mirrors bootstrap Rust from the pinned Fedora base.
  Port release definitions build and verify the map, generator and store
  archives for the matching workspace tag.
- MySQL live tests use Oracle's pinned Community Server images for amd64
  and arm64. MySQL and MariaDB check the installed table and trigger counts
  and fail required schema runs when the SQL client is missing.
- Release builds use the requested tag's commit and check the package version.
  All six generator crates have new patch versions for the install profile change.
- PostgreSQL TLS checks write and read a Patient. All six generators check
  the example archive contents and count validation exceptions separately.
- The benchmark pages distinguish historical timings from current map sizes.
  `bin/test-benchmarks` can check PostgreSQL and SQLite write rates.
- The server CLI checks listener and service settings before reporting success.
  Export downloads distinguish missing files from internal failures.
  The fake-data CLI rejects a zero repeat limit.

## Release history

**Tags and GitHub releases both exist as of 2026-08-26.** Every
independently-versioned unit is tagged and carries a GitHub Release —
`spec/git-tags-name-published-versions/index.md` — so `releases.atom` is a
live feed and `PM-70` is closed. Commits and tags are signed from 2026-08-27
onward; everything before that date is unsigned and stays that way
(`MAINTAINERS.md`). Dates below are commit dates.

History before 2026-08-01 belongs to the separate projects this monorepo was
assembled from, and lives in the per-family changelogs above.

## 2026-12-27 — The container image lists its crates

- The `fhir-axum` image includes `Cargo.lock`, so that a vulnerability scanner
  sees its crates.

## 2026-12-27 — Search completeness, startup and history

- `fhir-axum` 0.7.1 counts resolved includes across both directions, rejects
  more than 1,000, and uses each router's configured URL after startup retries.
  Export tests cover deletion between listing and reading a page.
- `fhir-store` 0.5.1 shares history calculations across PostgreSQL, MariaDB,
  MySQL, SQL Server and Oracle 0.8.1. No database upgrade is needed.
- Coverage checks now enforce both the earlier LLVM summary floors and
  the per-source-line floors. Updated `axa` and `async-trait` lockfiles.

## 2026-12-26 — MSRV 1.99, dependency updates, ring removed (all 36 crates)

- **Breaking (MSRV):** Rust stable updated to `1.101.0` (`rust-toolchain.toml`,
  `Containerfile`); raised `rust-version` from `1.98` to `1.99` (`RV1.1`,
  `RV1.6`) across all 43 `[package]` manifests in all nine workspaces.
- **Versions:** `fhir-store` `0.5.0`, all six database ports `0.8.0`,
  `fhir-axum` `0.7.0`, `fhir-core` `3.5.0`, `fhir-derive-macros` `1.7.0`,
  `fhir-r2`..`r6`/`r4b` `4.4.0`, `fhir-fake` `0.3.0`, `fhir` `5.2.0`,
  `fhir-cli` `0.3.0`, `fhir-r1`/`r10` `0.0.6`, and `fhir-r7`..`r9` `0.0.7`.
- **Changed:** upgraded `mssql` `3.0 -> 4.3.1` (dropping `ring` completely from
  every workspace's build graph so all nine `deny.toml` files now ban `ring`),
  `axa` `0.26 -> 0.31`, `snomed` `0.60.0 -> 0.67.1`, `pasetors` `0.8 -> 0.9`
  (explicit `version4::PublicToken`), `quick-xml` `0.42 -> 0.43`, `rand_chacha`
  `0.9 -> 0.10` (unchanged pinned ChaCha8 stream), plus `tokio 1.55.0`,
  `thiserror 2.0.24`, `uuid 1.30.0`, `rustls 0.23.49`, and all 10
  `fhir-rust.github.io` npm packages. Supersedes Dependabot PRs `#188`–`#205`.
- **Fixed:** `fhir-r2`..`r6` README dependency examples corrected to
  `fhir = "5"` (**F-223**, emptying `EXEMPT` in `check-readme-versions.sh`), and
  `fhir/llms.json` winget identifier corrected to `fhir-rust.fhir`.
- No database `upgrade` is needed.

## 2026-12-26 — fhir-axum 0.6.3, rootless Podman containerization

- **Added:** `fhir-axum` 0.6.3 supports `*_FILE` secret mounts for database connection
  strings, Oracle per-release passwords, PASETO `v4.public` verification keys, and
  audit-chain HMAC keys across all six backends (refusing dual direct+file settings and
  group/other-readable secret files on Unix; `SV3.5`, `SV4.1`), and ships
  `fhir_axum-init [r3] [r4] [r5]` for idempotent schema initialization (`SV1.2a`).
- **Added:** rootless Podman `Containerfile` building static `musl` binaries into a
  non-root (`65532:65532`) `FROM scratch` OCI image with SHA-256 digest-pinned
  `containers/images.lock`, `scripts/container-{build,smoke-test,verify-release,test-independence}.sh`,
  `scripts/check-containers.sh` (15 mutation assertions, `T11.10`), a sliced minimal
  Debian shared base (`containers/base/`), and `.github/workflows/containers-ci.yml`
  (`spec/containerization-with-podman/`).
- No database `upgrade` is needed; the six database ports remain at 0.7.8 and
  `fhir-store` at 0.4.2.

## 2026-12-25 — ports 0.7.8, fhir-axum 0.6.2

- Tests only. Among them: nothing a client stored or searched for reaches the server's
  log (`T11.7`), an export of a server in use (`SV2.15`), and an `upgrade` of more
  values than one batch holds (`L14`).
- **Changed:** `bin/test-coverage` counts a line once any test has run it (**F-212**).
  MySQL and MariaDB reach 99%, as four other workspaces had.
- No `upgrade` is needed.

## 2026-12-25 — ports 0.7.7, fhir-axum 0.6.1, fhir-store 0.4.2

- **Fixed:** on a busy machine `fhir-oracle` could open a store that failed every request
  (**F-235**), and reported a timeout opening a session as a lasting fault (**F-233**).
- **Fixed:** two `503` answers of `fhir-axum` did not say when to try again (**F-234**).
- More tests in all six ports, `fhir-store` and the server (**F-212**). Among them: an
  `upgrade` that moves data does not drop a column that is not empty (`O10.4c`).
- **Changed:** `fhir-mssql` makes two fewer round trips for a fetch or a search.
- No `upgrade` is needed.

## 2026-12-25 — ports 0.7.6, fhir-axum 0.6.0, fhir 5.1.1

- **Added:** `fhir-axum` serves from MySQL, MariaDB, SQL Server and Oracle too
  (`SV1.10`). It could use SQLite and PostgreSQL.
- **Added:** those four ports have `get_versioned`, `get_all`, `refs_of`,
  `access_log_for` and `installed_map`. PostgreSQL and SQLite had them or the like.
- **Changed:** on those four, an error that says the server is away is
  `StoreError::Pool`; it was `Db`.
- **Fixed:** `fhir-mssql` reports why a connection failed, at once, rather than a
  time-out after 30 seconds.
- **Fixed:** `fhir-postgresql` could put half of a transaction on a history page over all
  types (**F-228**), and a version from just before the requested time (**F-231**).
- **Fixed:** the four ports above said that an erased resource was active (**F-229**).
- **Fixed:** in all six ports a conditional create refuses a resource of another type than
  it searches (**F-230**).
- `fhir` 5.1.1 uses the new `fhir-axum` in its `server` feature. No `upgrade` is needed.

## 2026-12-25 — ports 0.7.5

- **Added:** MySQL, MariaDB, SQL Server and Oracle have conditional create and delete,
  several writes in one transaction (`transact_audited`), `history_page` and
  `status`. PostgreSQL and SQLite had them.
- **Fixed:** on Oracle a search could fail while others stored their first resources
  (**F-227**).
- **On those four, run `upgrade` once on an existing schema.** It adds one index to
  each history table; without it a history page reads whole tables.

## 2026-12-25 — ports 0.7.4

- **Added:** on MySQL, MariaDB, SQL Server and Oracle, `put_audited` and
  `delete_expected_audited` write or delete only at the version the caller expects.
  PostgreSQL and SQLite had them.
- **Fixed:** on SQL Server and Oracle, a version's time could be earlier than the
  previous version's, so a client polling history could miss it (**F-226**).
- No `upgrade` is needed.

## 2026-12-25 — ports 0.7.3

- **Fixed:** `fhir-mysql` and `fhir-mariadb` store texts over 64 KB, such as most
  attachments; they refused them (**F-224**). **An existing schema needs one
  `upgrade`,** which rebuilds its tables, so allow time on a large database.
- **Fixed:** valid dates at the edges of the calendar are stored on SQL Server,
  Oracle and MariaDB (**F-225**).
- **Tests:** all six ports store and read back values a database could change.
- `fhir-ci` takes 25 minutes instead of 94: tests and fuzz targets are no longer
  compiled with full optimisation.

## 2026-12-24 — ports 0.7.2, `fhir-store` 0.4.1, `fhir-axum` 0.5.1, `fhir-derive-macros` 1.6.6

- **Fixed:** the ports' generator stops when the definitions directory it is given
  is not there; it used others without a word (**F-220**).
- **Fixed:** on Oracle, a token search on a map without digest columns (**F-222**).
- **Documentation:** crate READMEs named old versions to depend on, without the
  security fixes since, and denied two stores that exist (**F-223**).
- **Tests:** coverage is 97 to 99% of lines, from 95 to 97 (**F-212**). New tests
  cover the check an upgrade makes before it drops old columns, in all six ports,
  and a database that goes away and comes back, in `fhir-axum`.
- `fhir-derive-macros` marks what it derives as derived, so that coverage tools do
  not count it. No `upgrade` is needed for any of this.

## 2026-12-24 — `fhir-cli` 0.2.2

- **Changed:** `fhir fake` without `--seed` takes a random seed from the
  operating system. It used the time in nanoseconds, so two runs started together
  had nearly the same seed. The seed is still printed to stderr, and `--seed` with
  it and the same other options repeats the run exactly. The output for a given
  seed is unchanged.
- This entry is not in `fhir/CHANGELOG.md`, which is part of the published `fhir`
  5.1.0 and changes only with its version (`O10.11`).

## 2026-12-23 — the six database ports 0.7.1

- A search for a bare code or on `_lastUpdated` reads an index on PostgreSQL,
  MySQL, MariaDB, SQL Server and Oracle (**F-216**). Needs one `upgrade`.
- Oracle refuses `TRUNCATE` of a history table (**F-215**) and an empty string,
  which it lost (**F-219**). PostgreSQL refuses what it cannot hold (**F-218**).
  All six refuse an integer written `-0` (**F-217**).
- The register has the detail of the eight withheld security findings, fixed in
  0.7.0 of the ports and `fhir-axum` 0.5.0.
- `fhir-cli` 0.2.1 is in the Homebrew tap and the apt repository.
- The source mirrors are GitLab and Codefloe (codefloe.com), no longer Codeberg.

## 2026-12-23 — fixes for the audit of 2026-12-22

Versions: `fhir-store` 0.4.0, the six database ports 0.7.0, `fhir-axum` 0.5.0,
`fhir` 5.1.0, `fhir-core` 3.4.0, `fhir-r2` to `fhir-r6` 4.3.0, `fhir-fake`
0.2.0 and `fhir-cli` 0.2.1.

- Fixes for the findings of the 2026-12-22 audit (`docs/audits/2026-12-22.md`, deleted 2026-12-30; in git history); the
  [register](spec/databases/audit.md) says how each was tested and what is still
  open. Each family's changelog has the detail.
- Every existing database needs one `upgrade` with these versions, and some APIs
  change. The changelogs of `fhir-store`, the ports and `fhir-axum` say which.
- `fhir` command: `.github/workflows/fhir-cli-release.yml` also builds Windows
  programs (x64 and Arm64), and `scripts/release-winget.py` writes the manifests
  for winget. The package is not in winget until Microsoft accepts them.

## 2026-12-22 — `fhir` is a thin wrapper over everything

- `fhir` 5.1.0 adds features `fake`, `sqlite`, `postgresql`, `mysql`,
  `mariadb`, `mssql`, `oracle` and `server`, re-exporting the matching crates
  (`fhir/spec` `R12.19`, `R12.20`). With it: `fhir-core` 3.4.0,
  `fhir-fake` 0.2.0, `fhir-cli` 0.2.1 and `fhir-axum` 0.4.9.
- Fixed: the MySQL and MariaDB stores panicked on a TLS connection when the
  build also compiled in rustls's `ring` provider, as `fhir`'s `mssql` feature
  does (`fhir-mysql`, `fhir-mariadb` 0.6.13).
- `fhir` command binaries are now built by
  `.github/workflows/fhir-cli-release.yml` rather than on a laptop; Homebrew
  and apt ship those files.

## 2026-12-22 — released; `brew install fhir` and `apt install fhir`

Published from `69ca5e5` after all hosted workflows passed on it: `fhir` 5.0.1,
`fhir-fake` 0.1.0, `fhir-cli` 0.2.0 and `fhir-axum` 0.4.8, with signed tags,
GitHub releases and CycloneDX SBOMs. `check-published-match.sh`: 36 matched,
0 mismatched (`agents/release.md` §§1–4, `O10.11`).

- **Homebrew:** tap [`fhir-rust/homebrew-tap`](https://github.com/fhir-rust/homebrew-tap),
  formula `fhir`, prebuilt binaries of the published crate, written by
  `scripts/release-brew.py`.
- **apt:** signed repository [`fhir-rust/apt`](https://github.com/fhir-rust/apt),
  package `fhir` for amd64 and arm64, written by `scripts/release-apt.py`.

## 2026-12-21 — `fhir-random` renamed `fhir-fake`; `fhir fake`

- **Breaking:** crate `fhir-random` is now `fhir-fake` (0.1.0), and the
  command `fhir random` is now `fhir fake` (`fhir-cli` 0.2.0). `fhir`
  5.0.1 carries the updated README.

## 2026-12-21 — `fhir` 5.0.0: `fhir-codegen` extracted; `fhir-random` and the `fhir` CLI

Released 2026-12-21: `fhir` 5.0.0, `fhir-r2`/`r3`/`r4`/`r4b` 4.2.7,
`fhir-r5`/`r6` 4.2.8, `fhir-r7`/`r8`/`r9` 0.0.6, the new crates `fhir-random`
0.1.0 and `fhir-cli` 0.1.0 (binary `fhir`), and `fhir-axum` 0.4.7 (14 crates).
Signed tags point to `9844e77`. See [`fhir/CHANGELOG.md`](fhir/CHANGELOG.md).

- **Breaking (`fhir` 5.0.0):** `fhir::codegen`, `fhir::r5::parse`,
  `DEFINITIONS_DIR` and `SourceCodeString` moved to the unpublished workspace
  crate `fhir-codegen`; the model is unchanged.
- **New:** `fhir-random` — seeded, reproducible random resources and message
  Bundles for R2–R6, each validated and labelled `HTEST`; `fhir-cli` — `fhir
  random`, `fhir types`, `fhir releases`.
- **Fixed (`fhir-r5` 4.2.8):** two `0..*` lists that refused valid JSON
  omitting them, found by the generator.
- **Site:** new pages `/model/random/` and `/model/cli/`.

## 2026-12-20 — dependency updates, `fhir-axum` test folding, docs/spec/site harmonization

Released 2026-12-20: `fhir-sqlite` 0.6.16 (`map`, `gen`, and `store`) and
`fhir-axum` 0.4.6 (4 crates). Signed tags `fhir-sqlite-v0.6.16` and
`fhir-axum-v0.4.6` point to `cb16de4`; `check-published-match.sh` verified
34/34 published crates match source.

- **`fhir-sqlite` 0.6.16:** bumped `rusqlite` (`bundled`) from `0.43` to
  `0.44` and updated `Cargo.lock` (superseding Dependabot PR #178).
- **`fhir-axum` 0.4.6:** bumped `axa` to `0.26.1`, `snomed` to `0.60.0`,
  dev-dependency `rusqlite` (`bundled`) to `0.44`, aligned sibling path
  dependency versions, updated `Cargo.lock` (including `jiff` `1.1.1`,
  superseding Dependabot PRs #180–#183), and folded stateless integration
  suites (`config.rs`, `terminology_identity.rs`) plus `requests` into
  `tests/main.rs` (keeping `mount.rs` and the ten `app::boot` `OnceLock` test
  binaries separate).
- **Other seven workspaces:** updated `Cargo.lock` only (including `jiff`
  `1.1.1` in `fhir-mssql` and `fhir-oracle`, superseding Dependabot PRs #177
  and #179) so published source archives stay byte-identical (`O10.11`).

## 2026-12-19 — local CI orchestration, change classification, root `nextest` smoke profile, and 4-mirror pre-push deduplication

- **Local CI & Change Classification ([`bin/ci-local`](bin/ci-local), [`bin/ci-changes`](bin/ci-changes), [`Makefile`](Makefile), [`.config/nextest.toml`](.config/nextest.toml)):**
  added unified local CI runner (`--smoke`, `--changed`, `--fast`, `--full`, `--list`, `--fail-fast`/`--keep-going`, `CARGO_NEXTEST=0`, clean-room `kache` sanitization) and path-dependency classifier across all 9 workspaces (`fhir`, `fhir-store`, `fhir-axum`, and the 6 database ports) with zero Cargo invocations on docs/site-only edits.
- **Git Hooks & Self-Tests ([`.githooks/pre-push`](.githooks/pre-push), [`bin/install-hooks`](bin/install-hooks), [`bin/test-ci-local`](bin/test-ci-local)):**
  added smoke/changed pre-push hook with SHA-256 stamp deduplication across `origin`'s 4 mirrors (`CI_PRE_PUSH_MODE=changed|smoke|fast|full|off`) and isolated verification harness.
- **Specification ([`spec/tests/optimizations/index.md`](spec/tests/optimizations/index.md)):**
  recorded non-weakening rules, measured baseline vs `--smoke`/`--changed` timings, and deferred `--fast`/`--full`/live DB suites (full `--fast`/`--full` end-to-end runs and live container DB suites remain unmeasured locally in this pass).

## 2026-12-16 — search adjuncts, four-port audit witness/resign, strict HTTP negotiation (F-174), and `Resource.id` derive check (`T50b`)

Released 2026-12-16: `fhir-derive-macros` 1.6.5, `fhir` 4.2.11,
`fhir-postgresql` 0.6.12, `fhir-sqlite` 0.6.15, `fhir-mysql` 0.6.12,
`fhir-mariadb` 0.6.12, `fhir-mssql` 0.6.14, `fhir-oracle` 0.6.11 (`map`,
`gen`, and `store` each), and `fhir-axum` 0.4.5 (21 crates).

- **Model (`fhir` 4.2.11 / `fhir-derive-macros` 1.6.5, `T50b`):**
  `#[derive(Validate)]` now validates `Resource.id` syntax
  (`[A-Za-z0-9\-\.]{1,64}`) on resource root structs while leaving
  `Element.id` slice identifiers untouched.
- **Database ports, shared core & dialect annexes (`M3.4a` / F-177, `V9.4`, `X15.9` / F-175, `X15.10`, `X15.11`):**
  added `:below` on `TargetKind::Uri` across all six ports; added shared
  `ords_byte_len` / `ddl::ORDS_MAX_BYTES` checks (`M3.4a`); ran structural
  element validation before `V9.4` required-binding checks; ratified all six
  dialect annexes (`X15.9`); and added external foreign-verifier audit chain
  tests (`X15.10`, `X15.11`) across all six ports.
- **`fhir-oracle` 0.6.11 (`U7`, `U8`) & `fhir-mssql` 0.6.14 (`M14.16`, `P6.4a`, `U4a`, `U6`–`U8`):**
  Oracle `oracle_search.rs` adds `<col>_idx` prefix narrowing with UTF-16 `CLOB`
  `confirm_source_prefix` confirmation; SQL Server `ddl::index_columns`
  substitutes `<col>_idx` / `<col>_h` adjuncts, `upgrade` reconciles
  missing adjunct indexes, and `mssql_search.rs` wires `_h` digest and `_idx`
  prefix lookups with `NVARCHAR(MAX)` source confirmation.
- **Audit `chain_witness`, `emit_checkpoint`, and `resign_history` (`M3.16c`, `M3.16d`):**
  implemented and live-verified across `fhir-mysql` 0.6.12, `fhir-mariadb`
  0.6.12, `fhir-mssql` 0.6.14, and `fhir-oracle` 0.6.11.
- **`fhir-sqlite` 0.6.15 & `fhir-axum` 0.4.5 (`H5.4e`, `SV2.5a`, `SV2.3a`, F-174):**
  unified `expected_version = 0` (`If-Match: W/"0"` / `conditional_create`)
  recreation of deleted resource IDs (`v + 1`); enforced FHIR® HTTP
  `Accept`/`_format` (`406`), `Content-Type` (`415`), and `PUT` omitted-`id`
  (`400`) checks in `fhir-axum` 0.4.5.

## 2026-12-13 — required value-set bindings enforced (F-172), resource ids checked (F-173), negative search pages refused (F-171), and conditional create fixed on SQLite (F-170)

Released 2026-12-13: `fhir-sqlite` 0.6.13, `fhir-postgresql` 0.6.11,
`fhir-mysql` 0.6.11, `fhir-mariadb` 0.6.11, `fhir-mssql` 0.6.12,
`fhir-oracle` 0.6.10 (map, gen and store each) and `fhir-axum` 0.4.4.

- **Database ports, shared core (`V9.4`, `M3.7a`, F-172):** a `code`,
  `Coding` or `CodeableConcept` outside a `required` value set the release
  enumerates is refused on write; `"gender": "banana"` was stored. Stored
  resources are not re-checked (`V9.4a`). What the check does not cover is
  **F-176**.
- **Database ports, shared core (`db:R4.6`, F-173):** a resource id outside
  `[A-Za-z0-9\-\.]{1,64}` is refused on write; ids stored before stay
  readable and deletable (`db:R4.6a`).
- **Database ports (`P6.3c`, F-171):** a negative search count or offset is
  refused. On SQLite it returned every id.
- **`fhir-sqlite` (`H5.4e`, F-170):** a conditional create that matched
  nothing no longer replaces a current resource with the same id.
- **`fhir-axum` 0.4.4:** answers `422` for both refusals and requires the
  fixed stores.

## 2026-12-10 — idempotent `init` in five ports (F-166), `OperationOutcome` on every `fhir-axum` refusal, and tutorial 1 run as written

Released 2026-12-10 (second release of the day): the versions below.

- **Database ports (`G2.5`, F-166):** `init` no-ops on the installed checksum
  and refuses a different one, in `fhir-sqlite` 0.6.12, `fhir-mysql` 0.6.10,
  `fhir-mariadb` 0.6.10, `fhir-mssql` 0.6.11 and `fhir-oracle` 0.6.9. A
  second call used to fail. Live-tested on SQLite, MySQL 8.4 and MariaDB 11.4
  locally, and on SQL Server 2022 and Oracle by the hosted jobs at `32e46cc`.
- **`fhir-axum` (0.4.3, `SV2.6`):** `405`, `413`, the unrouted `404` and the
  cross-site `403` carry an `OperationOutcome` in place of
  `application/problem+json`.
- **Documents:** `doc/tutorial-01-getting-started.md` was run as written
  against crates.io and corrected in five places; `plan.md` and `tasks.md`
  record the pass; the conformance matrix's `G2.5` row says what was false.

## 2026-12-09 — `serde 1.0.230` / `serde_json 1.0.157` lockfile hygiene, STU3 `$expand` fix (F-164), terminology conformance/identity/benchmarks, & PHI/matrix limits refresh

- **Dependencies & Lockfiles:** moved `fhir` (`4.2.10`) from yanked `serde`
  `1.0.229` to `1.0.230`, pinned `serde_json` to `>= 1.0.157` (`RUSTSEC-2026-0649`
  / `-0650`) across `fhir-store` and all six database ports, and updated all
  nine workspace `Cargo.lock` files (`jiff` `1.1.0` in `fhir-axum`, `serde`
  `1.0.230` and `serde_json` `1.0.157` everywhere).
- **Terminology Conformance (`SV2.20`, F-164):** split the `Operations`
  terminology row in [`doc/fhir-feature-support.md`](doc/fhir-feature-support.md)
  between optional SNOMED CT® `GET` routes and unserved operations
  (`$validate-code`, `$translate`), gated bidirectional loaded/unloaded
  `CapabilityStatement` parity (`terminology_support_table_agrees_with_capability_statement_loaded_and_unloaded`)
  with `.github/workflows/fhir-axum-ci.yml` path coverage, added multi-release
  `R3`/`R4`/`R5` HTTP contract tests (`fhir-axum/tests/terminology_releases.rs`,
  mutation-verified), and fixed missing STU3 `ValueSet.expansion.identifier`
  (`urn:uuid:…`, **F-164**).
- **Release Identity, Expansion Benchmarks, & Limits Refresh (`SV2.20`, `W16.10`):**
  added pure RF2 `ModuleDependency` (`900000000000534007`) inspection
  (`detect_release_identity`, `check_version_evidence`) with reproducible
  `Match` / `Contradiction` / `InsufficientEvidence` fixtures
  ([`terminology_identity.rs`](fhir-axum/tests/main/terminology_identity.rs),
  mutation-verified) and [release-identity decision](spec/lessons/ferrohealth/release-identity.md);
  measured deterministic two-size `$expand` (`count=10`) paging in
  [`terminology_bench.rs`](fhir-axum/tests/terminology_bench.rs) ([`BENCHMARKS.md`](BENCHMARKS.md),
  [`expansion-benchmark.md`](spec/lessons/ferrohealth/expansion-benchmark.md));
  and refreshed dated test-depth claims in [`PHI.md`](PHI.md), [`tasks.md`](tasks.md),
  and [`conformance-matrix.md`](spec/databases/conformance-matrix.md).

## 2026-12-08 — audit findings 4–8, F-157/F-158 follow-ups, SV4.2 load shedding, and CI/port fixes

- **Model (`fhir` 4.2.10, `fhir-core` 3.3.10):** tightened XML namespace
  inheritance, `Narrative.div`-only XHTML containment, and strict attribute /
  `xsi:*` URI validation (**F-158** follow-up, `model:R6.16`); added
  `Release::json_media_type()` (`model:R13.7b`) so `ReleaseClient` sends FHIR®
  JSON `Accept`/`Content-Type` headers (`application/json+fhir` in DSTU2,
  `application/fhir+json` in STU3+); added `Decimal::numeric_cmp` (**F-160**);
  fixed rustdoc intra-doc link warnings.
- **`fhir-axum` (0.4.2):** rejected malformed/duplicate `If-Match` (`SV2.5`,
  `SV2.5a`), returned `OperationOutcome` for non-integer `vread` `vid` (`SV2.6`,
  `SV2.7`), validated forward `_include` 3rd-segment target types (`SV2.16`),
  stopped echoing `serde_json` `arbitrary_precision` payloads (**F-138**,
  **F-161**), added `FHIR_AXUM_MAX_IN_FLIGHT` edge load shedding (`SV4.2`,
  `503` + `Retry-After`), specified `SV3.12` (`PR12.5`) disclosure
  fail-closed/opt-out guarantees, emitted per-resource `searchParam` (`_id`,
  `_lastUpdated`, compiled `RelMap` params) and `conditionalRead: "not-match"`
  in `/metadata` with automated `doc/fhir-feature-support.md` drift tests
  (`SV2.8`–`SV2.10`, `SV2.13`, `SV2.22`, `U11a`), populated
  `OperationOutcome.issue[0].expression` FHIRPath locations and
  `required`/`value`/`invariant`/`structure` `IssueType` codes on `422`/`400`
  write refusals (`SV2.6`, `V9.3`), and added HTTP clinical-safety search and
  acceptance tests.
- **Documentation & Tooling:** added [`doc/implementation-guides.md`](doc/implementation-guides.md)
  (compiled by `scripts/check-doc-examples.sh` and executed end to end by
  `fhir-sqlite-store`'s `implementation_guides` tests), made
  `bin/make-github-pages` subtree-merge-aware via `git commit-tree` when
  `github-pages/main` has an external merge commit, and refreshed
  `agents/release.md` and `spec/publishing.md`.
- **Databases (`fhir-store` 0.3.9 and all six ports):** fixed retired-only
  `KeyRing::signing()` defect (**F-162**, `M3.16b`, `M3.16d`) and added safe
  subprocess `KeyRing::from_env` coverage (`96.40%` lines); implemented
  `SqliteStore::chain_witness` (`M3.16c`), `SqliteStore::resign_history`
  (`M3.16d`), `after-purge` checkpoints, atomic `SqliteStore::transact` /
  `transact_audited` inside one `BEGIN IMMEDIATE` transaction (`M14.19`,
  `M14.19a`, `T64c`), single-snapshot `SqliteStore::get_all` (**F-163**,
  `db:R4.5`), and full `T11.8` tamper/witness/re-sign assertions in
  `fhir-sqlite` (`0.6.11`, un-ignoring `chain_witness` doc examples and
  adding a compiled `transact_audited` example in `doc/examples.md`); added
  Oracle `H5.4` concurrent-writer test and `T11.7`
  `redaction.rs` suite (`fhir-oracle` `0.6.8`); removed submitted-value
  echoing from unknown resource types, `history_page` `_since`/`count`, and
  shared-core `shred::shred` `resourceType` errors across all six ports and
  changed `fhir-postgresql` `Store::rm` unknown-type errors from `Other` to
  `Unsupported` (**F-138**, **F-161**); hardened `fhir-postgresql` `PG*`
  environment parsing against non-UTF-8 silent fallbacks (`M14.18a`,
  `RCA-ENF-7`); resolved all remaining rustdoc intra-doc link warnings across
  all six ports; fixed SQL Server
  redundant/double `CAST` on `DATETIME2(6)` point columns (**F-157** follow-up,
  `fhir-mssql` 0.6.10); added bounded InnoDB `ERROR 1213`/`40001` deadlock retry
  in `fhir-mysql` / `fhir-mariadb` (0.6.9); defaulted `fhir-oracle/scripts/db.sh
  test` to `RUST_TEST_THREADS=1` and `FHIR_ORACLE_REQUIRE_DB=1` (`fhir-oracle`
  0.6.8); cached narrowed R5 map in SQLite `roundtrip_types` (`fhir-sqlite`
  0.6.11); cleaned up remaining `fhir-loco` references (`fhir-postgresql`
  0.6.10); documented PQC TLS guidance (`README.md` / `doc/fhir-feature-support.md`
  / search modifier inventory); added `scripts/check-no-input-substitution.sh`
  (`RCA-ENF-7`) to `gates.yml` and updated CI workflows (`fhir-ci.yml`, `fhir-mysql-ci.yml`,
  `fhir-mariadb-ci.yml`, and fuzz cache paths across all six port workflows).

## 2026-12-07 — three defects from the audit of 2026-12-07

The XML reader no longer drops a prefixed element (**F-158**). SQLite and SQL
Server date searches with a time of day answer correctly (**F-157**). The server
refuses a map that does not fit its name or its schema (**F-159**).

## 2026-12-07 — the server is `fhir-axum`; the `serde_json` fix

`fhir-loco` is renamed [`fhir-axum`](fhir-axum/) and moved from Loco to Axum
with `axa` 0.25. See [its changelog](fhir-axum/CHANGELOG.md). `fhir-loco`
0.3.13 stays on crates.io and gets no further versions.

The six ports build with `serde_json` 1.0.155 and later again. A stored numeric
value that is not a JSON number is now an integrity error on read.

**Security:** every lockfile holds `serde_json` 1.0.157 (RUSTSEC-2026-0649,
RUSTSEC-2026-0650). An authenticated client could end the server process with a
request body, in `fhir-axum` as built before this and in `fhir-loco`. Rebuild
with 1.0.157 or later.

## 2026-12-06 — F-119 and F-151 to F-156, hybrid TLS, released

`scripts/check-published-match.sh` now fails on a crate name that no manifest
declares, and on a version it cannot resolve; both used to pass (**F-130**).

TLS now prefers the hybrid post-quantum key exchange `X25519MLKEM768`: the
rustls provider is aws-lc-rs, not `ring` (`O10.7a`,
[inventory](doc/post-quantum-cryptography.md)). Classical groups stay on
offer. **Building now needs a C compiler.** An application that also links
`ring`, and installs no rustls provider, may have to call
`CryptoProvider::install_default`.

See [`tasks.md`](tasks.md) for what is not done.

## 2026-12-03 — search correctness, and coverage above 95 % everywhere

Tests written to raise line coverage found search defects that returned wrong
results; they are fixed (audit **F-112**–**F-118**, requirements
`P6.2a`–`P6.2d`). **Searches can now return different results from the same
data:** date prefixes no longer match absent values; MySQL and MariaDB match
tokens, references, URIs and `:exact` values byte for byte; `\,` is a literal
comma. No schema migration is needed. **F-119** (partial-precision point
dates) stays open. The website moved to the `@lilydesignsystem` packages.

An outside review then reported six High defects, all older than this work,
and they were fixed before publishing (**F-120**–**F-125**): guarded and
conditional writes are atomic, `DELETE` honours `If-Match`, a page cursor is
refused with a sort other than `_id`, searches carry `next` links, fractional
seconds keep their precision, and failed export cleanup is retried. Medium
findings **F-126**–**F-131** are open.

Released as `fhir-store` 0.3.7, `fhir` 4.2.7, `fhir-core` 3.3.7, `fhir-sqlite` 0.6.7,
`fhir-postgresql` 0.6.6, `fhir-mysql` 0.6.5, `fhir-mariadb` 0.6.5,
`fhir-mssql` 0.6.6, `fhir-oracle` 0.6.4 and `fhir-loco` 0.3.12. Local
release gates passed (`agents/release.md` §1 generator assets and doc
examples, §3 `cargo deny` and `cargo audit`, with "unmaintained" notices for
`chrono`, `unsafe-libyaml` and `paste`); §2 is hosted CI on the released
commit. `pin-project-lite` 0.2.19 was taken inside the two-day publish-age
window, with the owner's approval, because every earlier release is yanked.
The same window blocks a crate that depends on one published minutes earlier,
so the ports and `fhir-loco` were published on 2026-12-04, again with the
owner's approval, with the age check overridden and `--locked`. Afterwards
`check-published-match.sh` reported 34 matched, 0 mismatched.

## 2026-11-24 — CC-BY-NC-SA-4.0 replaced by CC-BY-SA-4.0

The seventh option of the licence expression is now `CC-BY-SA-4.0` (Creative
Commons Attribution Share Alike 4.0 International) instead of
`CC-BY-NC-SA-4.0`: the grant no longer restricts commercial use. Every
`license` field, `LICENSE.md`, the `LICENSES/` directory
(`LICENSES/cc-by-sa-4.0/index.md`), `CITATION.cff` and the docs were updated;
no version was bumped or published by this change.

## 2026-11-22 — invalid input is rejected, never replaced (RCA-IN-2)

Behavior changes (RCA-IN-7; `spec/rust-checked-arithmetic/index.md`):

- `fhir-loco`: a supplied `_count` outside 1 to 1000 or not an integer, a `_offset` below 0 or not an integer, and a `_total` other than `none`, `estimate` or `accurate` now return HTTP 400 naming the parameter; before, they were defaulted to 50, clamped or treated as "total wanted". Absent parameters keep their defaults. Invalid `FHIR_LOCO_ADMIN_BIND`, `FHIR_LOCO_EXPORT_TTL_SECS` (was: 3600) and `FHIR_LOCO_TLS_TERMINATED_UPSTREAM` now stop startup; non-Unicode settings are errors, not "unset". New public module `fhir_loco::config`; `admin::spawn_if_configured` now returns `Result<(), String>`.
- `history_page` (PostgreSQL, SQLite): a `count` above 1000 now returns `StoreError::Unsupported` instead of being capped (below 1 already was).
- Six ports: a number or quantity search value that is not a finite decimal returns `StoreError::Unsupported` instead of being cast to 0 by the database. MySQL/MariaDB and SQLite reads of a missing or malformed stored ordinal image fail instead of reading as empty.
- `fhir-store`: `ChainKey::from_env` returns an error when the key or key id is set but not Unicode (was: unkeyed / default id).

## 2026-10-16 — dependency refresh; all publishable crates patch-bumped

Maintenance release across the model, `fhir-store`, the six database ports and `fhir-loco`: dependencies updated (including `hmac` 0.13, `sha2` 0.11, `syn` 3, `bb8` 0.9, `rusqlite` 0.40), 19 Dependabot updates applied directly, and `RUSTSEC-2024-0449` (unmaintained, via `loco-rs`) recorded in `fhir-loco/deny.toml`. No API changes. The five reserved `0.0.x` model crates are unchanged. Per-crate detail is in each family changelog.

## 2026-08-30 — agent skills, llms.txt/llms.json, and a site-navigation gap closed

Two new top-level agent skill folders, per `spec/agent-skills/index.md`:
[`fhir-skill/`](fhir-skill/SKILL.md) (FHIR® concepts, terminology, and
repo-grounded examples, for end users) and
[`fhir-rust-maintainer-skill/`](fhir-rust-maintainer-skill/SKILL.md)
(checklists and commands for shared-core, spec, and verification work, for
maintainers). Both initially shipped without the required HL7® mark and
disclaimer on five prose pages; `scripts/check-trademarks.sh` caught it on
the next push, fixed the same day.

Root-level [`llms.txt`](llms.txt) and [`llms.json`](llms.json), per
`spec/llms-json-and-llms-txt/index.md`: a curated map of the repository's
most important content for AI tools, each under 40k bytes, with every link
verified to resolve. `fhir-rust.github.io` initially published a byte-for-
byte copy at its own `/llms.txt`, which shipped links that mostly 404 on
that domain (repository-relative paths don't resolve off a git checkout);
fixed by adding a generator (`bin/sync-llms.mjs` in that repository) that
rewrites every entry through the site's own `routeFor()`/`sourceUrl()`
mapping instead, and the spec now says a site copy must do this.

Both new spec directories were missing from `spec/index.md`'s own
cross-family list, and — because that list is also `fhir-rust.github.io`'s
sync manifest — from the site entirely: `spec/agent-skills/index.md` and
`spec/llms-json-and-llms-txt/index.md` existed but linked from nowhere.
Closed: `spec/index.md`, `README.md`, and `index.md` now all reference them.

## 2026-08-29 — F-67 closed

The four TLS advisories `deny.toml` had been excusing in `fhir-mssql`
reached the shipping `fhir-mssql-store` crate through `tiberius` 0.12.3, its
last release — RUSTSEC-2026-0098/-0099/-0104 (`rustls-webpki 0.101.7`) and
RUSTSEC-2025-0134 (`rustls-pemfile`, unmaintained). The owner accepted the
risk formally 2026-08-28 after investigating and pricing three alternatives
and finding none viable (full account: `M14.34`,
`fhir-mssql/spec/14-mssql-dialect.md`). One day later a fourth option
existed that hadn't when that decision was made: the owner published
`mssql` (github.com/joelparkerhenderson/mssql-rust), a fork of `tiberius`
maintained specifically to carry forward the fixes tiberius itself stopped
shipping.

`fhir-mssql`'s driver switched to it (aliased `mssql-driver` in `Cargo.toml`,
since `fhir-mssql-store` already has a local module named `mssql`); no other
source change was needed, since the fork kept `tiberius`'s public API.
Resolved chain: `tokio-rustls 0.26.4` → `rustls 0.23.43` →
`rustls-webpki 0.103.15` — `cargo tree` confirms none of the four advisory
packages remain anywhere in the workspace, and `cargo deny check` passes
with an empty ignore list. Full live suite (40 tests in
`fhir-mssql-store` plus `fhir-mssql-map`'s `mssql_ddl.rs`) re-verified green
against `azure-sql-edge` under the new driver. `O10.7` is now claimed for
this port, and `M14.24`'s carried postscript records the switch alongside
the investigation it resolved rather than in place of it.

**F-67 was the sole open row in the [audit register](spec/databases/audit.md)**
(also closing **F-51**, `fhir-oracle`'s DDL live-test gap, fixed the same
day) — briefly leaving the register empty. **F-98 was filed later the same
day** (see below), so the register did not stay empty for long.

## 2026-08-29 — the N-2 MSRV release: all 34 crates republished, F-98 found

The MSRV policy tightened from current-minus-three to current-minus-two:
`rust-version` raised to `1.96` across all nine workspaces, including
`fhir-store` and `fhir-loco`, which had never declared one before
(`spec/rust-msrv-n-minus-2/`, replacing the N-3 doc; `RV1.1`–`RV1.6`
amended in place per this repo's own `C0.5`). `.github/dependabot.yml`'s
deliberate `open-pull-requests-limit: 0` was lifted at the same time.

All 34 crates republished in one pass alongside the `fhir-mssql` driver
switch above: ports `0.6.0`, `fhir-store`/`fhir-loco` `0.3.0`, `fhir` and
`fhir-r2`–`r6` `4.2.0`, `fhir-core` `3.3.0`, `fhir-derive-macros` `1.6.0`,
reservations `0.0.4`; each unit tagged and released.
`check-published-match.sh` reported `34 matched, 0 mismatched` — but
bumping `sha2`/`sha3` in the same pass surfaced **F-98**: that gate
compares `Cargo.toml.orig`, which does not resolve `foo.workspace = true`
to the literal version crates.io actually receives, so it cannot catch a
divergence introduced only through a workspace-root dependency bump. Not
fixed in this pass; see the audit register.

## 2026-08-29 — F-97: the append-only trigger and boolean CHECK, live-tested

Closing F-51 said it plainly rather than leaving it implicit: two behaviours
this port relies on were verified only by hand, or only by a unit test
checking generated SQL *text*, never against a real engine. Both are the
exact class of defect a text check cannot catch -- `M14.29a` already lived
through this once, when the trigger's first version read as correct and
silently let a forbidden DELETE through, because `NVL('', 'x') != 'y'` is
NULL, not TRUE, once Oracle folds the empty string to NULL. Checked, not
assumed, that neither behaviour was covered elsewhere: `fhir-oracle-store`'s
own live suite has no mention of either M14.29 or M14.8.

`crates/fhir-oracle-map/tests/oracle_constraints.rs`: a live `UPDATE` and an
undeclared `DELETE` against a seeded row, asserting the exact `ORA-20001`/
`ORA-20002` errors rather than merely `is_err()` -- the precise distinction
M14.29a's bug hid -- with the declared-erasure escape hatch confirmed still
to work; and a live `INSERT` of `2` into a `NUMBER(1) CHECK (... IN (0,1))`
column asserting exactly `ORA-02290`. Both constraints are generic enough to
test on a minimal synthetic table rather than the full generated schema.

Found and fixed in the same pass, not shipped flaky: the first version gave
both `#[test]` functions the same throwaway Oracle user, on the wrong
assumption that libtest runs one binary's tests sequentially. It does not by
default -- reproduced 3 of 3 failures with a shared user, 0 of many after
splitting each test onto its own (`TRIGTEST`, `BOOLTEST`). Wired into
`fhir-oracle-ci.yml` beside F-51's DDL-install step.

## 2026-08-29 — F-51 fixed: fhir-oracle's DDL install is now a live test

`fhir-oracle`'s Schema-level claim (`C0.8`, `C0.9`) rested on a hand-run
`podman exec ... sqlplus` transcript, not a test that runs. The finding
named a real-sounding blocker -- "a live test needs an Oracle driver
decision" -- that turned out to already be decided: **F-68** had already
proved `fhir-oracle-store` connecting live via the `oracle` crate and Oracle
Instant Client, months earlier. No architectural choice remained, only the
mechanical work of giving `fhir-oracle-map` (which had never depended on a
driver) its own copy of that same proven path.

`crates/fhir-oracle-map/tests/oracle_ddl.rs`, on the model of
`fhir-mssql`'s `mssql_ddl.rs`: installs a sampled schema (`Patient`,
`Observation`) live and counts tables and triggers afterward rather than
trust a lack of errors. One genuine Oracle-specific complication SQL
Server's model does not have: Oracle unifies user and schema (`M14.5`), so
installing into a fresh schema means creating a fresh database user, which
needs a SYSTEM-level connection no regular test login holds -- the test
connects twice, mirroring in Rust what this port's own `scripts/db.sh` and
CI workflow already do in shell for the version users the *store's* tests
use, with its own dedicated, non-colliding user.

Verified live before being trusted: run twice consecutively against a real
`gvenzl/oracle-free` container (166 statements, 105 tables, 2 triggers,
identically both times -- the idempotency check `mssql_ddl.rs`'s own
history warns is not free); the skip and fail-loud paths both confirmed
against a genuinely unreachable connect string; `--release` and
`cargo clippy -- -D warnings` clean. Wired into `fhir-oracle-ci.yml`.

**What this does not establish, stated rather than left implicit:** the
full ~9,636-statement R5 install remains hand-verified only (**F-08**); and
two behaviours -- the append-only trigger actually refusing a forbidden
`UPDATE`/`DELETE` (`M14.29`) and the `Bool` CHECK actually rejecting `2`
(`M14.8`) -- are untouched by this fix and confirmed, not assumed, absent
from `fhir-oracle-store`'s own live suite too. Both are genuinely untested
and worth their own finding.

`F-67` is now the sole open finding in the audit register.

## 2026-08-29 — a self-assessment re-verified rather than trusted

`spec/professionalization/index.md`'s rule-by-rule assessment was dated
2026-08-26, "mid-landing", and had not been touched since -- three days in
which most of what it called open actually closed. Re-verified each rule
against the tree directly rather than repeating the old text:

- Rule 3: tags (60), signing (active since 2026-08-27), and F-67 (decided
  2026-08-28) are no longer gaps -- the rule moves from "met as a process"
  to "met".
- Rule 4: `fhir-security.yml`'s `cargo deny` trigger was claimed still
  paths-filtered to `fhir/**`. Checked the workflow file directly: it was
  not -- both its `push` and `pull_request` triggers already list all nine
  workspace paths, fixed 2026-08-26 in the same pass this note failed to
  reflect.
- Rule 9: `help/outreach/index.md`'s `PM-70`-`PM-75` are five-sixths done,
  not "exactly the open items" -- only `PM-72` (benchmarks) remains from
  that set.

Found while re-verifying, not assumed: `LICENSE.md` line 32 still said the
SPDX expression was declared in "33" manifests, contradicting the correct
"34" two paragraphs above it in the same file (41 total manifests measured
fresh, 7 `publish = false`, 34 publishable). And
`help/outreach/index.md`'s own `PM-75` sequencing-table row still said
"raise the decision now" for a GPL call the owner had already made and
that the same file's own `PM-75` write-up already recorded as decided --
an inconsistency within one document, not between two.

## 2026-08-28 — Trusted Publishing: checked, and reconciled with an earlier decision

`spec/trusted-publishing/index.md` stated a family-wide intent to adopt it
once production-ready across every forge and destination. Checked against
each registry's own documentation rather than assumed: crates.io Trusted
Publishing is GA on GitHub Actions and available on GitLab.com CI (not
self-hosted); Codeberg/Forgejo has none yet, upstream. That alone would
leave the condition unmet for this repository's three mirrors.

But a more specific, already-recorded decision governs here regardless:
the owner ruled out publishing from CI entirely on 2026-08-26, on GitHub
Actions reliability grounds, not on Trusted Publishing's own readiness.
Trusted Publishing has no CI workflow to attach to under that model, so the
two facts don't compete — the CI decision settles it either way. Recorded
in the spec doc's own status section, cross-referenced from
`spec/publishing.md`, `MAINTAINERS.md`, `README.md`, `index.md`, and
`spec/index.md`.

Corrected while touring those routing tables: `README.md`, `index.md`, and
`spec/index.md` all still described `spec/publishing.md` as "what blocks"
publication and named 33 crates — stale since all 34 published 2026-08-22.

## 2026-08-28 — F-67 decided: accept the risk formally

The oldest open decision in the repository closed. Investigated and priced
three alternatives before accepting: a from-scratch TDS driver (~3–4.5
months, and worse on the trust axis than the flawed 6-year incumbent), a
fork carrying the one upstream fix that exists
([`prisma/tiberius#419`](https://github.com/prisma/tiberius/pull/419) —
clean and CI-green on its own fork, but no maintainer review in 3+ months,
and unusable by a published crate regardless since cargo forbids a `git`
dependency in one), and one newer alternative crate (`ms-tds`, disqualified
on sight — its own description advertises offensive/exploitation tooling
alongside its driver code). Full account with real numbers:
[`M14.34`](fhir-mssql/spec/14-mssql-dialect.md).

Decision: keep shipping `fhir-mssql-store` on upstream `tiberius`, document
the risk loudly rather than quietly. `deny.toml`'s four ignores, the
[audit register](spec/databases/audit.md)'s F-67 row, and every document
that names this risk to a reader — `SECURITY.md`, `PHI.md`, `INSTALL.md`,
`RFC.md`, `plan.md`, `tasks.md`, `help/outreach/index.md` — now say so
consistently. `PM-4` (outreach's mssql-naming prerequisite) is satisfied by
the documented-statement branch it always offered; `PM-72` (benchmarks) is
now the only thing still gating outreach phase 1.

## 2026-08-28 — funding channels, checked rather than assumed

`spec/free-open-source-funding/` executed: GitHub Sponsors was already live
(verified via GitHub's own API, not assumed), so `.github/FUNDING.yml` now
declares it alongside Patreon, Ko-fi and PayPal. Open Collective is not
set up — checked against its own API, no collective exists at either
`joelparkerhenderson` or `fhir-rust` — and creating one needs the
maintainer's own sign-in, so it stays a stated open item in
[`CONTRIBUTING.md`](CONTRIBUTING.md), [`NEWS.md`](NEWS.md), and the spec
itself rather than being invented or left silent.

## 2026-08-27 — commit and tag signing begins

Every commit and tag before this date is unsigned and permanently stays that
way; history is not rewritten. From this date, commits and tags in this
repository are signed with an SSH key, configured **locally to this
repository only** — signing does not silently activate in a clone or a
sibling project. The public key is committed at
[`.github/jph-code-signing.pub`](.github/jph-code-signing.pub) for
self-contained verification. Full posture, what this does and does not prove,
and the verification command: [`MAINTAINERS.md`](MAINTAINERS.md).

Also: two `tasks.md` checkboxes corrected from stale to actually-done, and
`fhir-tmp-stash/` (an untracked stray `.DS_Store`) deleted.

## 2026-08-26 — the description-disclaimer release (second of the day)

Every publishable crate's Cargo.toml `description` — the string crates.io
renders as the crate's page — now carries the HL7® trademark fair-use
disclaimer verbatim, with ® on the first use of each word mark, in the
canonical three-part shape ending "This project is an independent work."
`scripts/check-trademarks.sh` gained a section that walks every `[package]`
manifest and fails unless each publishable description complies (fuzz
crates are `publish = false` and are skipped by that field);
`spec/hl7-trademarks-fair-use/` records the coverage.

A manifest change is a source change, so `O10.11` demands the published
versions move with it: all 34 crates republished — six ports 0.5.2,
`fhir-store` and `fhir-loco` 0.2.2, `fhir` 4.1.2, `fhir-r2`–`fhir-r6`
4.1.2, `fhir-core` 3.2.2, `fhir-derive-macros` 1.5.2, the five name
reservations 0.0.3. No code changed; the descriptions are the whole
release.

## 2026-08-26 — the professionalization release: all 34 crates republished

Everything below shipped to crates.io on 2026-08-26 in one pass, as the
documented laptop step the owner decided that day is permanent.
`scripts/check-published-match.sh` reports **34 matched, 0 mismatched** —
every published version is byte-identical to its source. Versions: six ports
0.5.1; `fhir-store` and `fhir-loco` 0.2.1; `fhir`, `fhir-r2`–`fhir-r6` 4.1.1;
`fhir-core` 3.2.1; `fhir-derive-macros` 1.5.1; the five name reservations
0.0.2. With this pass, `fhir-derive-macros` and the reservations acquire
their first tags (`TG1.10`'s promise, kept).

Repository-level documents added: `CITATION.cff`, `CODEOWNERS`,
`MAINTAINERS.md`, `AI_STATEMENT.md`, `INSTALL.md`, `COMPARISONS.md`,
`BENCHMARKS.md`, `NEWS.md`, `PHI.md`, `SECURITY.md`, `CONTRIBUTING.md`,
`CODE_OF_CONDUCT.md`, `RFC.md`, `GOVERNANCE.md`, this file, SPDX information in `LICENSE.md`,
`LICENSES/` with the full text of all five licence options, `.github/FUNDING.yml`,
and `help/outreach/index.md`.

Code changes in this release, each of which version-bumped the crates it
touched (which is why all 34 moved at once):

- `#![forbid(unsafe_code)]` at every crate root in the repository, gated by
  `scripts/check-forbid-unsafe.sh` in `gates.yml`.
- A Trademarks section in every top-level crate's rustdoc, so the disclaimer
  reaches docs.rs readers, gated with the same trademark check.
- The trademark gate went tree-wide: every markdown file in the repository
  (216 fixed in the final sweep — books, specs, the audit register, the
  families' own pages), with three named structural exemptions reasoned in
  the script. The model-family bump above exists because the sweep touched
  `fhir/README.md` and `fhir/LICENSE.md`, which cargo packages into every
  model crate — the published artifacts get the disclaimer at the next
  publish.
- `fhir-loco`: `clippy::result_large_err` allowed on the one loco-convention
  handler, with the reason stated (`loco_rs::Error` is the framework's type).
- `fhir-sqlite`: the torn-read concurrency test's reader/writer overlap is
  now structural (barrier + done flag) rather than probabilistic — its first
  hosted run proved the old shape could finish reading before the writer
  started, failing its own T11.12 guard on a slow runner.
- mysql/mariadb: the env-mutating SSL default test moved to an integration
  test, which `forbid(unsafe_code)` requires.

Decided: the five-way licence expression stays as it is, and the reasoning is
recorded in `LICENSE.md`.

Trademarks: every public document at the root and under `help/` now carries the
registration mark on first use of an HL7® word mark and the required disclaimer,
per `spec/hl7-trademarks-fair-use/`. `scripts/check-trademarks.sh` gates it in
`gates.yml` — the assurance that spec asks for.

**The 2026-08-22 publication is tagged and released.** Sixteen annotated tags
at `e28964e`, one per independently-versioned unit: six ports (a port's three
crates share one `version.workspace`, so one tag names all three),
`fhir-store`, `fhir-loco`, `fhir`, `fhir-core`, and the six release crates
published at 4.1.0. The convention is now normative and cross-family —
`spec/git-tags-name-published-versions/` (`TG1.x`) — and gated by
`scripts/check-tags.sh`. Each tag carries a GitHub Release (2026-08-26) whose
note states the retroactive-tag caveat and cites the conformance matrix
rather than claiming beyond it (`TG1.7`, `TG1.8`); `releases.atom` is live.

Corrected while tagging: `README.md` understated the model crate's coverage,
saying R3/R4/R5 were modelled in code with R2/R6 "in spec" and that R6 was
`publish = false`. All six releases are modelled in code and published —
`fhir-r2` is 108k lines and `fhir-r6` is 248k, the largest in the tree. R6 is
off by default because it is generated from a draft ballot, which is the true
caveat. The crates that really contain no types are the name reservations
`fhir-r1` and `fhir-r7`–`fhir-r10`. Also corrected in `COMPARISONS.md` and the
outreach claims register.

Six published crates deliberately have no tag: `fhir-derive-macros` and the five
name-reservation release crates went out before this repository existed, so
there is no commit here to point at (`TG1.10`).

**`#![forbid(unsafe_code)]` in every published crate.** The model family has
declared it since 2026-08-06 (`R13.14`, T39); the 18 database-port crates,
`fhir-store` and `fhir-loco` now do too, so all **34** published crates forbid
unsafe code. `forbid` rather than `deny` is the point — `deny` can be lifted by
an `#[allow]` anywhere inside the crate, so it records an intention, while
`forbid` cannot be lifted at all and records a guarantee.

The seven `publish = false` fuzz crates declare it too, so all **54 crate
roots** in the repository forbid unsafe code — 34 published crates plus 20
cargo-fuzz targets, each of which is its own `[[bin]]` and therefore its own
root. The fuzz crates were expected to be an exemption, on the assumption that
libfuzzer-sys's `fuzz_target!` macro could not expand under `forbid`. Checked
rather than assumed, and the assumption was wrong: all seven fuzz workspaces
build clean with it. There is no exemption.

Verified by `cargo check --all-targets --locked` in all nine workspaces and
`cargo +nightly check --all-targets` in all seven fuzz workspaces, and gated by
`scripts/check-forbid-unsafe.sh` in `gates.yml`.

Two unit tests moved to make it possible. `fhir-mysql-store` and
`fhir-mariadb-store` each tested their SSL default with a `#[cfg(test)] mod
tests` block that calls `std::env::remove_var`, which is `unsafe` in edition
2024 — and a unit test compiles as part of its crate, so `forbid` would have
broken it. Each is now an integration test in `tests/ssl_default.rs`, which is a
separate crate and therefore unaffected. This is the arrangement
`fhir-postgresql` already had (`tests/ssl_default.rs`, **F-17**), so the three
SSL-default tests are now consistent across the ports that have one. No test was
weakened or deleted, and neither still needs a database.

Corrected: `doc/trust-boundary.md` still said `fhir-mssql` and `fhir-oracle`
had no store, which stopped being true when **F-65** and **F-68** closed.

## 2026-08-22 — all 34 crates published to crates.io

The repository's stated publishing goal was reached. Every package the gate
enumerates now exists on crates.io at the version its source claims, and
`scripts/check-published-match.sh` reports `34 matched, 0 mismatched, 0
skipped`.

- **Published:** the 18 database-port crates at `0.5.0`, `fhir-store` `0.2.0`,
  `fhir-loco` `0.2.0`, `fhir` `4.1.0`, `fhir-core` `3.2.0`, and
  `fhir-r2`/`r3`/`r4`/`r4b`/`r5`/`r6` at `4.1.0`.
- **Changed:** `serde_json` gains the `float_roundtrip` feature alongside
  `arbitrary_precision` across every family. The two are opposite halves of one
  precision guarantee: `arbitrary_precision` covers JSON → `Number` → JSON,
  `float_roundtrip` covers `f64` → JSON → `f64`. Seven crates were version-bumped
  rather than edited, because a published version is immutable (`O10.11`).
- **Not established by any of this:** publication is not a conformance claim,
  and the `O10.4c` re-shred it shipped was verified on one developer machine
  rather than in hosted CI. The
  [conformance matrix](spec/databases/conformance-matrix.md) remains the
  document that says what each port has been shown to do.

Details: [`spec/publishing.md`](spec/publishing.md).

## 2026-08-21 – 2026-08-22 — the `O10.4c` re-shred migration, all six ports

Live-verified per port against a real server: sqlite, then postgresql, then
mysql and mariadb, then mssql and oracle. Alongside it, every live test in the
five server ports learned to find its own server, and a live job that finds
none now fails rather than skipping (`T11.12`, `T11.13`).

Also: the cross-family rules that the agents directory is lowercase (`AG1`) and
that the MSRV is current-minus-three (`RV1`).

## 2026-08-10 – 2026-08-12 — the row-size defect, and CI that actually runs

- **F-90.** The full R3/R4/R5 schemas did not install on stock MySQL 8.4 or
  MariaDB 11.4: InnoDB's create-time row-size check rejected the widest
  generated tables. Fixed at the shared generator with a byte-aware force-split
  (`G2.6a`), which changed table shapes in all six ports; assets and fixtures
  were regenerated and a budget test now gates them. Live-verified on both
  engines, then closed in full with the `O10.4b` moved-column guard on all six.
- **F-91, F-92.** Three test suites were found never to have really run. The
  first hosted runs of the store suites are what found them.
- **F-06.** `fhir-oracle`'s live-database CI job was restored with a real engine
  (`gvenzl/oracle-free`) and was green on its first hosted execution.

## 2026-08-06 – 2026-08-10 — the model crate's breaking work, and `fhir-loco` grows up

- `fhir`: `contained` typed as the `Resource` enum, reference fields typed by
  `targetProfile`, `PrimVec` for repeating primitives, `forbid(unsafe_code)` in
  all 13 crates, a property-based round-trip suite, and R4B modelled as
  `fhir-r4b` with `fhir-release-N` renamed `fhir-rN`. Two of these are
  breaking.
- `fhir-loco`: conditional create, an admin plane on a separate listener, an
  enforced TLS posture, `_include`/`_revinclude`, type- and system-level
  `_history`, system-level async Bulk Data `$export`, and multi-port wiring —
  closing `F-58`.
- **CI consolidated to the repository root**, which is where GitHub actually
  reads workflows from (`F-49`, `F-84`).

## 2026-08-03 – 2026-08-05 — the honesty pass

The findings that gave this repository its documentation discipline were found
and fixed in this window. Among them:

- **F-64** — every non-PostgreSQL port's `doc/benchmarks.md` presented
  `fhir-postgresql`'s measured numbers as its own, including a live round trip
  and a bulk-load benchmark for two ports that had no store at all. Corrected in
  all five; see [`BENCHMARKS.md`](BENCHMARKS.md).
- **F-56** — every port's book described another engine's tooling.
- **F-58** — `fhir-loco` had no specification. It now has one (`SV1.x`–`SV4.x`).
- **F-71, F-70, F-87, F-86** — real defects, including `active=true` silently
  matching nothing in sqlite and a chain env-var name that was simply wrong.
- The repository gates were committed so they can run (`F-49`, `F-10`, `F-60`).

## 2026-08-01 – 2026-08-02 — the monorepo

Seven previously separate projects were assembled into one repository with one
remote: the model crate `fhir`, six database ports, and the shared
specification. Then `fhir-loco` (the HTTP surface) and `fhir-store` (the
engine-agnostic persistence core, extracted from ~860 lines duplicated across
the six ports) were added.

Generated map assets moved into the map crates, so a consumer needs no
specification packages at build time.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
