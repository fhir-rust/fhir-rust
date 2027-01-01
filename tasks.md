# Tasks

Repository-level professionalization checklist; rationale and workstreams
live in [`plan.md`](plan.md). A `[x]` here means the work is **verified
done**, not intended — check items off in the same change that completes
them, with the evidence named.

**This file is not engineering status.** The ports' own `tasks.md` files have
a documented history of false `[x]` claims (**F-27**); read the
[conformance matrix](spec/databases/conformance-matrix.md) and each port's
dialect annex for what works. Nothing here speaks for a port.

## Remaining work after the release of 2027-01-01

Released and checked on 2027-01-01: 30 crates on crates.io (ports 0.9.1,
`fhir-store` 0.6.0, `fhir-axum` 0.8.1, `fhir` 6.1.0, `fhir-cli` 0.3.3), from
`48648723` with all 13 workflows green; 12 signed tags; GitHub releases for
`fhir-cli-v0.3.3` and `fhir-axum-v0.8.1` with `SHA256SUMS`; the Homebrew tap;
the apt repository (`fhir` and `fhir-axum`, `check-install-apt.sh` passed);
Chocolatey (pushed); the website.

Waiting on others:

- [ ] winget: [#525266](https://github.com/microsoft/winget-pkgs/pull/525266)
      (0.3.3) is open, as is #515450 (0.3.0), which it supersedes in practice.
      Close #515450 if 525266 is accepted. Then remove the "once Microsoft has
      accepted it" notes.
- [ ] Chocolatey: 0.3.3 was pushed and awaits moderation. The last approved
      version listed was 0.3.0.

For the owner:

- [ ] Decide whether F-279 to F-281 get a GitHub security advisory
      (`SECURITY.md`). They are in the register.
- [ ] Set the GitHub repository description
      ([F-258](spec/databases/audit.md#f-258)): "FHIR® R3/R4/R5 stored as real
      relational tables — typed columns and child tables — across six SQL
      engines, losslessly. Rust libraries; pre-release."
- [ ] Decide whether to create the GitHub releases still missing for
      `fhir-axum` 0.7.2, 0.7.3 and 0.8.0 and `fhir-cli` 0.3.1 and 0.3.2
      ([F-245](spec/databases/audit.md#f-245)).

Open findings (the [register](spec/databases/audit.md) has the detail):

- [ ] **F-237** (High, `fhir-oracle`): Instant Client crashed in the live
      outage test. 0.9.1 was published with it open, by the owner's decision.
- [ ] **F-278** (High): the pre-push hook still runs neither the SQLite store
      suite nor the `fhir-axum` suites.
- [ ] **F-254** (the generated models type some status codes as plain codes),
      **F-267** (versioned references), **F-236** (controlled throughput
      runs), **F-212** (coverage), **F-62** (port changelog history).

Noticed during the release, not yet findings:

- [ ] `fhir-mysql` and `fhir-mariadb`: two `awkward_values` tests share a
      schema and collide when run in parallel against a live server. They pass
      one at a time.
- [ ] `fhir-axum-cli upgrade` has not been run against MySQL, MariaDB, SQL
      Server or Oracle, and `--reshred-moved` has no test
      ([F-249](spec/databases/audit.md#f-249)).
- [ ] `fhir --help` opens with the crate's description, trademark sentence
      included, not the shorter text in `main.rs`.
- [ ] Homebrew 0.3.3 was not test-installed: `/opt/homebrew` is not writable
      for the user on the publishing machine.

## Search handoff — 2026-12-29

- [x] Regenerated and checked all 18 maps. R4 now compiles 1,569 of
      1,697 resource and parameter pairs, including all 199 strings.
      Only `InsurancePlan.name` and the search columns for its alias table
      changed. The R3 and R5 assets match `7cd60ca2` byte for byte.
- [x] Verified migration of existing R4 plans on SQLite, PostgreSQL,
      MySQL, MariaDB and SQL Server. The SQL Server test failed on
      `name:exact` before [F-239](spec/databases/audit.md#f-239) and passed
      after the fix, including aliases that differ by a trailing space.
      All six generator search suites, regeneration checks, shared-core
      comparisons, formatting and targeted Clippy checks passed.
- [x] **Verified Oracle migration** ([F-239](spec/databases/audit.md#f-239)).
      Ran `insurance_plan_upgrade_indexes_existing_aliases` live against
      `gvenzl/oracle-free:23-slim-faststart` (`ok`, 107.77s): all three
      alias rows received both search keys, exact matches passed, and the
      second upgrade reported zero folds. Extended `backfill_norm` in SQL
      Server and Oracle to also backfill standalone adjunct columns (no
      `_norm` pair) and fixed Oracle empty-fold counting/idempotency;
      verified live on Oracle (`upgrade_backfills_standalone_adjuncts_and_empty_fold_digests`,
      `ok`). Added `insurance_plan_upgrade_indexes_existing_aliases` to
      PostgreSQL, MySQL, and MariaDB `tests/main/upgrade.rs` for parity.
- [x] **Compiled restricted search paths** (`P6.1`, [F-38](spec/databases/audit.md#f-38),
      [F-240](spec/databases/audit.md#f-240)). Added row-local `RowFilter`
      to `SearchTarget` across all six shared cores, tightened `where()`
      in `gen/src/search.rs` to an allowlist (fixing `QuestionnaireResponse.item-subject`),
      requested digest adjuncts for filter columns, enforced `RowFilter`
      on the same row alias across all six SQL builders (direct + chained
      search) and `refs_of` (`_include`), and regenerated all 18 maps:
      R3 1,343/1,362 (+32), R4 1,621/1,697 (+52), R5 1,870/1,972 (+46 net).
      Verified same-row telecom filtering, `relatedArtifact` discriminators,
      R3 reference/chain/`_include`, and `item-subject` refusal in SQLite
      and HTTP `backend_contract`.
- [x] Before release, ran hosted CI and published `fhir-sqlite` `0.8.1`,
      `fhir-postgresql` `0.8.2`, `fhir-{mariadb,mssql,mysql,oracle}` `0.8.3`,
      `fhir-axum` `0.7.3`, `fhir` `5.2.1`, and `fhir-cli` `0.3.1` with
      signed tags and `check-published-match.sh` verified clean. Existing R4
      installations need one `upgrade` for the alias keys. The R5 upgrade
      from `7cd60ca2` adds the requested-period index independently, and
      the restricted-path upgrade adds digest adjuncts on SQL Server and
      Oracle (backfilled automatically by `upgrade`).

## Handoff from Claude (2026-12-28)

Follow-up to `d739a93f`. See the [local review](#local-review) for test results.

- [x] Resolve the source mismatch from `9f0a57b6` locally. All six database
      workspaces needed patch versions because their members share one
      version. See `TG1.2`.
- [x] Published the six port updates in dependency order, including their
      generators (`fhir-sqlite` `0.8.1`, `fhir-postgresql` `0.8.2`,
      `fhir-{mariadb,mssql,mysql,oracle}` `0.8.3`, `fhir-axum` `0.7.3`).
      Verified registry parity with `scripts/check-published-match.sh`
      (`36 matched, 0 mismatched`).
- [x] Released `fhir` 5.2.1 and `fhir-cli` 0.3.1 with signed tags
      (`fhir-v5.2.1`, `fhir-cli-v0.3.1`).
- [x] Merged [PR #206](https://github.com/fhir-rust/fhir-rust/pull/206)
      (`container-crate-list` at `ccf01e6e`) into `main`.
- [x] Reconciled `bin/cargo-dist-apt` with `publicprojects-io/cargo-dist-apt`
      at `352de54`. Pass the selected workspace manifest to `cargo deb`,
      update the old public key alias and remove duplicate crate-named
      archives. Retained the two APT layouts, workspace selection and
      `--no-push`. Tests with a disposable signing key and local remote
      passed, including refusal to stage over a dist workspace.
- [x] Updated all seven ignored `fuzz/Cargo.lock` files locally. Locked
      build checks passed for all six database fuzz workspaces and for
      the model targets with R2, R3, R4, R4B, R5 and R6 enabled separately.
      No fuzz campaigns ran. The lockfiles remain local by design.

## Code review of December 13–26 — 2026-12-27

The commits below credit Claude as a co-author. Priorities reflect the
observed impact. The December 26 audit (`docs/audits/2026-12-26.md`, deleted 2026-12-30; in git history)
documents both directions of the search defect.

- [x] **P0 — Return complete reverse includes** (`SV2.16`, `1a24386d`).
      Exclude all primary matches and deduplicate before enforcing the limit.
      Test two linked matches that sort before the includes. Verify every
      eligible ID at 1,000 and HTTP 400 with `too-costly` at 1,001.
- [x] **P0 — Skip dangling forward references** (`SV2.16`). Verify that
      1,001 missing targets yield HTTP 200 with no includes. Count resolved
      resources once across both directions and reject a genuine overflow.
      Both P0 cases failed before the fix in `fhir-axum/tests/edge.rs`
      (`check_include_limits`). They now pass on SQLite, including the case
      where only the union exceeds the cap.
- [x] **P1 — Use the successful startup's base URL** (`SV2.21a`, `1a24386d`).
      Each router now owns its URL. `fhir-axum/tests/in_process.rs` fails
      startup with `https://failed.example`, retries in the same process
      and checks `https://ready.example` in both `fullUrl` and `Location`.
      The URL tests also cover bracketed IPv6 hosts (audit finding 12).
- [x] **P2 — Share history helpers** (`P6.2h`, `P6.3`, `51570a51`, `f1c86822`).
      Five ports use `history_shares` and four use `history_since` from
      `fhir-store/src/search.rs`. Unit tests cover page ordering and rounding
      sub-microsecond cutoffs across a year boundary. All five live store
      suites passed.
- [x] **P2 — Synchronize the export test** (`SV2.15`, `c9551665`).
      The controller test in `fhir-axum/src/controllers/export.rs` deletes
      `b` between listing and reading, then checks that only `a` and `c`
      remain. The HTTP test in `export_while_busy.rs` checks the complete
      ordered prefix for every valid scheduling outcome.
- [x] **P2 — Check coverage comparability** (`F-212`, `d97021fd`). Keep
      both figures in `BENCHMARKS.md`. Test the coverage gate with lines
      executed in just one build and document how to compare runs across
      the December 25 change without attributing a metric change to new tests.
      `scripts/test-coverage-gate.sh` verified the two independent thresholds,
      overlapping builds, distinct filenames and an empty report.

## Release and handoff — 2026-12-27

- [x] Published `fhir-store` 0.5.1, the PostgreSQL, MariaDB, MySQL,
      SQL Server and Oracle workspaces 0.8.1, and `fhir-axum` 0.7.1.
      [Release checks](agents/release.md#before-any-release) §§1–4 passed.
      Verified the generated maps, clean-checkout package contents, shared
      core, hosted store suites and [HTTP tests on all five servers](https://github.com/fhir-rust/fhir-rust/actions/runs/52040433215).
      `cargo deny` and `cargo audit` passed with existing maintenance
      warnings for `chrono` and `paste`. All 36 published crates matched
      their sources, including the 17 released here. Only `fhir-codegen`
      (`publish = false`) was skipped. Verified seven signed tags on each
      mirror and 17 GitHub release SBOM digests.
- [x] Updated `axa` to 0.31.1 and `async-trait` to 0.1.95. Dependabot
      reported zero open alerts. The transitive `generic-array` remains
      pinned to 0.14.7 by `crypto-common` 0.1.7.
- [x] Verified the [published site](https://fhir-rust.github.io/) and
      CLI 0.3.0 installation via [Homebrew](https://github.com/fhir-rust/homebrew-tap/actions/runs/52036773366)
      and [APT](https://github.com/fhir-rust/apt/actions/runs/52036797129).
      The [WinGet manifest tests](https://github.com/fhir-rust/fhir-rust/actions/runs/52032332871)
      passed on Windows x64 and Arm64. Public catalog verification awaits
      [Microsoft review](https://github.com/microsoft/winget-pkgs/pull/515450).
- [ ] Once [microsoft/winget-pkgs#515450](https://github.com/microsoft/winget-pkgs/pull/515450)
      (`fhir-rust.fhir` 0.3.0) merges, verify `winget install fhir` and remove
      the pending-review note from `INSTALL.md`, `llms.txt`, `llms.json`, and
      (at the next `fhir`/`fhir-cli` release per `O10.11`) `fhir/README.md`,
      `fhir/fhir-cli/README.md`, and `fhir/llms.json`.
- [x] The Axum release workflow is on `main`. On 2026-12-28 it had no
      runs and the 0.7.1 release contained only `fhir-axum.cdx.json`.
- [ ] Dispatch `.github/workflows/fhir-axum-release.yml` for `0.7.1`,
      run `scripts/release-apt.py --package fhir-axum --version 0.7.1 ../apt`
      to add `fhir-axum 0.7.1` and re-sign `fhir-rust/apt` with
      `82BF 111F 4470 42D1 4B08  AF68 D272 4C1A 0E31 53FD`, push
      `fhir-rust/apt`, and verify its hosted Ubuntu `amd64`/`arm64` CI.

### Local review

Follow-up to the December 26 audit (`docs/audits/2026-12-26.md`, deleted 2026-12-30; in git history) on 2026-12-28.

- [x] Review recent release work. The new install profiles changed the six
      published generator packages. The registry checks failed for
      [PostgreSQL](https://github.com/fhir-rust/fhir-rust/actions/runs/52370821386)
      and [SQL Server](https://github.com/fhir-rust/fhir-rust/actions/runs/52370821328).
      Set the SQLite workspace to 0.8.1 and the other five to 0.8.2.
      Local registry comparison matched 15 published versions and skipped
      22 unpublished or private crates. No packages were published.
- [x] Resolve the requested release tag once and build its commit throughout
      `release.yml` (`TG1.4`). Tested the plan locally for CLI 0.3.1 and
      Axum 0.7.2, five targets each, and rejected malformed input.
      Download and APT packaging tests passed. Hosted builds remain untried.
- [x] **2** Both TLS steps now require a named R5 Patient write and read.
      Tested on PostgreSQL 19 with ordinary and hybrid-only TLS. A missing
      server failed the test even without an example corpus.
- [x] **3–4** All six ports checked 7,399 resources and 10,000 generated
      cases each. Missing and altered examples, missing definitions and
      invalid or zero case counts failed in mutation checks. See the
      [strict and retried counts](BENCHMARKS.md#in-memory-example-results).
      PostgreSQL 19 also passed the full live run over hybrid-only TLS.
      It reconstructed 7,039 resources and confirmed 357 expected refusals.
      Three resources lacked IDs.
- [x] **5–6 and 9** Server configuration, command help, unreadable listener
      settings and export errors have regression tests. The HTTP library,
      CLI and in-process suites passed locally.
- [x] **7 and 10** Corrected the history calculation label, input sizes
      and SQLite transaction notes. The map table now comes from all 18
      assets. A stale table failed the check.
- [~] **8** The PostgreSQL and SQLite commands check counts and historical
      rates. Comparable performance runs remain open ([F-236](spec/databases/audit.md#f-236)).
- [x] **11** Rejected `--max-repeat 0` and clarified `--fill`. The CLI
      passed 3 unit and 17 integration tests.

## Rust 1.101.0 / MSRV 1.99, Dependency Refresh, and Workspace-Wide Minor Release — 2026-12-26

Released from [`6f7ec03e`](https://github.com/fhir-rust/fhir-rust/commit/6f7ec03e948b07f0084ce22b135ef9ff8e165948):

- [x] Toolchain moved to Rust `1.101.0` and MSRV raised to `1.99` (`RV1.1`,
      `RV1.6`). Verified locally on `1.99` and `1.100`
      (`make ci-minimum-supported-rust-version`) and across all 13 green hosted
      CI workflows (`repository gates`
      [52005852807](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852807),
      `fhir Security Audit`
      [52005852842](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852842),
      `fhir-store CI`
      [52005852882](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852882),
      `fhir-mariadb CI`
      [52005852711](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852711),
      `fhir-mssql CI`
      [52005852750](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852750),
      `fhir-oracle CI`
      [52005852754](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852754),
      `fhir-sqlite CI`
      [52005852771](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852771),
      `fhir-postgresql CI`
      [52005852789](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852789),
      `fhir-mysql CI`
      [52005852808](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852808),
      `fhir-axum CI`
      [52005852729](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852729),
      `containers CI`
      [52005852703](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852703),
      `fhir companion features CI`
      [52005852707](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852707),
      and `fhir CI`
      [52005852666](https://github.com/fhir-rust/fhir-rust/actions/runs/52005852666)).
- [x] Upgraded dependencies across all 9 workspaces (`mssql` 4.3.1, removing
      `ring` everywhere so `deny.toml` now bans `ring` across all 9 workspaces
      with zero exclusions; `axa` 0.31 with `SV2.4a` amended for `504` write
      timeouts; `snomed` 0.67.1; `pasetors` 0.9; `quick-xml` 0.43;
      `rand_chacha` 0.10.1; website npm dependencies), superseding and closing
      all 18 Dependabot PRs (`#188`–`#205`).
- [x] Published all 36 publishable crates (`fhir-store` 0.5.0, six database
      ports 0.8.0 ×18, `fhir-axum` 0.7.0, `fhir` 5.2.0, `fhir-core` 3.5.0,
      `fhir-derive-macros` 1.7.0, `fhir-r2`–`fhir-r6` 4.4.0, `fhir-fake` 0.3.0,
      `fhir-cli` 0.3.0, `fhir-r7`–`fhir-r9` 0.0.7, `fhir-r1`/`fhir-r10` 0.0.6),
      verified `O10.11` (`36 matched, 0 mismatched, 1 skipped`), pushed 24
      SSH-signed tags to GitHub, GitLab, and Codefloe, and published 24 GitHub
      Releases with CycloneDX SBOMs (`fhir-cli-release.yml`
      [52019750502](https://github.com/fhir-rust/fhir-rust/actions/runs/52019750502)).

## Containerization with Podman and fhir-axum 0.6.3 — 2026-12-26

**Release decision, 2026-12-26** (`fhir-axum` 0.6.3, 1 crate, under the
2026-09-02 delegation and the owner's request to publish): `agents/release.md`
§§1–4 pass:

- §1. `scripts/check-published-match.sh` matched all 35 previously published
  crates (`0` mismatched, skipping only `fhir-axum` 0.6.3 and unpublished
  `fhir-codegen` 0.1.0). Clean-worktree `cargo package --list --locked` without
  `--allow-dirty` passed. `scripts/check-doc-examples.sh` passed locally and in
  hosted `repository gates`
  ([51933855095](https://github.com/fhir-rust/fhir-rust/actions/runs/51933855095)).
- §2. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  and `cargo test --locked` passed in `fhir-axum` locally and in hosted
  `fhir-axum CI`
  ([51933855052](https://github.com/fhir-rust/fhir-rust/actions/runs/51933855052),
  8/8 green including live HTTP over PostgreSQL 19, MySQL, MariaDB, SQL Server,
  and Oracle, MSRV 1.98, and `O10.11`).
- §3. `cargo deny --all-features check` and `cargo audit` (with documented
  `RUSTSEC-2026-0543` and `RUSTSEC-2024-0436` maintenance notices in
  `deny.toml`) passed, plus CycloneDX SBOM and Trivy `v0.77.0` (`0` blocking
  findings).
- §4. `fhir-axum/CHANGELOG.md`, `CHANGELOG.md`, `NEWS.md`,
  `fhir-axum/README.md`, and `doc/containerization-with-podman.md` match
  `SV1.7` (`Tested` level). No open High finding in
  `spec/databases/audit.md` and no open `P-` blocker in `spec/publishing.md`.

### Done

- [x] Rootless Podman `Containerfile` (`FROM scratch`, static `musl`
      `fhir_axum-cli` + `fhir_axum-init`, `readelf` zero `PT_INTERP`/`DT_NEEDED`,
      non-root `65532:65532`), `.containerignore`, `*_FILE` secret mounts
      (`SV3.5`, `SV4.1`), `containers/images.lock`,
      `scripts/container-{build,smoke-test,verify-release,test-independence}.sh`,
      and `scripts/check-containers.sh` (`15/15` mutation assertions in
      `scripts/test-check-containers.sh`, `T11.10`) — verified locally
      (`Darwin` `arm64`, including `--network=none` offline rebuild) and on
      hosted Linux `amd64` + `arm64` + clean-runner verify/load/smoke/`zot`
      publish
      ([run 51933855153](https://github.com/fhir-rust/fhir-rust/actions/runs/51933855153)).
- [x] Replaced `woodpecker-debian` (`docker.io/library/debian:stable-slim`) with
      digest-pinned `registry.fedoraproject.org/fedora:43`, allowlisted
      `registry.fedoraproject.org` in `.github/dependabot.yml`, and isolated
      per-workspace `Cargo.lock` fan-out plus PR concurrency cancellation across
      `bin/ci-changes` and `.github/workflows/`.
- [x] The [minimal Debian shared base build](https://github.com/fhir-rust/fhir-rust/actions/runs/52040433277/job/160907633395)
      with mmdebstrap and Buildah passed on hosted Linux on December 27.
- [x] Moved the MySQL test service off Docker Hub (2026-12-28). Oracle
      publishes separate MySQL Community Server 8.4.13 manifests. Verified
      the native arm64 server and an emulated amd64 create/write/read/drop.
      All 145 MySQL store integration tests passed in five module groups.
      `scripts/test-check-containers.sh` checks both pins, overrides, loopback
      publishing and the Docker Hub flag. Hosted CI remains unverified.
- [x] Ran all five required schema tests on MySQL 8.4.13 and MariaDB
      11.4.14. Each engine installed 3,869 / 5,813 / 7,523 tables and
      234 / 292 / 316 history triggers for R3 / R4 / R5. Removing the SQL
      client now fails all five tests on each engine (T11.13). Simulated
      leftover schemas and wrong table counts failed as expected (T11.15).
- [x] Mirrored both pins to disposable loopback Zot 2.1.24 with
      `scripts/container-mirror-mysql.sh`. Pulled the OCI manifests by their
      mirror digests, compared both image IDs, then ran an R3 installation
      with `FHIR_MYSQL_IMAGE` pointing at the arm64 mirror (20 tables and
      two triggers). No persistent registry was changed.
- [x] Quoted Rust module filters in the inactive Woodpecker mirrors.
      Parsed all 24 pipeline files and checked each command is a string.
      The mirrors have not run on a hosted worker.
- [x] Removed the Woodpecker Rust image dependency on Docker Hub
      (2026-12-28). The inactive mirrors now bootstrap Rust 1.101.0 on
      the locked Fedora 43 base. Verified both Fedora image IDs through
      disposable loopback Zot and started arm64 and emulated amd64 offline.
      The arm64 bootstrap checked formatting and Cargo metadata in all
      six workspaces and passed 79 MySQL map tests. The 19 container checks
      include wrong-image and wrong-workspace mutations.
- [x] Corrected the Woodpecker release definitions for library-only
      ports (C0.17, C0.18). Verified the tag guards, rebuilt all 18
      extracted crate archives with locked dependencies on macOS, checked
      their SHA-256 sums and generated 18 CycloneDX reports. Cargo 1.101.0
      reported a missing sibling hash during automatic workspace verification,
      so the script explicitly builds the extracted archives together.
      A warm cache hid a deliberately broken MySQL map archive. Isolated
      build directories caught it before staging. The offline regression
      test fails if the previous build directory is reused.
      No hosted Woodpecker jobs, uploads or crates.io publications ran.
- [x] Replaced the PostgreSQL 19 Docker Hub dependency with a rootless
      Podman build from signed Fedora 45 packages (2026-12-28). Native arm64
      and emulated amd64 both served SQL with the required lock settings,
      exited cleanly and round-tripped through disposable loopback Zot.
      HTTP CRUD and search passed. The server rejected plaintext and the
      store round-tripped a Patient over TLS and over hybrid-only TLS.
      The store reported 9 unit and 115 integration tests passed. The
      optional benchmark skipped its workload. With a limit of 400 per
      release the corpus produced 400 / 362 / 400 R3 / R4 / R5 round trips
      and 38 expected cardinality refusals.
      Hosted CI and Woodpecker have not run these changes.
- [x] Replaced the last Docker Hub image, `mariadb-test`, with MariaDB
      11.4.14 from signed upstream RPMs on AlmaLinux 9. Both native arm64
      and emulated amd64 accepted SQL and passed the loopback Zot digest
      check. Live TLS tests covered the stock self-signed certificate,
      a temporary CA and a TLS-only Observation round trip (T32, T72).
      Removing the CA produced `UnknownIssuer`. The five schema tests
      installed 3,869 / 5,813 / 7,523 tables and 234 / 292 / 316 triggers
      on R3 / R4 / R5. HTTP CRUD and search passed. No hosted job ran.
- [x] Verified all eight image pins against the registries after updating
      the Woodpecker release plugin to `4758dad1`. Verified its offline
      CLI on both architectures. All 22 container policy mutations and
      the MySQL, PostgreSQL and MariaDB launcher checks passed. All four
      mirrored PostgreSQL and MariaDB variants served SQL by digest with
      `--pull=never --network none` and shut down with exit status 0.
- [x] Fixed the PostgreSQL and MariaDB launchers' readiness check for
      running containers (2026-12-29). A running fixture without a readiness
      probe failed the launcher test before the fix. The static server's
      smoke test now uses the locked AlmaLinux image for TLS and mounts
      only the probe and its certificate and key. Replayed the local static
      archive offline through initialization, HTTP, restart, DNS and the
      trusted and untrusted CA checks.
- [x] Added the [Oracle server variant](doc/containerization-with-podman.md#oracle-backend)
      over `localhost/fhir-rust/debian-base:bookworm` (`SV1.10a`, 2026-12-29).
      Verified both Instant Client Basic Light 23.26.4 ZIP hashes. A wrong
      arm64 pin stopped the build before extraction. The native arm64 image
      rebuilt from cached layers offline with the same ID. Against Oracle
      Free, R5 initialization ran twice, the transport warning appeared,
      authenticated Patient create, read and search passed, shutdown exited
      cleanly and history survived an application restart. The cached Trivy
      scan of the Debian packages used the existing libc6 exception.
      On macOS, mmdebstrap used signed Debian repositories. The test used
      the repository slicer and Podman for final assembly. All 26 container
      policy mutations and the online and offline launcher checks passed.
      The Linux Buildah path, amd64 execution, hosted CI and Oracle transport
      TLS remain unverified in this run. No image was published.

### Remaining work

- [ ] Resolve Dependabot's blocked access to `registry.fedoraproject.org`.
      [Monday's run](https://github.com/fhir-rust/fhir-rust/actions/runs/52196748709)
      repeated the [December 26 failure](https://github.com/fhir-rust/fhir-rust/actions/runs/51932628581)
      on `/v2/fedora/tags/list` (403, egress not allowlisted) despite the
      `fedora-registry` declaration and reference in `.github/dependabot.yml`.
      The job metadata listed only GitHub. Check the [proxy allowlist](https://docs.github.com/en/code-security/how-tos/secure-your-supply-chain/manage-your-dependency-security/resolve-a-blocked-host)
      and verify a successful hosted Docker update before closing.
- [ ] Review and expire or renew the `CVE-2026-146838` (`libc6` `CP1255`/`yi_US`
      iconv) exception in `containers/exceptions.toml` before `2027-03-26`.

## Audit of 2026-12-22

Work from the 2026-12-22 audit (`docs/audits/2026-12-22.md`, deleted 2026-12-30; in git history), in order. Each item closes
when its test exists, fails without the fix (`T11.10`) and passes with it, on
every engine named. A change to the shared core is made in all six ports at
once (`W16.7`).

**State on 2026-12-23:** the fixes are released; the evidence for each is in the
register. Items still open below wait for the owner.

**Release decision, 2026-12-23** (Claude, under the 2026-09-02 delegation and the
owner's approval of this release): `agents/release.md` §§1–4 pass at `5ef326b`.
§1: `check-published-match` 6 matched, 0 mismatched, the rest not yet published;
`regen-assets --check` current in all six ports; doc examples 33 of 33; tutorials
run, tutorial 7 after a fix the hosted gate asked for; `cargo package --list` in a
clean worktree. §2: `bin/ci-local --fast` and the live suites of all six engines
passed here and hosted. §3: `cargo deny` ok in nine workspaces, `cargo audit` only
allowed warnings. §4: changelogs and register current; no open High finding against
a crate. 30 crates published from the clean worktree, none failed; afterwards 36
matched, 0 mismatched; 18 signed tags on GitHub, GitLab and Codefloe. Tutorial 1
then ran twice from crates.io. Codeberg has no repository to push to.

**Release decision, 2026-12-24** (Claude, under the 2026-09-02 delegation; the owner
asked for this release and approved skipping the publish cooldown): ports 0.7.2,
`fhir-store` 0.4.1, `fhir-axum` 0.5.1 and `fhir-derive-macros` 1.6.6, 21 crates.
`agents/release.md` §§1–4 pass at `7e347e3`. §1: `regen-assets --check` current in all
six ports; doc examples 33 of 33; `cargo package --list` in a clean worktree. §2: the
live suites of all six engines passed here, and hosted at `062388d`, which differs
from the release in documentation and gate scripts only. One hosted job, Clippy
with several releases, failed on an unused import in a test; no crate contains it, and it
is fixed in `209792c`. §3: `cargo deny` ok in nine workspaces, `cargo audit` only
allowed warnings. §4: changelogs and register current; no open High finding. Afterwards
36 matched, 0 mismatched; 9 signed tags on the three hosts.

**Release decision, 2026-12-25** (Claude, under the 2026-09-02 delegation and the owner's
request to publish as seen fit): the six ports 0.7.3, 18 crates, from `b1cf4ea`.
`agents/release.md` §§1–4 pass there. §1: 18 published versions matched, 0 mismatched;
`regen-assets --check` current in all six ports; doc examples 33 of 33; tutorials run;
`cargo package --list` in a clean worktree. §2: full live suites of all six engines here,
and hosted on the release commit. The model's own hosted run was still going; none of
its code changed. §3: `cargo deny` ok in nine workspaces, `cargo audit` no errors. §4:
changelogs and register current; no open High finding. 6 signed tags on the three hosts.

**Release decision, 2026-12-25, second** (Claude, same delegation and request): the six
ports 0.7.4, 18 crates, from `8718744`. `agents/release.md` §§1–4 pass there. §1: 18
published versions matched, 0 mismatched; `regen-assets --check` current in all six
ports; doc examples 33 of 33; tutorials run; `cargo package --list` in a clean
worktree. §2: full live suites of the four changed ports here, and of all six hosted; every
hosted workflow green on the release commit. §3: `cargo deny` ok in nine workspaces,
`cargo audit` no errors. §4: changelogs, matrix and register current; no open High
finding. 6 signed tags on the three hosts.

**Release decision, 2026-12-25, third** (Claude, same delegation and request): the six
ports 0.7.5, 18 crates, from `2433ad7`. `agents/release.md` §§1–4 pass there. §1:
nothing claims a published number it does not match; `regen-assets --check` current in
all six ports; doc examples compile and tutorials run; `cargo package --list` in a
clean worktree. §2: full live suites of the four changed ports here (on MySQL and
MariaDB one test failed on the wording of an error, was fixed and rerun with the suites
around the change), and of all six hosted; every hosted workflow green on the release
commit. §3: `cargo deny` ok in nine workspaces, `cargo audit` no errors in the six
ports. §4: changelogs, matrix and register current; no open High finding. After
publication 36 published versions matched, 0 mismatched. 6 signed tags on the three
hosts.

**Release decision, 2026-12-25, fourth** (Claude, same delegation and request): the six
ports 0.7.6 (18 crates), `fhir-axum` 0.6.0 and `fhir` 5.1.1, from `f1c8682`.
`agents/release.md` §§1–4 pass there. §1: nothing claims a published number it does not
match; assets, doc examples and tutorials checked by the hosted jobs; `cargo package
--list` in a clean worktree. §2: full live suites of all six engines here and hosted, and
the server over each of the five networked engines; every hosted workflow green on the
release commit. §3: `cargo deny` and `cargo audit` ok (hosted security run). `fhir-axum`
ignores one advisory, unmaintained `paste` through the Oracle driver, and links `ring`
through the SQL Server driver without using it, both as in `fhir`. §4: changelogs, matrix
and register current; the High finding **F-228** is fixed in this release. After
publication 36 published versions matched, 0 mismatched. 8 signed tags on the three hosts.

**Release decision, 2026-12-25, fifth** (Codex, under the 2026-09-02
delegation and the owner's request). Published 20 crates from
[`35dca75f`](https://github.com/fhir-rust/fhir-rust/commit/35dca75f73c049a124f7222a6ef568b3bd81becc)
including `fhir-store` 0.4.2, the six database ports 0.7.7 and `fhir-axum` 0.6.1.
The released workspaces passed `agents/release.md` §§1–4.

- §1. All 16 previously published versions at their current numbers matched.
  Package lists passed in a clean worktree. All six generators reproduced
  the R3, R4 and R5 maps. The hosted example and tutorial checks passed.
- §2. Build, lint and test jobs passed for each released workspace, including
  the six live store suites and HTTP over the five networked engines.
- §3. The advisory and license checks passed. Cargo audit reported the
  allowed maintenance warnings for `paste` and `chrono`.
- §4. The changelogs and conformance matrix retain the existing levels.
  No High finding was open for this release. It includes **F-233** through
  **F-235**. All eight signed tags were verified on GitHub, GitLab and
  Codefloe. Each has a [GitHub Release](https://github.com/fhir-rust/fhir-rust/releases).

After publication, all 36 registry versions matched the source (`O10.11`).
The only skip was the unpublished `fhir-codegen`. The
[Pages deployment](https://github.com/fhir-rust/fhir-rust.github.io/actions/runs/51831512788)
served the updated audit register.

**Release decision, 2026-12-25, sixth** (Claude, under the 2026-09-02 delegation and the
owner's request): the six database ports 0.7.8 (18 crates) and `fhir-axum` 0.6.2, from
[`5b0f1139`](https://github.com/fhir-rust/fhir-rust/commit/5b0f11390bc989c3eb14ecdc88d0a91403ba888b).
Tests only; nothing changes in how the crates work. `agents/release.md` §§1–4 pass there.

- §1. Before the bump was published, no crate claimed a published number it did not match.
  All six generators reproduce the maps; doc examples and tutorials run; package lists
  pass in a clean worktree.
- §2. Every hosted workflow is green on the release commit, with the live suites of all six
  engines. Here, the server's own tests and HTTP over the five networked engines.
- §3. `cargo deny` and `cargo audit` pass in the seven released workspaces.
- §4. Changelogs, matrix and register are current, and no High finding is open.

After publication 36 published versions matched, 0 mismatched. 7 signed tags are on the
three hosts, each with a GitHub Release.

### Before the next release

- [x] **`fhir-axum` locks a dependency with two new advisories, so its
      security gate fails** ([F-210](spec/databases/audit.md#f-210), High).
      `cargo update -p orion` in `fhir-axum`. `fhir/Cargo.lock` already has
      0.18.2. *Test:* `cargo deny check` passes in all nine workspaces.
- [x] **The new release workflow should fail to build both Linux binaries**
      ([F-204](spec/databases/audit.md#f-204), High). Set `RUSTUP_TOOLCHAIN:
      stable` for the job, or add the target to the pinned toolchain. *Test:*
      run the workflow by dispatch before the next `fhir-cli-v*` tag.
- [x] **The minimum-version jobs do not test the minimum version**
      ([F-206](spec/databases/audit.md#f-206), Medium). Set `RUSTUP_TOOLCHAIN`
      on the job and assert `rustc --version`. *Test:* a 1.99-only feature
      makes the job fail.
- [x] **Released binaries have no checksums, SBOM or provenance**
      ([F-205](spec/databases/audit.md#f-205), Medium). Build with a read-only
      token, upload from a separate job with `SHA256SUMS`, an SBOM and an
      attestation, and verify them in both scripts. *Test:* both scripts
      refuse an altered archive.

### Upgrades

- [x] **An interrupted `upgrade` cannot be rerun, though the annexes say
      rerunning resumes** ([F-179](spec/databases/audit.md#f-179), High).
      Filter adds, drops and the moved-column probe against the live
      catalogue, and exempt upgrades from the statement timeout. *Test:* stop
      an upgrade after each phase (adds, re-shred, first drop), rerun it, and
      compare the schema with a fresh install, on all four engines.
- [x] **`upgrade` records success before the search columns are backfilled**
      ([F-186](spec/databases/audit.md#f-186), Medium). Record
      `backfill_pending` with the checksum, clear it afterwards, and make
      `init` and the server's mount check resume or refuse while it is set.
      *Test:* fail the backfill, then assert that the store will not serve
      searches until it completes.
- [x] **An upgrade that drops an indexed column always fails**
      ([F-188](spec/databases/audit.md#f-188), Medium). Drop the dependent
      indexes, found through `sys.index_columns`, first. *Test:* upgrade a
      schema whose moved column is an indexed reference.

### Storing, finding and converting data

- [x] **`fhir-postgresql` refuses a valid resource whose searchable text is
      long** ([F-178](spec/databases/audit.md#f-178), High). Index a bounded
      expression (`left(col, n)`) or an adjunct and add the matching predicate
      to the search builder. Existing schemas need an index migration. *Test:*
      a `ValueSet` with an 8,000-character description is stored, found by
      prefix, and returned equal.
- [x] **A Greek name typed in capitals is not found when the prefix ends in
      sigma** ([F-189](spec/databases/audit.md#f-189), Medium). Map `ς` to `σ`
      in `expand` in all six ports and in `L6`. This changes stored `_norm`
      values, so it needs a refold migration (`L12`, `L13`); `backfill_norm`
      fills only NULLs. *Test:* the pair above on every engine, plus a
      property test that a folded prefix is a prefix of the folded whole.
- [x] **The shredder does not apply the lexical rules `V9.1` says always run**
      ([F-190](spec/databases/audit.md#f-190), Medium). Carry the primitive
      kinds into the map and check them on write only (as `V9.4a` does), or
      narrow `V9.1` to what is checked. *Test:* a refusal test for each kind,
      naming the path.
- [x] **Concurrent writes can fail a legitimate `put` or abort a healthy
      upgrade** ([F-196](spec/databases/audit.md#f-196), Medium). Take a
      per-id `GET_LOCK` or lock a stripe row, retry `purge`, and verify inside
      the re-shred transaction. *Test:* race `put` with `purge`, and write
      during a re-shred.
- [x] **`last_updated` can go backwards, so a client polling history can miss
      a version** ([F-197](spec/databases/audit.md#f-197), Medium). Take the
      time after the lock, and never earlier than the previous version's.
      `fhir-postgresql M14.17` prescribes `now()` and needs amending. *Test:*
      hold the lock, queue two writers, and assert that times rise with
      versions.
- [x] **One stored value or a client locale can break numeric search**
      ([F-194](spec/databases/audit.md#f-194), Medium). `TRY_CAST` on SQL
      Server, `DEFAULT NULL ON CONVERSION ERROR` on Oracle, and set
      `NLS_NUMERIC_CHARACTERS`. Decide how out-of-range values match. *Test:*
      store `1e400` and search quantities; repeat under
      `NLS_LANG=GERMAN_GERMANY.AL32UTF8`.
- [x] **Three inputs reach SQL Server as errors instead of being handled**
      ([F-195](spec/databases/audit.md#f-195), Medium). Truncate by UTF-16
      units on write, backfill and search; match nothing for a non-boolean
      token; skip a repeated sort column. *Test:* one live case for each
      input.
- [x] **Strict cross-release conversion can return a document the target
      release rejects** ([F-201](spec/databases/audit.md#f-201), Medium).
      Return `Complex` for `BackboneElement` and `Element`. *Test:* over every
      release pair's element tables, no primitive-to-object change goes
      unreported.
- [x] **The client reports a successful create as an error when the server
      sends no body** ([F-202](spec/databases/audit.md#f-202), Medium). Send
      `Prefer: return=representation`, and return an empty success as its own
      outcome carrying `Location` and `ETag`. *Test:* mock an empty `201` and
      an empty `200`.
- [x] **FHIR® XML with a narrative cannot be read, and stray text is dropped
      silently** ([F-203](spec/databases/audit.md#f-203), Medium). Keep the
      `div` subtree verbatim both ways, and refuse non-whitespace text
      elsewhere. Until then return an explicit error and state the limit in
      the README. *Test:* round-trip the official examples that have a
      narrative through typed XML.

### Server behaviour and performance

- [x] **Queries have no time limit on the common connection paths**
      ([F-191](spec/databases/audit.md#f-191), Medium). Apply the default
      inside `connect_full` when the options lack one. Use
      `max_execution_time` on MySQL and `max_statement_time` on MariaDB.
      *Test:* a store connected by DSN reports the limit through `SHOW
      statement_timeout`.
- [x] **A search page is read one resource at a time, and the matrix says
      otherwise** ([F-192](spec/databases/audit.md#f-192), Medium). Expose
      `get_all` through `AnyStore`, load each table with `rid IN (…)`, batch
      and de-duplicate `_revinclude`, and cache prepared statements. *Test:*
      count statements for a 100-entry page and assert a bound that does not
      grow with the page.
- [x] **Common searches scan whole tables**
      ([F-193](spec/databases/audit.md#f-193), Medium). Index `(code, system)`
      and `last_updated`, and amend `P6.4`'s column order. For history, select
      keys first and then load those bodies. *Test:* query-plan cases for a
      bare token, `_lastUpdated` and system history.
- [x] **Overload is handled badly, and the metrics hide it**
      ([F-199](spec/databases/audit.md#f-199), Medium). Interrupt abandoned
      reads, map busy and closed-connection errors to `503` with
      `Retry-After`, record metrics outside the timeout layer, and document
      that a write's `408` is indeterminate. *Test:* a request that times out
      appears in `/metrics`; a locked database answers `503`.
- [x] **Responses depart from the FHIR® HTTP rules in five places**
      ([F-200](spec/databases/audit.md#f-200), Medium). Return `last_updated`
      from the store and stamp it (amending `SV2.21`), correct both URLs using
      a configured base URL, refuse repeated headers with `400`, and test the
      type actually sent. *Test:* one request test for each of the five.

### CI, tests and the rest

- [x] **The full example corpus never runs in CI, and the skip reads as a
      pass** ([F-207](spec/databases/audit.md#f-207), Medium). Run `corpus::`
      where the corpus is fetched, and fail there on a skip. *Test:* remove
      the corpus in that job and watch it fail.
- [x] **A port change that breaks `fhir` does not run `fhir`'s CI**
      ([F-208](spec/databases/audit.md#f-208), Medium). Add the port,
      `fhir-store` and `fhir-axum` paths to both, and a test with
      `mysql,mariadb,mssql` enabled together. *Test:* `bin/test-ci-local`
      asserts that a `fhir-mysql` change selects `fhir`.
- [x] **Two source gates stop reading a file at its first test module**
      ([F-209](spec/databases/audit.md#f-209), Medium). Remove only the
      `#[cfg(test)]` items and scan the rest. *Test:* a self-test with a
      violation after a test module.
- [ ] **`fhir-mssql`, `fhir-oracle` and `fhir-axum` are below 99% line coverage**
      ([F-212](spec/databases/audit.md#f-212), Low). The other six reached it by
      2026-12-25, and `bin/test-coverage` holds each to its floor. The
      missing tests named in this audit matter more than the percentage. *Test:* the hosted job fails when coverage drops.
- [x] **Smaller defects** ([F-211](spec/databases/audit.md#f-211), Low). Fix
      each in place. *Test:* a search test for the last day, and a refusal
      test for a non-canonical `integer64`.

### Withheld security findings

- [x] Released 2026-12-23, and the detail of F-180 to F-185, F-187 and F-198 is in the
      [register](spec/databases/audit.md#withheld-2026-12-22)
      ([SECURITY.md](SECURITY.md)); the matrix cells it affects are annotated.

### To release

- [x] Release `fhir-store` before the ports, and the ports before `fhir-axum`.
      The API changes are breaking: `resign_history` takes a policy, `Got` and
      `PutOutcome` gain `last_updated`, and `fhir-sqlite` gains
      `StoreError::Busy`.
- [x] Tell users that every existing database needs one `upgrade`: the relational
      maps and the fold changed ([NEWS.md](NEWS.md), the changelogs).

### Follow-up

- [x] Index tokens by `(code, system)` on the other five ports
      ([F-193](spec/databases/audit.md#f-193), `P6.4`). Measured first; done
      with an index on `last_updated`, which they also lacked
      ([F-216](spec/databases/audit.md#f-216)).
- [x] Refuse an integer written `-0`, which came back as `0`
      ([F-217](spec/databases/audit.md#f-217)).
- [x] Store hostile values on all six live engines and compare what comes back.
      Two gaps, both fixed: PostgreSQL ([F-218](spec/databases/audit.md#f-218))
      and Oracle ([F-219](spec/databases/audit.md#f-219)).
- [x] Apply the lexical rules inside extensions and contained resources, and to
      partial `instant` values ([F-190](spec/databases/audit.md#f-190)). Shipped
      in `0.9.0` across all six ports (`Lexical::Instant`, extension `url` /
      primitive `value[x]` / nested extensions, and `shred_in_map` /
      `validate_contained` on write; `shred_stored` still carries stored rows).

### Found after the release

- [x] On Oracle, `TRUNCATE` empties a history table
      ([F-215](spec/databases/audit.md#f-215), Medium). Fixed in `fhir-oracle`
      0.7.1.
- [x] The `fhir` REST client had only been tested against a mock server.
      `scripts/check-client-server.sh` runs every client method against a real
      `fhir-axum` on R4 and R5; no defect found. In the gates.
- [x] Release 0.7.1 of the six ports; users of all but `fhir-sqlite` then run
      `upgrade` once.
- [x] `fa796f28` switched `fhir-fake tests` to the test profile. On hosted
      runners the `Test (r5)` job fell from
      [1h 54m 40s](https://github.com/fhir-rust/fhir-rust/actions/runs/51678864975)
      to [13m 52s](https://github.com/fhir-rust/fhir-rust/actions/runs/51686755049).
      The fake data step alone fell from 99m 38s to 4m 23s.
- [x] `ORA-24416` (invalid session pool) failed the first test of one live Oracle
      run at load 50 to 60. Oracle's client can open a pool without a session
      ([F-235](spec/databases/audit.md#f-235)); fixed 2026-12-25.
- [~] Isolate the Oracle Instant Client crash during the HTTP outage test
      ([F-237](spec/databases/audit.md#f-237)). The synchronized relay
      localized the crash to readiness during disconnection on macOS arm64
      with 23.3.0.23.9. With 23.26.3.0.0 one run passed and a later run
      returned 503 after reconnecting. Isolate the native crash separately
      from the recovery failure (`SV4.3`).

### Owner decisions

- [x] Fold `ς` to `σ`, enforce the lexical rules on write, and let an
      out-of-range number match nothing. Carried out under the instruction of
      2026-12-22 to fix the findings; the owner can still reverse each before the
      release.
- [x] Coverage target: 95% as now, or 99%
      ([F-212](spec/databases/audit.md#f-212)): 99%, decided 2026-12-24.
- [x] At the next release of `fhir-r2` to `fhir-r6`, correct the `fhir` version in
      their READMEs and empty `EXEMPT` in `scripts/check-readme-versions.sh`
      ([F-223](spec/databases/audit.md#f-223)). Done in 4.4.0 (`6f7ec03e`,
      2026-12-26).

## `fhir-fake` rename and review of the 5.0.0 work — 2026-12-21

Merged to `main` for release; publication is recorded in `CHANGELOG.md`.

- [x] Renamed `fhir-random` to `fhir-fake` and `fhir random` to `fhir fake`
  (`fhir-cli` 0.2.0, `fhir` 5.0.1). The installed `fhir` runs it.
- [x] Fixed nine review findings in the CLI, the generator, `bin/ci-local`,
  the MSRV job, `check-tags.sh` and stale crate counts (`fhir/CHANGELOG.md`).
- [x] `fhir-axum` 0.4.8: `main`'s CI was red because 0.4.7's changelog entry
  was committed after publishing.
- [x] Live suites, local: PostgreSQL 19 173 passed; MySQL 8.4 211 (1 ignored);
  MariaDB 11.4 209 (1 ignored); Oracle Free 23 200; Azure SQL Edge 188, on
  port 11444 because an SSH tunnel holds 11433. No failures.
- [x] Published all four on 2026-12-22 (36 matched, 0 mismatched).
- [x] `apt install fhir`: verified by `fhir-rust/apt`'s hosted test on Ubuntu
  amd64 and arm64.
- [x] `brew install fhir`: `fhir-rust/homebrew-tap`'s hosted test installs,
  tests and audits it on macOS arm64, macOS x86_64 and Ubuntu. Not run on
  this Mac: `/opt/homebrew` is not writable by the publishing user.
- [ ] Each `fhir-cli` release now also needs its `fhir-cli-v<version>` tag
  pushed (the binaries build from it), then `scripts/release-apt.py` and
  `scripts/release-brew.py`. The apt repository grows about 90 MB a
  release; GitHub Pages stops at 1 GB.
- [ ] For each CLI release, generate the `fhir-rust.fhir` manifests with
  `scripts/release-winget.py`, run `fhir-cli-winget.yml` on x64 and Arm64,
  and submit them to `microsoft/winget-pkgs`.
  [PR #515450](https://github.com/microsoft/winget-pkgs/pull/515450)
  now submits 0.3.0. After Microsoft accepts it, verify the public catalog
  with `winget install --id fhir-rust.fhir --exact` and remove the
  "once winget lists it" notes (`INSTALL.md`, the READMEs, `llms.*`).
- [x] Verified that `fhir/llms.json` in `fhir` 5.2.0 names the WinGet
  package `fhir-rust.fhir` (`6f7ec03e`). Update its availability note
  with the next model release after catalog acceptance (`O10.11`).
- [ ] **Owner:** back up the rotated apt signing key (`gpg --export-secret-keys
  --armor 82BF111F447042D14B08AF68D2724C1A0E3153FD`; replaces the previous
  passphraseless `'fhir-rust apt repository'` key `23EC…1DFD`).
- [ ] **Owner:** decide whether to yank `fhir-random` 0.1.0 and `fhir-cli`
  0.1.0.

## Update and verification — 2026-12-20

Published on 2026-12-20 from `cb16de4` (`f850189`, `41b6d5d`, `cb16de4`):
`fhir-sqlite-map` 0.6.16, `fhir-sqlite-gen` 0.6.16, `fhir-sqlite-store`
0.6.16, and `fhir-axum` 0.4.6 (`--locked`,
`CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`), with SSH-signed tags
[`fhir-sqlite-v0.6.16`](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-sqlite-v0.6.16)
and
[`fhir-axum-v0.4.6`](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-axum-v0.4.6)
pushed to GitHub, GitLab, and CodeFloe (Codeberg failed with `Cannot find
repository`), GitHub Releases created, `scripts/check-tags.sh` passing (`229`
well-formed tags), and `scripts/check-published-match.sh --diff` matching
`34/34` (`0` mismatched, `0` skipped).

- [x] **Dependencies and lockfiles (`O10.11`, `W16.11`):** bumped `fhir-sqlite`
  to `0.6.16` (`rusqlite` `0.44` bundled) and `fhir-axum` to `0.4.6` (`axa`
  `0.26.1`, `snomed` `0.60.0`, dev `rusqlite` `0.44`, sibling path floors
  aligned). Updated `Cargo.lock` only across the other seven workspaces (`jiff`
  `1.1.1`, `rustls` `0.23.49` — kept at `0.23.48` in `fhir-mysql` and
  `fhir-mariadb` because `0.23.49` deprecates `ClientConfig::builder()`, called
  in `src/ssl.rs`'s `#[cfg(test)]` mirror of `mysql_async` under `-D warnings`;
  migrate to `builder_with_provider()` on their next source bump — `aws-lc-rs`
  `1.20.0`, `tokio` `1.54.2`, etc.) so
  already-published source archives stay unchanged (`check-published-match.sh`:
  30 matched, 0 mismatched, 4 skipped pre-publish; 34 matched, 0 mismatched,
  0 skipped post-publish).
- [x] **Test organization and `SV2.3a` coverage (`fhir-axum`):** folded
  stateless suites (`config.rs`, `terminology_identity.rs`) and `requests` into
  `fhir-axum/tests/main.rs` (keeping `mount.rs` and the ten `app::boot`
  binaries separate because `STORES`, `VERIFIER`, and `TERMINOLOGY` are
  process-lifetime `OnceLock`s); fixed `tests/export_restart.rs` stdout parsing
  under Rust `1.98`; added `controllers::fhir::negotiation_tests` covering
  `SV2.3a` (**F-174**) refusal and precedence branches.
- [x] **MSRV and toolchain (`RV1.1`–`RV1.5`):** confirmed Rust stable is
  `1.100.1` (`N-2` = `1.98`, `N-1` = `1.99.1`). Verified `cargo check
  --workspace --all-targets --locked` and `cargo test --workspace --locked`
  across all nine workspaces on `1.98` and `1.99.1`, plus `cargo +1.100.1 check
  --workspace --all-targets --locked` across all nine workspaces. Updated
  [`spec/rust-msrv-n-minus-2/index.md`](spec/rust-msrv-n-minus-2/index.md).
- [x] **Benchmarks, coverage, and live checks (`W16.10`):** ran
  `make test-benchmarks` (`fhir-store` Criterion `0.8` audit chain) and
  `make test-coverage` (`cargo-llvm-cov 0.9.2`: `fhir-store` `96.40 %`,
  `fhir-axum` `95.37 %`). Ran `fhir-axum`'s `pg_backend` test live against
  PostgreSQL 19 (`6.21 s`). Recorded updated numbers in
  [`BENCHMARKS.md`](BENCHMARKS.md).
- [x] **Security, supply chain, and GitHub posture:** verified
  `scripts/check-crypto-inventory.sh` (16 lockfiles OK), `cargo deny check`
  (all 9 workspaces OK), `cargo audit` (all 9 workspaces: 0 vulnerabilities,
  only existing allowed warnings for `chrono` RUSTSEC-2026-0543 and `paste`
  RUSTSEC-2024-0436), `cargo sweep --recursive --installed` / `--time 14`
  (0 B cleaned), Private Vulnerability Reporting `enabled: true`, and 0 open
  Dependabot alerts. Triaged 23 unread `fhir-rust/fhir-rust` GitHub
  notifications (all Dependabot PRs) and 7 open Dependabot PRs (`#177`–`#183`),
  all superseded by these updates; after pushing `main`, Dependabot
  auto-closed `#177`–`#180` and `#182` and updated `#181` (`axa 0.26.1 ->
  0.27.0`) and `#183` (`snomed 0.60.0 -> 0.62.0`) to newer bumps (left open
  alongside their two notifications). Marked the 21 handled Dependabot
  notifications done. PR `#142` remains open for owner reply.
- [x] **Specs, docs, agents, skills, `llms.*`, and website:** aligned
  PostgreSQL 19 floor (`spec/databases/01-scope.md`,
  `spec/post-quantum-cryptography/index.md`, `fhir-postgresql/tasks.md`,
  `doc/faq.md`), `spec/index.md` (`X15.9` closed 2026-12-16, 13 cross-family
  docs), `index.md`, `README.md`, `AGENTS.md`, `CLAUDE.md`, `agents/*.md`,
  `llms.json`, `llms.txt`, `fhir-skill/SKILL.md`, and
  `fhir-rust-maintainer-skill/SKILL.md` (all `< 40k` bytes). Upgraded
  `fhir-rust.github.io` (`@lilydesignsystem/svelte-headless` `0.23.0` fixing
  the `0.13.1` deprecation warning, `@lilydesignsystem/svelte-text-size-picker`
  `0.4.1`, Svelte `5.61.1`, SvelteKit `3.5.3`, Vite `8.4.4`, `marked`
  `18.4.2`), removed completed `MIGRATION_TASKS.md`, pinned deploy workflow
  SHAs, added Schema.org JSON-LD (`WebSite`, `SoftwareSourceCode`,
  `TechArticle`, `BreadcrumbList`, `FAQPage`), and added per-locale split
  search index (`/search-index/en.json`).
- [x] **Run in full 2026-12-21 (above). Not run on 2026-12-20:** the five
  server-engine full live test suites (`fhir-postgresql`, `fhir-mysql`,
  `fhir-mariadb`, `fhir-mssql`, `fhir-oracle`) had lockfile-only changes and
  were not re-run in full locally (`fhir-axum`'s `pg_backend` test did pass
  live against PostgreSQL 19).

## Release checks — 2026-12-16

- [x] For the 21-crate release across nine versioned units (`fhir-derive-macros`
  1.6.5, `fhir` 4.2.11, `fhir-postgresql` 0.6.12, `fhir-sqlite` 0.6.15,
  `fhir-mysql` 0.6.12, `fhir-mariadb` 0.6.12, `fhir-mssql` 0.6.14,
  `fhir-oracle` 0.6.11, and `fhir-axum` 0.4.5), pre-publication
  `scripts/check-published-match.sh` matched 13 published crates and skipped
  only the 21 new versions with 0 mismatches. Shared core passed across 130
  files (`scripts/check-shared-core.sh`). All six ports passed
  `regen-assets --check`, all nine workspaces passed `cargo deny check` and
  `cargo audit`, and clean-worktree `cargo package --list --locked` verified
  every asset-bearing crate (`fhir-derive-macros` and all six `fhir-*-map`
  crates) from `c3379d3`. PostgreSQL remains at Reference level; SQLite,
  MySQL, MariaDB, SQL Server, and Oracle remain at Store level; none has an
  open High finding or publishing blocker (`agents/release.md` §§1–4).
- [x] Approved all 21 crates under `agents/release.md` §§1–4 after all ten
  hosted GitHub Actions workflows passed on `c3379d3`:
  [repository gates](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586443)
  (11/11 jobs),
  [`fhir` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586267),
  [`fhir` Security Audit](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586480),
  [`fhir-postgresql` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586356),
  [`fhir-sqlite` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586339),
  [`fhir-mysql` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586305),
  [`fhir-mariadb` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586244),
  [`fhir-mssql` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586354),
  [`fhir-oracle` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586511),
  and
  [`fhir-axum` CI](https://github.com/fhir-rust/fhir-rust/actions/runs/49746586411).
- [x] Published all 21 crates across nine signed releases on 2026-12-16 from
  `cfc03f6` with `--locked` and `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`:
  [`fhir-derive-macros` 1.6.5](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-derive-macros-v1.6.5),
  [`fhir` 4.2.11](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-v4.2.11),
  [`fhir-postgresql` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-postgresql-v0.6.12),
  [`fhir-sqlite` 0.6.15](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-sqlite-v0.6.15),
  [`fhir-mysql` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mysql-v0.6.12),
  [`fhir-mariadb` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mariadb-v0.6.12),
  [`fhir-mssql` 0.6.14](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mssql-v0.6.14),
  [`fhir-oracle` 0.6.11](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-oracle-v0.6.11),
  and
  [`fhir-axum` 0.4.5](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-axum-v0.4.5).
  Verified all nine ED25519 tag signatures (`scripts/check-tags.sh`: 227
  well-formed tags), attached CycloneDX SBOMs (`O10.10`) to all nine GitHub
  Releases, pushed tags to GitHub, GitLab, and Codefloe, and verified
  `scripts/check-published-match.sh` matches all 34 crates with 0 mismatches
  and 0 skips (`O10.11`).

## Release checks — 2026-12-15

- [x] For SQLite 0.6.14 and SQL Server 0.6.13, the pre-publication
  comparison matched 28 published crates and skipped only the six new
  versions. The local Cargo age override was scoped to the registry checks
  and release commands. Each port passed map regeneration, formatting,
  Clippy with warnings denied, `cargo deny`, `cargo audit` and a locked
  workspace publication dry run. Verified all six package lists from a
  clean checkout of `d68f1ba` and the six CycloneDX inventories from CI.
  [Repository gates](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704332)
  passed all 11 jobs. Both ports remain at Store level. Neither has an
  open High finding or publishing blocker.
- [x] Approved SQL Server 0.6.13 under `agents/release.md` §§1–4 after
  [all six jobs](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704404)
  passed, including the live SQL Server 2022 suite.
- [x] Approved SQLite 0.6.14 under the same checks after
  [all seven jobs](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704310)
  passed. The live job ran 35 store unit and 104 integration tests with no
  skips. The [Axum workflow](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704359)
  and [security audit](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704464)
  also passed at `d68f1ba`.
- [x] Published the map, generator and store for
  [SQL Server 0.6.13](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mssql-v0.6.13)
  and [SQLite 0.6.14](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-sqlite-v0.6.14)
  on 2026-12-15. The first map uploads returned HTTP 403. After publish
  access was restored, all six locked uploads succeeded. Both signed
  tags and the six downloaded archives identify `72e122b`. Verified
  the archives against the registry checksums and source, and the six
  release attachments against the CycloneDX inventories from CI.
  After publication, `scripts/check-published-match.sh` matched all
  34 crates with zero mismatches and zero skips (O10.11).

## Verification and fixes — 2026-12-15

- [x] SQLite quickstart cleanup. With an existing marker in the scratch
  directory, 0.6.13 removed the marker. The 0.6.14 example
  reports `AlreadyExists` and leaves it intact. A fresh run verified two
  history versions and zero chain breaks.
- [x] Tutorial 3 now orders two-digit ordinals numerically. The gate ran
  all 11 SQLite queries and failed with lexical order, an unrelated SQL
  error and each missing history trigger. PostgreSQL 19 returned all ten
  synthetic given names in order with the array subscript query.
- [x] Confirmed F-103 in all six hosted live jobs and updated the
  [matrix](spec/databases/conformance-matrix.md#hosted-ci).
- [x] Cross-port conformance gate, Oracle `U6`/`U8` source confirmation, and
  6-port live parity (`P6.2g`, `M3.12`, `X15.6`, `X15.10`, `X15.11`, `T11.8`):
  - Added [`scripts/check-cross-port-conformance.sh`](scripts/check-cross-port-conformance.sh)
    and wired it into `.github/workflows/gates.yml` (`X15.3`–`X15.5`, `X15.10`,
    `X15.11`, `X15.12`): shreds 158 R3/R4/R5 resources across all six map crates,
    strips and checks 5,154 `U1`–`U5` adjunct cells, verifies identical logical
    rows and cross-port reconstruction (`T11.10` mutation-verified).
  - Implemented `U6` source confirmation (`confirm_source_eq` via
    `DBMS_LOB.COMPARE`, splitting `>3,000`-byte strings across `TO_CLOB(:n)`
    chunks) on every Oracle `_h` digest equality predicate (`oracle_search.rs`),
    live-verified against Oracle Free 23 (`23/23` `search::` + `integrity::`
    tests passed, 0 failed) and mutation-verified (`T11.10`/`U8`: bypassing
    `confirm_source_eq` leaked `"bob"` on `family:exact`).
  - Added and live-verified `P6.2g` (`escaped_separators_are_literal` across pg,
    mysql, mariadb, mssql, oracle alongside sqlite), `M3.12`
    (`primitive_extensions_and_null_padded_arrays_survive_a_round_trip` on
    mysql, mariadb, mssql alongside pg, sqlite, oracle), and `X15.11` + `T11.8`
    external foreign chain verification and single-column per-algorithm tamper
    isolation across all six stores (`sqlite` 35 lib + 1 integration; pg 4/4;
    mysql 3/3 on MySQL 8.4; mariadb 3/3 on MariaDB 11.4; mssql 3/3 on Azure SQL
    Edge `FHIR_MSSQL_PORT=21433`; oracle 23/23 on Oracle Free 23).
  - Updated [`fhir-sqlite/spec/14-sqlite-dialect.md`](fhir-sqlite/spec/14-sqlite-dialect.md),
    [`fhir-mysql/spec/14-mysql-dialect.md`](fhir-mysql/spec/14-mysql-dialect.md), and
    [`fhir-mariadb/spec/14-mariadb-dialect.md`](fhir-mariadb/spec/14-mariadb-dialect.md)
    to satisfy all 12 `X15.6` checklist items and match `ddl.rs`, plus added
    `FHIR_MSSQL_PORT` configurability to [`fhir-mssql/scripts/db.sh`](fhir-mssql/scripts/db.sh).
- [x] [F-177](spec/databases/audit.md#f-177). Tested 255 and 256/258 bytes,
  negative ordinals and multi-digit indices (`gen/tests/main/ords_bound.rs`
  across all six ports, mutation-checked). Enforced `ddl::ORDS_MAX_BYTES = Some(255)`
  before SQL on MySQL, MariaDB (`M14.11`), SQL Server (`M14.14`) and Oracle
  (`M14.14`), verified offline in store pre-SQL unit tests; SQLite (`TEXT`) and
  PostgreSQL (`smallint[]`) keep `None` and SQLite round-tripped 255/256/300
  bytes live. All five server store suites and `--example quickstart` passed
  against local containers on 2026-12-15 (0 failed, 0 ignored): PostgreSQL 19
  (83, plus gen 14/14), MySQL 8.4 (86), MariaDB 11.4 (84), Azure SQL Edge on
  arm64 (70; SQL Server 2022 runs in hosted CI), and Oracle Free 23 (74).

## Remaining work, written when the session stopped — 2026-12-14

The session stopped at the owner's request after the 2026-12-13 release
(`e47fe68`, pushed to GitHub, GitLab and codefloe). The tree was clean at that point.
The entries below include follow-up checks from 2026-12-15.

**Release follow-up**

1. [x] Checked 2026-12-15. All 11 jobs in [repository gates
   49176788932](https://github.com/fhir-rust/fhir-rust/actions/runs/49176788932)
   passed on `e47fe68`. All nine workflows on `404a4ce` also passed.
2. [x] Published [GitHub releases](https://github.com/fhir-rust/fhir-rust/releases)
   on 2026-12-15 for the seven signed tags (`fhir-sqlite-v0.6.13`,
   `fhir-postgresql-v0.6.11`, `fhir-mysql-v0.6.11`, `fhir-mariadb-v0.6.11`,
   `fhir-mssql-v0.6.12`, `fhir-oracle-v0.6.10`, `fhir-axum-v0.4.4`).
3. [x] Ran tutorial 1 twice on 2026-12-15 with the crates.io map and store
   at 0.6.13. Cargo initially selected 0.6.12 under the local age policy.
   With the override scoped to the scratch crate, the fresh 0.6.13 run
   installed 9,645 statements, the second installed zero, and history
   reached v4. All three inspection queries matched the page.
4. [x] [Deployed the site](https://github.com/fhir-rust/fhir-rust.github.io/actions/runs/49434389722)
   on 2026-12-15. The exported tree at `81e7f25` matches the subtree at
   `060fa80`. Verified the live home page, conformance matrix, audit
   register, numeric sort in tutorial 3 and HTTP server in tutorial 7.
5. [x] Ran all six release store suites locally on 2026-12-15. The 109
   unit and 495 integration tests passed, including L15a on each engine.
   Integration counts were SQLite (104), PostgreSQL 19 (82), MySQL 8.4 (85),
   MariaDB 11.4 (83), Azure SQL Edge (68) and Oracle Free 23 (73). MySQL and
   MariaDB each ignored one `cell_text` doctest. The updated `mssql_store`
   module also passed all 16 tests on Edge, including the new F-166 case.
   [SQL Server 2022](https://github.com/fhir-rust/fhir-rust/actions/runs/49432704404/job/152161634479)
   subsequently passed all 69 integration tests, including that case.

**Needs the owner**

6. ~~**Codeberg:** the `origin` push URL for Codeberg fails~~ — **closed
   2026-12-23** (owner decision): replaced by codefloe.com.
7. ~~**F-176**~~ — **closed 2026-12-16** (owner decision): `M3.7` and `M3.7a` amended (`V9.4a`/`V9.4b` kept as documented scope limits).
8. ~~Open owner decisions~~ — **resolved 2026-12-16**: F-160 (`model:R2.2a` + `fhir/` `T50b`), F-167 (`M3.8`), F-168 (`P6.5`), F-169 (`PR12.6`), F-174 (`fhir-axum` `0.4.5`, `SV2.3a`), F-175 (`M3.6a`, `M14.11`/`M14.14`/`M14.15`), F-176 (`M3.7`), `H5.4e`/`SV2.5a` deleted ids under `expected_version = 0`, `X15.9` annex ratification, plus Oracle `U7` `<col>_idx`, MSSQL `_h`/`_idx` + `P6.4a` upgrade reconciliation, `Uri :below`, and 4-port `M3.16c`/`M3.16d` (`chain_witness`/`emit_checkpoint`/`resign_history`). See `spec/databases/audit.md` and `spec/databases/conformance-matrix.md`.
9. [x] Verified the first hosted run of all three gates below.

## Tutorials 2 to 5 run as written — 2026-12-10, third session

Local, uncommitted, unpushed. Each page was run against a `fhir-sqlite` 0.6.12
store built from crates.io; each now ends with a "What was run" section saying
what was and was not. No other engine was used.

### Remaining work, written when the session stopped (2026-12-11 07:01 UTC)

The loop was set to run until 06:30 UTC. Work stopped at about 02:23, when a
usage limit was reached, and resumed at 07:01 only to write this list. All of its work is in
the working tree, **not committed, pushed or published** (96 files). The
items below are what is left, in the order to take them; each is detailed in
the entries that follow.

**Needs the owner first**

1. [x] The relative-link, tutorial program and HTTP tutorial steps all
   passed on `b3cb785` in [run 48754099904](https://github.com/fhir-rust/fhir-rust/actions/runs/48754099904).
2. ~~**Publish six unreleased bumps**~~ — **done 2026-12-13**: 19 crates
   published from a clean worktree at `b0195fc`, in dependency order, none
   failed; seven signed tags (`fhir-sqlite-v0.6.13`, `fhir-postgresql-v0.6.11`,
   `fhir-mysql-v0.6.11`, `fhir-mariadb-v0.6.11`, `fhir-mssql-v0.6.12`,
   `fhir-oracle-v0.6.10`, `fhir-axum-v0.4.4`) on GitHub, GitLab and codefloe;
   `check-published-match` 34 matched, 0 mismatched (run with
   `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`: this machine's two-day
   publish-age rule otherwise fails the fetch). Not done: GitHub Releases for
   the tags; a run of tutorial 1 against the new crates.io versions; the site
   is synced in the tree, not deployed; Codeberg has no repository.
   Originally: publish by `agents/release.md` §§1–4, after the
   hosted run is green: `fhir-sqlite` 0.6.13 (F-170, F-171, the quiet
   `installed_checksum`, the quickstart example), and `fhir-postgresql`,
   `fhir-mysql`, `fhir-mariadb` 0.6.11, `fhir-mssql` 0.6.12, `fhir-oracle`
   0.6.10 (`P6.3c`, README wording), and `fhir-axum` 0.4.4 (F-173). All seven
   now also carry F-173 and F-172 (2026-12-13), which leaves no open High
   finding for `agents/release.md` §4.6.
   **Release decision, 2026-12-13** (agent, under the 2026-09-02 delegation
   and the owner's approval of this release): §§1–4 pass at `404a4ce`.
   §1: `check-published-match` 15 matched, 0 mismatched, the rest not yet
   published; `regen-assets --check` current in all six; `check-doc-examples`
   33 of 33; `check-tutorial-runs` and `check-tutorial-server` OK;
   `cargo package --list` in a clean worktree before each publish. §2: fmt and
   clippy clean in all seven workspaces; all nine hosted workflows green at
   `404a4ce`, which run each port's live suite against its own engine. §3:
   `cargo deny check` ok in all seven; `cargo audit` reports no
   vulnerabilities, only the two warnings already on the allow lists
   (RUSTSEC-2024-0436 in oracle, RUSTSEC-2026-0543 in fhir-axum). §4: each
   changelog entry describes its own port; the matrix rows for `M3.7`,
   `M3.7a`/`V9.4` and `db:R4.6` updated; no open High finding (F-176, what
   the check does not cover, is Medium); no open P- blocker.
3. **Owner decisions on open findings** — each changes behaviour that clients
   or stored data rely on today, so none was made in this session:
   - ~~**F-173** (High)~~: decided and fixed 2026-12-12 (`db:R4.6a`): the
     shared shredder refuses a bad id on every write; stored rows stay
     readable and deletable. `fhir-axum` 0.4.4 answers `422`.
   - ~~**F-172** (High)~~: decided and fixed 2026-12-13 (`V9.4a`, `M3.7a`):
     the shredder refuses a code outside an enumerable required value set;
     stored rows are not re-checked. `fhir-axum` 0.4.4 answers `422`.
   - **F-176** (Medium): what that check does not cover. The `M3.7` `CHECK`
     (a schema migration, like F-167's), and R5's terminology.hl7.org
     bindings (`Condition.clinicalStatus`), which need that package as a
     generator input.
   - **F-169** (Medium): build `PR12.6`'s `async`/`off` modes and counters,
     or reduce the requirement to what exists.
   - **F-174** (Low): `406`/`415`/`400` for content negotiation in
     `fhir-axum`, or state that it is lenient.
   - **F-167**, **F-168** (Low): the `M3.8` `CHECK`, and `P6.5` against
     `SV2.13`.
   - **A deleted id under `expected_version = 0`**, and so under a
     conditional create: PostgreSQL writes a new version, SQLite refuses.
     Pick one; then `H5.4e` can say it and one port changes.
   - **F-175** (Low), **`fhir/` T50**: the SQLite decimal sort columns, and
     typing or checking `Resource.id` in the model.

**Can proceed without a decision**

4. ~~`P6.3c` in the five other ports~~ — done 2026-12-11 (offline unit test
   each, mutation-checked; then fmt, pedantic clippy and every lib test clean
   in all five: 71, 97, 97, 92, 98 passed; shared core identical).
5. ~~`fhir-postgresql`: a test for the deleted-id case of `H5.4e`~~ — run
   live 2026-12-11: PostgreSQL writes over a deleted id and answers
   `Created`. The "deleted id" clause of `H5.4e` was my own wording and had
   decided the open `expected_version = 0` question; it is withdrawn. The
   decision is now item 3's sixth bullet.
6. ~~Crate READMEs saying "check constraints"~~ — done 2026-12-11, all
   eighteen, in the same unreleased bumps.
7. ~~Whether `M14.11` covers `v_num`~~ — answered: it does not, as written,
   and `M14.11` is unmet for every column. Filed as **F-175** (Low, open).
8. ~~Raise the model-side half of F-173 in `fhir/`~~ — done: `fhir/tasks.md`
   **T50** (open, owner decision: retype `id` in a major version, or a
   non-breaking check in the derive).
9. ~~Runnable examples for the five server ports (each skips without a DSN).~~ — done
   2026-12-15: `examples/quickstart.rs` added to all five server stores
   (`#![forbid(unsafe_code)]`, explicit skip message when DSN/credentials unset;
   skip paths run offline, live server execution unrun on this host).
10. ~~Execute the typed-model recipe in `doc/examples.md`~~ — done
    2026-12-11: `check-tutorial-runs.sh` now runs both blocks against a fresh
    store and compares the printed `validate()` issue. Passed locally; not
    mutation-checked (each full run takes about five minutes).
11. Probe over HTTP with the PostgreSQL backend mounted (concurrency,
    `$export`, slow clients were probed on SQLite only). *Partly, 2026-12-11:*
    `fhir-axum`'s `pg_backend` test (create, read, update, search, over
    HTTP) passed live against the port's own `scripts/db.sh` container with
    the unreleased `fhir-postgresql` 0.6.11 mounted. The concurrency,
    `$export` and slow-client probes are still SQLite-only.
12. [x] Added matrix rows for `O10.4` through `O10.4e` and `P6.2d`–`P6.2i`,
    plus `M3.12`–`M3.14`, `O10.2`, `PR12.4` and `X15.10` on 2026-12-15 (and
    updated `M3.4a` for **F-177** and SQLite `P6.2h` for the non-UTC `TZ`
    subprocess test).
13. ~~Measure `fhir-axum`'s start-up in a release build~~ — 2026-12-11: 1.59,
    1.35 and 1.36 s from launch to the first `/metadata` answer, SQLite
    backend, tutorial 1's database, this machine; binary 19.2 MB. The 45 s
    seen in debug was the unoptimized build, so tutorial 7's wait is a
    debug-build cost, not the server's.
14. Site: contrast, keyboard order and a screen-reader pass (the static
    checks found one skipped heading level, fixed).
15. Deploy the site (`make github-pages`) once the synced copies are
    committed; `check-site-sync.sh` fails until then, by design.

**What held, for the record:** tutorials 1, 3, 4, 5 and 7, the README program
and the new example run under gates; 2,146 relative links and anchors resolve;
22 awkward resources round-tripped equal; 47 searches matched FHIR® but for
one known case; three full-parallelism SQLite suite runs passed; over HTTP,
racing writes produced gapless versions and exactly one winner per
`If-Match` and per conditional create, `$export` and the 30 s request limit
behaved as specified; 227 `fhir-sqlite` and 128 `fhir-axum` tests passed
on the final tree.

- [x] **Tutorial 2**: named an `observation_value_quantity` table that does
      not exist (`valueQuantity` is flattened columns), and a `CHECK` no port
      generates (**F-167**, open).
- [x] **Tutorial 3**: `DATE '…'` literals are a syntax error on SQLite; and
      `v_num > 100` answered wrongly there (`v_num` is `TEXT`, so `'99' >
      '100'`). Both statements corrected and re-run.
- [x] **Tutorial 4**: "smi" does not match Smythe-Jones; `_count`, `_sort`,
      `_total` are arguments, not pairs; unsupported parameters are refused,
      not ignored with a warning (**F-168**, open: `P6.5` against `SV2.13`).
- [x] **Tutorial 5**: described `async`/`off` access-log modes and four
      counters that exist nowhere, and said every read appends an access
      record when no library read does (**F-169**, open, Medium); named a
      `chain-key-new` command and `init --upgrade` that no crate has.
- [x] **The 94.8% search-compilation figure** was still in eleven pages, two
      of them saying the shipped assets were not regenerated. Counted in all
      six bundled R5 maps: 1,823 of 1,972 (92.4%). Pages and the `P6.1`
      matrix note corrected.
- [x] Owner decisions (**resolved 2026-12-16**): **F-167** (`M3.8` amended),
      **F-168** (`P6.5` amended), **F-169** (`PR12.6` amended), plus
      **F-174**, **F-175**, **F-176**, **F-160** / `T50b`, `H5.4e`, and `X15.9`.
- [x] Checked SQLite `v_num` and documented the required `CAST` in
      tutorial 3. The scope of `M14.11` remains an owner decision
      ([F-175](spec/databases/audit.md#f-175)).
- [x] **New [tutorial 7](doc/tutorial-07-http-server.md)**: no page took a
      newcomer from nothing to a first HTTP request, and none said how to get
      a token. Written from a run against `fhir-axum` 0.4.3, then re-run as
      written from a fresh tutorial 1 database.
- [x] `fhir-axum` on SQLite left empty `<stem>-r3.sqlite` and
      `<stem>-r4.sqlite` files when it looked for versions that are not
      installed (seen in the run above). Fixed in the library, in the
      unreleased `fhir-sqlite` 0.6.13: `installed_checksum` answers
      `Ok(None)` without creating the file. Mutation-verified test.
- [x] Measured `fhir-axum` startup in release mode on 2026-12-11
      (item 13 above).
- [x] `fhir-sqlite` on Rust 1.98: `cargo test --workspace --locked` passed
      locally 2026-12-10 (store crate 35 unit + 101 integration, 0 failed).
      See 1.99.1 below.
- [x] **Tutorial 1 is an executed gate**: `scripts/check-tutorial-runs.sh`
      assembles the page's six blocks into the program it describes and runs
      it twice. Mutation-verified: with the `G2.5` guard disabled in
      `sqlite.rs` the script fails on the second run. Added to the
      documentation job of `gates.yml`. Passed in hosted run 48754099904.
- [x] `fhir-sqlite` on Rust 1.99.1: same result as 1.98 (35 + 101, 0 failed).
- [x] **The README quick start is in the same gate** and runs twice.
- [x] **`doc/examples.md` recipes run in sequence** against 0.6.12. Fixed in
      the page: the optimistic-concurrency recipe read `meta.versionId` from
      `get`, which does not carry one, and would panic (now `get_versioned`);
      `Ambiguous` is `Multiple`; the page said the monorepo has no server
      crate; the multi-version recipe did not say it needs features.
- [x] **F-170 (High): on SQLite a conditional create could replace another
      record and answer `Created`**, found by that run. Fixed in
      `fhir-sqlite` 0.6.13 (published 2026-12-13), new requirement
      `H5.4e`, mutation-verified test. PostgreSQL already refused.
      - [x] Published `fhir-sqlite` 0.6.13 and tagged on 2026-12-13.
            Local evidence on the final tree, 2026-12-11: fmt and clippy
            clean; `fhir-sqlite-store` 35 unit + 104 integration, 0 failed;
            `fhir-axum` full suite, 0 failed (PostgreSQL backend test
            ignored). Not run hosted.
- [x] **F-171 (Low): a negative `count` meant "no limit" on SQLite.** Found
      by probing SQLite with the cases PostgreSQL's `store_api` suite
      asserts. Fixed in the same unreleased 0.6.13; new requirement `P6.3c`.
      - [x] The other five ports refuse a negative value before any SQL, with
            a unit test in each (found done 2026-12-23).
      - [ ] The rest of that probe matched PostgreSQL's assertions: guarded
            writes, a failed transaction leaving no trace, status, `vread`
            of a deletion, unknown types. An empty id and an id containing
            `/` are accepted on write, which is the open owner decision on
            FHIR® id syntax.
      - [x] `fhir-postgresql` asserts the live-id refusal and the deleted-id
            recreation of `H5.4e` in
            `store_api::conditional_interactions_distinguish_none_one_and_many`.
            The deleted-id half asserted a refusal until 2026-12-31, against the
            decision of 2026-12-16; the store was right.
- [x] **Tutorial 6 read against the tree.** Seven "what skipping this looks
      like" boxes described defects in the present tense that are fixed
      (F-01, F-02, F-06, F-08, F-16); now past tense, with a note at the top.
      "Only `fhir-postgresql` has them today" was false: five ports have
      `redaction.rs`, four `concurrency.rs`.
- [x] **F-172 (High; fixed 2026-12-13, `V9.4a`): required value-set bindings are enforced
      nowhere**, and `PHI.md`, the trust-boundary page, the FAQ, the root
      README and four port READMEs and books said they were.
      `"gender": "banana"` is stored. Documents corrected; matrix `!` in all
      six columns.
      - [ ] **Owner decision:** build enforcement (generator carries the code
            lists, shredder checks, all assets regenerated, six ports) and
            decide what happens to data already stored.
      - [x] Verified zero source crate READMEs in `fhir-mysql`, `fhir-mariadb`,
            `fhir-mssql`, or `fhir-oracle` claim "check constraints" (already
            cleaned in earlier releases).
- [x] **F-173 (High; fixed 2026-12-12, `db:R4.6a`): `db:R4.6` id syntax was
      enforced by no port and not by `fhir-axum`.** `PUT /r5/Patient/a%2Fb` answers `201` (run
      against 0.4.3). Known since F-151 as a note; now a finding with a
      matrix row (`!`).
      - [ ] **Owner decision, now more pressing:** refuse such ids. The
            smallest step is `fhir-axum`'s `PUT` handler; the complete one is
            the shared shredder. Either refuses rewrites of rows stored under
            such ids today.
- [x] Swept the core specification for requirements with no matrix row: 120
      of 179 ids have none. Most are conventions or `[service]` items. Probed
      or read so far: `M3.7`/`V9.1` (F-172), `db:R4.6` (F-173), `M3.8`
      (F-167), `P6.5` (F-168), `PR12.6` (F-169), `M3.16e` (met:
      `ChainKey::generate_to_file` creates `0600` and refuses to overwrite).
      - Round trip probed on SQLite with 22 awkward resources (`M3.12`–
        `M3.14`, `M3.6`): primitive extensions with and without a value,
        null-padded primitive arrays, contained resources, nested
        extensions, the Identifier–Reference cycle three deep, decimals
        (`1.50`, `1.0E3`, 48 digits, `-0.0`), narrative, `meta`, a Bundle
        holding resources. Every accepted resource came back equal and the
        chain verified. Refused, naming the path: an empty array, an empty
        object, an integer past 32 bits. Accepted though FHIR® forbids it: an
        empty string (`"family": ""`).
      - Search probed on SQLite with 47 queries (`P6.2`–`P6.2i`): folded
        prefix, `:exact`, `:contains` with literal `%` and `_`, escaped
        comma and pipe, comma as OR, the four token forms, date prefixes
        over partial dates and Periods, reference forms (relative, bare,
        typed, absolute, `urn:uuid`), quantity with unit and exponent, a
        SQL-injection string. All matched FHIR®; `:not`, `:missing`, token
        `:text`, `ap`, `_has` and an untyped chain were refused by name, as
        the feature page says. Only the known empty-value case was wrong.
      - [ ] The rest of that list is unprobed. Worth a row each, in order:
            ~~`P6.7`~~ (row added: met by `fhir-axum`, which refuses past
            1,000 includes rather than truncating), `O10.2`
            (correlation id), `O10.4` family, `P6.2d`–`P6.2i`, `M3.12`–
            `M3.14`, `PR12.4`, `X15.10`.
- [x] `doc/trust-boundary.md` and `PHI.md` overstated three controls and
      carried two stale caveats. Now: disclosure logging is `log_access`,
      called by `fhir-axum` and otherwise by the caller (F-169); structural
      validation excepts bound codes and id syntax (F-172, F-173); Oracle
      transport is undecided (`M14.22`); the per-port caveats no longer say
      the tests exist only in PostgreSQL or that its chain is not portable.
- [x] `doc/choosing-an-engine.md`: mssql and oracle test counts were 41 and
      7; now the hosted figures of 2026-12-10 (68 and 73).
- [x] **New gate `scripts/check-doc-links.sh`** (wired into `gates.yml`):
      every relative link in Markdown names a file that exists. It found 8
      broken links, all to `fhir-loco/`, renamed 2026-12-06. Fixed, and the
      five non-PostgreSQL books no longer call the server `fhir-loco` or say
      it is built on Loco (23 mentions). Heading anchors are checked too (3 were
      broken: one in the SQL Server book, two in `plan.md` because this
      file's "second session" heading had been overwritten earlier in the
      session; restored). Mutation-checked. Not checked: URLs, the site's
      synced copies.
- [x] Site checked after a rebuild: 3,368 internal links in the 97 built
      pages resolve. A static accessibility pass (language, title, one `h1`,
      `main`, skip link, image text, table headers, named links and buttons,
      heading order) found one page that skipped a heading level,
      `spec/databases/03-storage-model.md`, now fixed. `404.html` is the
      client-rendered fallback and has none of these until it loads. Not
      checked: contrast, keyboard order, a screen reader.
- [x] **First runnable example in a database port** (`fhir/` already has
      its own under `fhir/examples/`):
      `fhir-sqlite/crates/fhir-sqlite-store/examples/quickstart.rs`
      (`cargo run -p fhir-sqlite-store --example quickstart`). Asserts each
      step; fmt and pedantic clippy clean; packaged with the crate (0.6.13,
      unreleased); linked from the root README, the port and crate READMEs
      and `doc/index.md`; run by `check-tutorial-runs.sh`.
      - [ ] The other five ports have no example. Theirs need
            a server, so each would skip without a DSN.
- [x] **The two families together.** No page showed a typed `fhir`
      resource going into a store. New recipe in `doc/examples.md`, compiled
      by `check-doc-examples.sh` (which now also depends on `fhir/`) and run
      by hand: typed round trip equal; decimals unchanged with
      `arbitrary_precision` unified in; the model's `validate()` reports the
      bound code the store accepts, which is the working mitigation for
      F-172 and is now linked from the FAQ and the trust boundary.
      - [ ] The model does not check the id syntax either: `Patient.id` is a
            plain string, so `a/b` validates (F-173, and a question for
            `fhir/`'s own register).
      - [ ] The recipe is compiled, not executed, in CI.
- [x] **`fhir-axum` probed with 45 awkward requests** (0.4.3, running).
      All answered as specified with an `OperationOutcome`, except three
      leniencies no `SV` requirement covers: XML asked for and JSON
      returned with `200`; a `text/plain` body accepted; a `PUT` body
      without an id accepted. **F-174** (Low, open), and a row in the
      feature page.
      - [ ] **Owner decision:** require `406`/`415`/`400` there, or say the
            server is lenient.
      - [x] Concurrency over HTTP, SQLite backend: 40 simultaneous `PUT`s
            to one id gave one `201`, 39 `200` and versions 1 to 40 with no
            gap; 20 with the same `If-Match` gave one `200` and 19 `412`;
            20 conditional creates on one identifier gave one `201`, 19
            `200` and one resource; 30 reads during 10 writes all `200`; no
            error in the server log; the chain verified afterwards.
      - [x] `$export` (`SV2.15`): refused without `Prefer: respond-async`;
            `202` with `Content-Location`; status `202` then `200` with a
            manifest; the NDJSON file held the 13 patients; status and file
            `401` without a token; unknown job `404`; `DELETE` `202` and
            both `404` afterwards; `_since` refused by name; the job
            directory is mode `0700`. All as specified.
      - [x] Slow clients (`SV4.2`): headers left unfinished and an idle
            connection were closed at 30 s; a body left unfinished got
            `408` at 30 s, as the production configuration states.
      - [ ] Not probed over HTTP: the PostgreSQL backend.
- [x] **Tree verified as it stands, 2026-12-11 02:21 UTC, local:**
      `fhir-sqlite` fmt, pedantic clippy, `cargo test --workspace --locked`
      (227 passed, 0 failed) and rustdoc with `-D warnings`; `fhir-axum` fmt,
      clippy and tests (128 passed, 0 failed, 2 ignored: the PostgreSQL
      backend); shared core identical in six ports. Not hosted.
- [x] FAQ: "four of six ports have no `upgrade`" was stale (F-15 closed).
- [x] Tutorial 3 is an executed test: `check-tutorial-runs.sh` runs its 11
      SQLite statements against the store tutorial 1 writes, checks the
      history rows and that the trigger refuses an `UPDATE`. Mutation-checked
      (restoring `DATE '…'` fails the gate).
- [x] Tutorials 4 and 5 are executed: the gate runs their six blocks in page
      order after tutorial 1's setup. It checks that they run, not what they
      print. Mutation-checked (a misspelt search parameter fails it).
- [x] Tutorial 7 is executed by a new gate, `scripts/check-tutorial-server.sh`
      (wired into `gates.yml`): the page's `mint.rs`, a started `fhir-axum`,
      the page's six `curl` commands, then the access log and the history
      row. Passed locally; not yet run hosted, where port 5150 and build time
      in the `doc-examples` job are the things to watch. Tutorials 2 and 6
      have no runnable blocks.
- [x] `O10.2` "every operation gets a correlation id": checked on the
      tutorial 7 database. Every history row and access-log row written
      through `fhir-axum` carries a server-generated UUID in `request_id`
      although the client sent no `X-Request-Id`; only rows written by the
      library directly are `NULL`. (An earlier note here said the server
      generated none. That was read from `auth.rs` alone and was wrong.)
## Improvement pass — 2026-12-10, second session

Prompt: improve the project for production use; the plan, tasks and spec; the
newcomer path; code quality. Evidence is local unless it says hosted. This
session's work was pushed and published on 2026-12-10 (`8a5099e`).

- [x] **Ran [tutorial 1](doc/tutorial-01-getting-started.md) as a newcomer
      would, against crates.io, twice.** It had not been run as written. Fixed
      in the page: the dependency lines pointed at a path in an ancestor
      project (`…/fhir-databases/…`) and are now crates.io versions; the page
      now says where the statements go (`#[tokio::main]`); history prints
      newest first, not oldest first as the sample output showed; the schema
      file is `clinic-r5.sqlite`, not `fhir-r5.sqlite`; the `sqlite3` output
      is shown as measured.
- [x] **F-166: `init` failed on its second call in five of six ports**
      (`G2.5`), found by the second run above. The matrix gave three of them
      `•`. Fixed in `fhir-sqlite` 0.6.12, `fhir-mysql` 0.6.10,
      `fhir-mariadb` 0.6.10, `fhir-mssql` 0.6.11, `fhir-oracle` 0.6.9.
      Live: SQLite (`sqlite_store` 41/41), MySQL 8.4 (`mysql_store` 16/16),
      MariaDB 11.4 (`mariadb_store` 15/15). See
      [F-166](spec/databases/audit.md#f-166).
      - [x] **SQL Server and Oracle** were compile-checked only at commit
            time. Both rewritten tests passed in the hosted live jobs on
            `32e46cc` (pushed 2026-12-10; `fhir-mssql`, `fhir-oracle`,
            `fhir-mysql`, `fhir-mariadb`, `fhir-axum`, gates and the security
            audit green). Codeberg refused the SSH key again and is behind.
      - [x] `fhir-mssql` failed-install report. Restored 2026-12-15
            using the existing `exec_raw` helper. The new test passed on
            Azure SQL Edge and detected a zero-based statement number.
            See [F-166](spec/databases/audit.md#f-166).
      - [x] **Publish the five ports**, so that the tutorial's second run works
            from crates.io. *Done 2026-12-10: 16 crates published from a clean
            worktree at `ac70aa4`, in dependency order, none failed;
            `check-published-match` 34 matched, 0 mismatched; six signed tags
            pushed (`fhir-sqlite-v0.6.12`, `fhir-mysql-v0.6.10`,
            `fhir-mariadb-v0.6.10`, `fhir-mssql-v0.6.11`, `fhir-oracle-v0.6.9`,
            `fhir-axum-v0.4.3`). Tutorial 1 then ran twice in one directory
            from crates.io 0.6.12 (`installed 9645 statements`, then
            `installed 0 statements`). No GitHub Releases were created for
            these tags, nor for the first 2026-12-10 release's. Codeberg is
            behind (SSH key refused).* *Release decision, 2026-12-10 (`agents/release.md`
            §§1–4 judged met by Claude under the 2026-09-02 delegation, at the
            owner's go-ahead for this release):* §1 `check-published-match`
            18 matched, 0 mismatched, 16 skipped as unpublished;
            `regen-assets --check` ok in the five ports; doc examples compile
            (31 blocks; hosted gates green). §2 fmt and clippy clean; hosted
            CI green on `7525826` for `fhir-sqlite`, `fhir-mssql`,
            `fhir-oracle`, `fhir-axum`, gates and the security audit, and on
            `32e46cc` for `fhir-mysql` and `fhir-mariadb`, each live job
            against its own engine. §3 `cargo deny` ok in the six workspaces;
            `cargo audit` only the allowed warnings (`paste` in
            `fhir-oracle`, `chrono` through `axum-test` in `fhir-axum`).
            §4 changelog entries are this port's own and dated; the matrix and
            F-166 state the evidence; no open High finding; no open `P-`
            blocker. Scope: `fhir-sqlite` 0.6.12, `fhir-mysql` 0.6.10,
            `fhir-mariadb` 0.6.10, `fhir-mssql` 0.6.11, `fhir-oracle` 0.6.9,
            `fhir-axum` 0.4.3 (16 crates). `fhir-postgresql`, `fhir-store`
            and `fhir` are unchanged and not republished.
- [x] **`fhir-axum` 0.4.3: `405`, `413`, the unrouted `404` and the
      cross-site `403` now carry an `OperationOutcome`** (`SV2.6`). They
      answered `application/problem+json`. Closes the "`405` and `413` have
      no `OperationOutcome`" item below, which had not been tried against a
      running router. `app::fhir_errors`; test
      `refusals_outside_the_handlers_carry_an_operation_outcome`, which fails
      with the layer removed (`T11.10`). Full suite, clippy and rustdoc clean
      on 1.100.1. A request timeout takes the same path and is not tested.
- [x] **A `fhir-sqlite` concurrency test could hang instead of fail.** The
      hosted "Store suite" step of `fhir-sqlite` CI on `32e46cc` ran for over
      an hour where it had taken 13 minutes, and the same command hung locally
      at `transact_bundles_are_atomic_across_handles_under_concurrent_get_all`
      (once in three runs; alone it passed four of four). Its read loop
      waited for two versions to be seen and a late reader saw one. Not
      caused by F-166: the test does not call `init` twice and the file was
      last changed in `35cab25`. Fixed in the test; see
      `fhir-sqlite/CHANGELOG.md` 0.6.12. The hosted logs of that step were
      not readable while it ran, so that it stopped at the same test is
      inferred, not seen.
- [x] **`fhir-sqlite` on Rust 1.98 and 1.99.1** (the ninth workspace).
      Done 2026-12-10, third session: `cargo test --workspace --locked
      --no-fail-fast` passed on both, store crate 35 unit + 101 integration,
      0 failed. Before that:
      `cargo check --workspace --all-targets --locked` passed on 1.98
      locally, and the hosted "Minimum supported Rust version" job passed on
      `32e46cc`. The local test run on 1.98 was stopped unfinished after 90
      minutes (load average about 50), so tests on the two old toolchains
      are still not recorded as passed.
- [x] **Run tutorials 2 to 5 as written** the same way (done, third session,
      above). Only tutorial 1 has
      been; its blocks compiled under `check-doc-examples.sh` throughout, and
      compiling did not find any of the five defects above.
- [x] **Make the tutorial a test** (done as `scripts/check-tutorial-runs.sh`,
      a gate, not an integration test, so that it reads the page itself). A `doc/` page that is executed, not only
      compiled, would have caught F-166 on the day `init` was written. Smallest
      form: one `fhir-sqlite-store` integration test that runs the tutorial's
      statements twice in one scratch directory.

## Antigravity handoff of 2026-12-09, integrated 2026-12-10

Uncommitted work in progress on `main` ahead of `b633f92` (`HEAD == origin/main` across all 4 mirrors; `github-pages/main` at `5c902e3`). **14 files in working tree** (`12` modified: `.github/workflows/fhir-ci.yml`, `.github/workflows/gates.yml`, `BENCHMARKS.md`, `fhir-mssql/tasks.md`, `fhir-oracle/tasks.md`, `fhir-sqlite/crates/fhir-sqlite-store/src/sqlite_search.rs`, `fhir-sqlite/crates/fhir-sqlite-store/tests/main.rs`, `fhir-sqlite/doc/benchmarks.md`, `fhir-sqlite/tasks.md`, `scripts/check-no-saturation.sh`, `spec/databases/audit.md`, `tasks.md`; `2` untracked: `fhir-sqlite/crates/fhir-sqlite-store/tests/main/bench.rs`, `scripts/test-check-no-saturation.sh`). All modified crate versions (`fhir-sqlite` `0.6.11`, etc.) are already bumped and untagged ahead of `a4027c9` (`O10.11`).

### Completed & verified in working tree

- [x] **F-165 (`fhir-sqlite-store`, `P6.4`, `M14.21`):** `fhir-sqlite/crates/fhir-sqlite-store/src/sqlite_search.rs` replaces PostgreSQL-inherited correlated `EXISTS (SELECT 1 …)` subqueries on child-table targets and single-hop chained references with `IN (SELECT …)` (`LIST SUBQUERY`, `MULTI-INDEX OR`, `CREATE BLOOM FILTER`) and adds `PointDate` + `year_floor_for` so **F-119** partial-precision `ge`/`gt` point-date bounds conjoin a sound year-floor bound on raw `_sort`, restoring two-sided index range scans while preserving **F-119** / **F-157** semantics (`11/11` `sqlite_search` unit tests and `12/12` `search_defects` integration tests passing; recorded in [`spec/databases/audit.md`](spec/databases/audit.md)).
- [x] **`fhir-sqlite` `EXPLAIN QUERY PLAN` gate & `10,000`-resource release benchmark (`M14.21`, `T11.5`, `T28`, `PM-72`):** `fhir-sqlite/crates/fhir-sqlite-store/tests/main/bench.rs` (wired in `tests/main.rs`) adds `explain_query_plan_uses_search_indexes_without_table_scans` (`10/10` canonical FHIR® R5 `build_search_sql` shapes with zero `SCAN` steps + `DROP INDEX` vacuity check; mutation-verified per `T11.10`) and `bench_full_r5_install_load_reads_and_jsonb_comparison` (`FHIR_SQLITE_BENCH=10000 --release --locked` measured on Apple M4 Max, `rustc 1.100.1`, bundled SQLite 3.54.1: full R5 install `6.174 s`, `drop_schema` `0.015 s`, `1,000` single `store.put` `4,533.1 res/s` / `0.18 ms` median / `0.26 ms` p95, `9,000` batched `store.transact` `21,636 res/s`, `500` `store.get` `474.3 µs` median / `573.5 µs` p95, `10,000`-row `verify_audit` `15.7 ms` [`636,563 rows/s`], and `29.0–70.0 µs` median normalized search vs `952.0–2,946.3 µs` native SQLite `jsonb()` [`22.5×–97.0×` speedup] with exact sorted ID-set parity; figures recorded in [`BENCHMARKS.md`](BENCHMARKS.md), `fhir-sqlite/doc/benchmarks.md`, `fhir-sqlite/tasks.md`, `fhir-oracle/tasks.md`, `fhir-mssql/tasks.md`, and `PM-72`).
- [x] **Full `RCA-ENF-5` checked-arithmetic gate:** `scripts/check-no-saturation.sh` strips comments/string literals and enforces both halves of `RCA-ENF-5` in production code (banning `(saturating|wrapping|overflowing)_*` and balanced-parenthesis unwrapped `checked_*(...).unwrap/expect/unwrap_unchecked/unwrap_or_default`), tested by `scripts/test-check-no-saturation.sh` (`7/7` cases passing) and wired into `.github/workflows/gates.yml`; `scripts/check-no-saturation.sh` passes repo-wide.
- [x] **Dynamic `fhir-ci.yml` MSRV alignment (`RV1.5`) & `Rust 1.98` / `1.99.1` verification (8 of 9 workspaces):** `.github/workflows/fhir-ci.yml` `msrv` job now reads `rust-version` dynamically from `fhir/Cargo.toml`, keys `Swatinem/rust-cache` on `msrv-${{ steps.msrv.outputs.version }}`, and passes `--locked` (single-release default features to stay under the 7 GB runner memory ceiling). Verified `RUSTUP_TOOLCHAIN=1.98` and `1.99.1` `--locked` checks + lib/unit tests passing across `fhir` (`fhir-core` `55/55`, `fhir` `202/202`), `fhir-store` (`--workspace`), `fhir-axum` (`50/50`), and `fhir-postgresql`, `fhir-mysql`, `fhir-mariadb`, `fhir-mssql`, `fhir-oracle` (`--workspace --all-targets` check + `fhir-<port>-map` lib tests).

### Integration, 2026-12-10

Committed with the owner's say-so. Done on integration: `F-165` and
`bench.rs` in `fhir-sqlite/CHANGELOG.md` under 0.6.11; two clippy errors in
`bench.rs` fixed (`manual_saturating_arithmetic`, `type_complexity`);
`fhir-sqlite` fmt, clippy `-D warnings` and `cargo doc -D warnings` clean; the full
`fhir-sqlite` workspace suite green on 1.100.1 with these changes in the tree,
and `bench::` re-run green after the clippy fixes; site synced.

Still open from the handoff:

- [x] `fhir-sqlite` on Rust 1.98 and 1.99.1 (`make ci-minimum-supported-rust-version`),
      the ninth workspace. Tests passed on both, 2026-12-10.
- [x] *(Done 2026-12-11: three runs of the store crate passed, 957 s, 1012 s
      and 396 s, 0 failed each, under heavy load; matrix cell is now `•`.)*
      Three consecutive full-parallelism `fhir-sqlite` runs (`T11.15`) before
      flipping it from `?` to `•` in the conformance matrix.
- [x] *(Done 2026-12-15: `search_defects::process_timezone_does_not_shift_date_search_or_sort_columns`
      passed under `TZ=Pacific/Kiritimati` and `TZ=Pacific/Niue` subprocesses;
      `P6.2h` matrix cell flipped to `•`.)*
      Optional: non-UTC process time-zone invariance subprocess test
      (`TZ=Pacific/Kiritimati`, `TZ=Pacific/Niue`) in `search_defects.rs`.

## Update pass — 2026-12-10

**Where work stopped (2026-12-10, end of session):** released and pushed; hosted
CI green at `b6a3545`/`e8d56c6`. Codeberg refused the SSH key late in the
session, so it may lag the other three mirrors until the next push (`git push
origin main` re-syncs it). Next, in order: `make ci-minimum-supported-rust-version`
(Rust 1.98/1.99, all nine workspaces), `make test-benchmarks`, `make
test-coverage`, the `fhir-sqlite` `T11.15` triple run, then the open items
below.

Run of the standing update prompt. Evidence is local unless it says hosted.

- [x] **External audits deleted from `docs/audits/`.** Both
      `docs/audits/codex/2026-12-07.md` and `docs/audits/codex/testing.md` had
      already been assessed and recorded (see "Review and plan — 2026-12-08"
      and "Next: where work stopped, 2026-12-07"); every finding is fixed, filed
      (**F-157**–**F-160**) or listed as open below. Deleted; they remain in git
      history (last at `b633f92`).
- [x] **PostgreSQL 19** (`M14.3`): CI (`fhir-postgresql-ci.yml`,
      `fhir-axum-ci.yml`), `scripts/db.sh`, Woodpecker and current-state docs
      moved from 18 to 19. Live suite 82/82 on PostgreSQL 19.0, twice (before
      and after `deadpool-postgres` 0.15). PostgreSQL 19 still defaults
      `ssl_groups` to `X25519:prime256v1` (checked), so the hybrid must still be
      configured. Historical records that name 18 (audit entries, benchmarks
      measured on 18.4/18.7) are left as measured.
- [x] **Dependencies:** all nine lockfiles refreshed under the 2-day publish-age
      cooldown (crates younger than that held at their current version; `serde`
      kept at 1.0.230, not downgraded to 1.0.228); `snomed` 0.59.0 in
      `fhir-axum`, `deadpool-postgres` 0.15 in `fhir-postgresql`;
      `actions/checkout` v7.0.1 and `actions/upload-artifact` v7.0.2 pinned by
      SHA in every workflow. This supersedes Dependabot PRs #156–#158 and
      #166–#176.
- [x] **`snomed` 0.59 regression fixed** in `fhir-axum`: `$expand` past the end
      was `500`, now `400` (`SV2.20`), caught by `tests/in_process.rs`.
- [x] **Post-quantum CI steps ran hosted:** "Offer only the post-quantum hybrid",
      "The store negotiates the post-quantum hybrid" and the PQC inventory gate
      were green at `b633f92`. (Closes the open item in the PQC section.)
- [x] **Licence:** already `CC-BY-SA-4.0` (in the `OR` expression) since
      2026-11-24; no `CC-BY-NC-SA-4.0` remains outside the changelog's record
      and HL7®'s own value sets. No `mimalloc`, `chrono` (only via
      `axum-test`, dev), `cron` or `tarpaulin` in use; `ring` only through
      `fhir-mssql`'s driver (tracked in the PQC section).
- [x] **Fold stateless `fhir-axum` integration suites into `tests/main.rs`.**
      Done 2026-12-20: folded `config.rs`, `terminology_identity.rs`, and
      `requests` (formerly `tests/mod.rs`) into `fhir-axum/tests/main.rs`. The
      eleven `OnceLock`-initializing binaries (`mount.rs` via `store::init`,
      and the ten `app::boot` binaries: `cli.rs`, `clinical_acceptance.rs`,
      `conditional_delete_and_paging.rs`, `export_restart.rs`, `in_process.rs`,
      `overload.rs`, `pg_backend.rs`, `purge_surface.rs`,
      `terminology_bench.rs`, `terminology_releases.rs`) intentionally remain
      separate because `STORES`, `VERIFIER`, and `TERMINOLOGY` are
      process-lifetime `OnceLock`s.
- [ ] **`fhir-mssql` live suite not re-run locally this pass**: port 11433 is
      held by an unrelated SSH tunnel on the development machine (so the suite
      dials the wrong server), and an Azure SQL Edge container on 11434 timed
      out in the login handshake at load average ~74. Changes to this port
      are lockfile-only; rely on the hosted SQL Server 2022 job.
- [x] **`docs/audits/codex/testing.md` §2.** The same test profile change in
      `fa796f28` cut the full official example corpus job from
      [64m 48s](https://github.com/fhir-rust/fhir-rust/actions/runs/51678864975)
      to [5m 39s](https://github.com/fhir-rust/fhir-rust/actions/runs/51686755049).
- [~] **`docs/audits/codex/testing.md` §4.** Removed disk cleanup from
      `fhir-security.yml`. It used 22m 43s of 29m 15s of aggregate runner
      time in [the baseline](https://github.com/fhir-rust/fhir-rust/actions/runs/52370821440).
      Check the next hosted run for all nine results and elapsed times.
- [x] **Release of 2026-12-10** (`agents/release.md` §§1–4 judged met by Claude under
      the 2026-09-02 delegation): hosted CI green on `e8d56c6`/`b6a3545` (every
      port's live job against its own engine, PostgreSQL on 19); §1 regen-assets
      `--check` ok in all six ports, `check-published-match` and doc-example gates
      green hosted; §2 fmt/clippy clean; §3 `cargo deny` ok in all nine workspaces,
      `cargo audit` only allowed warnings (`chrono` via `axum-test`, `paste`);
      §4 changelog entries present, no open High finding. Published from a clean
      worktree at `a13cbe5`: 28 crates, all in dependency order, none failed;
      16 signed tags pushed. `fhir-r1`/`r7`–`r10` 0.0.5 were already published
      and remain untagged (TG1.11 reports them).
- [x] **PR #142** (an outside contributor's 401-OperationOutcome change against
      the old `fhir-loco` path): the owner thanked maxfunke, and their commit was
      merged on 2026-12-25 without file changes, so that they are credited.
- [x] **Antigravity's 2026-12-09 handoff** (F-165, `bench.rs`, the
      `check-no-saturation.sh` extension): integrated 2026-12-10 at the owner's
      request; see the section above.

## `fhir-loco` became `fhir-axum` — 2026-12-06

- [x] Rename and move from Loco to Axum with `axa` 0.25 (cooldown overridden for
      `axa` only, owner's instruction).
- [x] **Publish `fhir-axum` 0.4.0:** done 2026-12-07.
- [x] **`fhir-loco` on crates.io stays as it is:** no yank, no new release
      (owner, 2026-12-07).
- [x] **`fhir-store`'s README, AGENTS.md, CLAUDE.md, deny.toml and doc comments
      still name `fhir-loco`,** as do comments in the SQLite and PostgreSQL
      stores. Updated alongside the bumped `fhir-store` `0.3.9`, `fhir-sqlite`
      `0.6.11`, and `fhir-postgresql` `0.6.10` versions (`O10.11`, 2026-12-08).
- [x] Re-measure `fhir-axum`'s line coverage (**2026-12-08**: **95.05 %** lines,
      4,061 total / 201 missed via `./bin/test-coverage fhir-axum` on Apple
      Silicon with `cargo-llvm-cov 0.9.2`, SQLite in-process + CLI suites;
      `pg_backend` ignored; `fhir-store` **96.29 %**; recorded in
      [`BENCHMARKS.md`](BENCHMARKS.md)).
- [x] Redeploy the website (the server pages moved): done 2026-12-07.

## Review and plan — 2026-12-08

Source review of the 2026-12-06/07 commits (`05b4228` through `f8902f0`), the
2026-12-07 Codex code and test-performance audits, the stopped work items below,
and the next backlog slice. **Rule `O10.11` applies to every code or doc edit
inside a crate root:** all 34 crates are published and tagged at `a4027c9`
(2026-12-07), and `fhir/CHANGELOG.md`,
`fhir-axum/{CHANGELOG.md,spec/**,tests/**,tasks.md}`, `fhir-store/**`, and
`crates/fhir-<port>-store/tests/**` are packaged inside published `.crate`
archives, so any crate whose packaged files change must bump its patch version
(`Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, and sibling path-dependency
versions) in the same change.

### 1. Issues found in recent agent commits (`a3104de`, `05b4228`)

- [x] **F-158 (`a3104de`, `fhir/fhir-core/src/xml.rs`, `model:R6.16`) left three
      namespace and attribute holes in the FHIR® XML reader:**
      - `element_name` (`xml.rs:432`) accepted `ResolveResult::Unbound` even
        when the root element was bound to `http://hl7.org/fhir`. Fixed
        2026-12-08 (`fhir-core` 3.3.10): tracks `require_ns` from root/embedded
        resource elements and admits `Unbound` only when unbound at root.
      - `read_children` allowed `<div xmlns="http://www.w3.org/1999/xhtml">`
        under any FHIR® element. Fixed 2026-12-08: allows XHTML only when
        `context == "xhtml"` or `(context == "Narrative" && child_name == "div")`,
        with `Narrative.div` and `Patient.text` added to `xml::tests::TABLE`.
      - `read_attrs` ignored unexpected/prefixed attributes on `!xhtml`
        elements, and the root check matched `!key.starts_with("xsi:")` by
        spelling. Fixed 2026-12-08 via `AttrScope::{Root, Element, Xhtml}` and
        `resolve_attribute` against `XSI_NS`.
- [x] **F-157 (`a3104de`,
      `fhir-mssql/crates/fhir-mssql-store/src/mssql_search.rs:556–582`) wraps
      non-`DATE` timestamp columns in redundant `CAST`s:**
      Fixed 2026-12-08 (`fhir-mssql` 0.6.10): checks
      `cols.iter().any(|c| c.name == *lo && c.ty == ColTy::Date)` and emits
      `CAST(... AS DATETIME2(6))` at most once for `Date` columns only
      (verified by unit test `point_date_cast_applies_only_to_date_columns_and_never_doubles`).
- [x] **`05b4228` (`fhir-loco` → `fhir-axum`) remaining packaged references:**
      Updated 2026-12-08 across `fhir-store` (0.3.9), `fhir-sqlite` (0.6.11,
      store + book), and `fhir-postgresql` (0.6.10, store + book); re-synced
      `fhir-rust.github.io`.

### 2. Verified root causes and plans for the 2026-12-07 stopped work

- [x] **`fhir-mysql CI` red "Install a client" step**
      (`.github/workflows/fhir-mysql-ci.yml:115–119`): guarded `apt-get install`
      with `if ! command -v mysql >/dev/null 2>&1; then … fi` (and similarly for
      `mariadb` in `.github/workflows/fhir-mariadb-ci.yml:115–119`). Not executed
      locally; awaits GitHub Actions runner verification.
- [x] **Audit findings 4 to 8 of
      `docs/audits/codex/2026-12-07.md` (deleted 2026-12-10; in git history) — all
      five addressed:**
      - [x] **Finding 4 (`fhir-axum/src/controllers/fhir.rs`, `SV2.5`,
            `SV2.5a`, also closes "If-Match accepts unbalanced quotes" below):**
            Fixed 2026-12-08 (`fhir-axum` 0.4.2): rejects multiple `If-Match`
            headers and requires exact weak ETag `W/"<ascii-digits>"`; tested
            on both `PUT` and `DELETE` (`400` `OperationOutcome`, version and
            `_history` unchanged).
      - [x] **Finding 5 (`fhir/fhir-core/src/client.rs`,
            `fhir/fhir-core/src/release.rs`, `model:R13.7b` in
            `fhir/spec/13-assurance.md`):** Fixed 2026-12-08 (`fhir-core`
            3.3.10 / `fhir` 4.2.10): added `Release::json_media_type()`, sends
            `Accept` on every request, and serializes JSON write bodies once so
            `Content-Type` is solely the FHIR® JSON media type (tested against
            mock HTTP in `tests/main/client_r5.rs` and DSTU2/R5 unit tests).
      - [x] **Finding 6 (`fhir/fhir-core/src/decimal.rs`, `model:R2.2a`):**
            Mitigated 2026-12-08 (`fhir-core` 3.3.10): added
            `Decimal::numeric_cmp`, documented `PartialOrd`/`PartialEq`
            caveat, and recorded [**F-160**](spec/databases/audit.md#f-160);
            breaking `PartialOrd`/`R2.2a` revision remains held for owner
            major-version decision.
      - [x] **Finding 7 (`fhir-axum/src/controllers/fhir.rs`, `SV2.2`, `SV2.3`,
            `SV2.6`, `SV2.7`):** Fixed 2026-12-08 (`fhir-axum` 0.4.2): extracts
            `vid` as `String`, runs `version_of` first, and returns `400`
            `application/fhir+json` `OperationOutcome` without echoing `vid`.
      - [x] **Finding 8 (`fhir-axum/src/controllers/fhir.rs`, `SV2.16`,
            `SV2.7`):** Fixed 2026-12-08 (`fhir-axum` 0.4.2): validates forward
            `_include` optional 3rd target-type segment against mapped resources
            and `TargetKind::Reference { types, .. }` without echoing `target`.
- [x] **MySQL (and MariaDB) `ERROR 1213` (`SQLSTATE 40001`) deadlock in
      `reshred_moved` and concurrent updates** (`0.6.9`): added bounded
      exponential-backoff retry (`MAX_DEADLOCK_RETRIES = 4`) across
      `insert_rows`, `write_shredded`, `put`, `delete`, and `reshred_moved` in
      both `mysql.rs` and `mariadb.rs`, verified by offline retry/classification
      unit tests (live MySQL/MariaDB server concurrency tests unrun locally).
- [x] **`cargo doc -p fhir-core --all-features` under `RUSTDOCFLAGS="-D warnings"`:**
      Fixed 2026-12-08 in `decimal.rs`, `xml.rs`, and `release.rs`.
- [x] **`fhir-oracle/scripts/db.sh test` `ORA-00955`:** Fixed 2026-12-08 by
      exporting `FHIR_ORACLE_REQUIRE_DB=1` and
      `RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}"` (`sh -n` checked; live
      Oracle engine unrun locally).
- [x] **Assessment of
      `docs/audits/codex/testing.md` (deleted 2026-12-10; in git history)**
      (committed 2026-12-08):
      - [x] **§1 (`roundtrip_types.rs`):** cached narrowed R5 `RelMap` (`Patient`,
            `Observation`) in `OnceLock` (7/7 `roundtrip_types` tests pass in
            19.4s).
      - [x] **§3 (fuzz build cache):** pointed `Swatinem/rust-cache` `workspaces`
            at `<family>/fuzz` across `fhir-ci.yml` (`fuzz`, `fuzz-releases`)
            and all six `fhir-<port>-ci.yml` workflows.
      - [x] **§5 (`fhir-ci.yml`):** removed duplicate `cargo test --doc` step
            on the `r5` matrix row.
      - **§2 and §4** remain deferred for hosted runner memory/disk telemetry.

### 3. Next backlog slice after WIP

- [x] **Implemented `SV4.2` in-flight load shedding in `fhir-axum` (`0.4.2`):**
      added `FHIR_AXUM_MAX_IN_FLIGHT` in `fhir-axum/src/config.rs` (default
      `512`, `>= 1`), `InFlightGate` / `shed_overload` RAII middleware and
      `router_with_max_in_flight` in `fhir-axum/src/app.rs` (`503`,
      `Retry-After: 1`, `OperationOutcome`, permit freed on completion or abort),
      and in-process verification in `fhir-axum/tests/overload.rs`. Note:
      socket/network overload and live DB suites (`postgresql`, `mysql`,
      `mariadb`, `mssql`, `oracle`) plus `check-published-match.sh` network
      diff were not executed in this offline sandbox.
- [x] **Specified & verified `SV3.12` (`PR12.5`) disclosure fail-closed/opt-out policy**
      (`FHIR_AXUM_DISCLOSURE_FAIL_OPEN`), `$export` OS-restart orphan cleanup
      (`tests/export_restart.rs`, `SV2.15a`), HTTP `purge` boundary (`tests/purge_surface.rs`,
      `M3.18`), clinical acceptance (`tests/clinical_acceptance.rs`), and CLI tests
      (`tests/cli.rs`) in `fhir-axum` (`0.4.2`).
- [x] **Machine-readable `/metadata` `searchParam` & `doc/fhir-feature-support.md`
      drift gate** (`SV2.8`–`SV2.10`, `SV2.13`, `SV2.22`, `U11a`), element-level
      `OperationOutcome.issue.expression` + specific `IssueType` codes (`SV2.6`,
      `V9.3`), and updated `SV2.18` `501` diagnostic wording in `fhir-axum`.
- [x] **Added [`doc/implementation-guides.md`](doc/implementation-guides.md)**
      (compiled by `check-doc-examples.sh` and executed end to end in
      `fhir-sqlite`'s `implementation_guides` tests), updated `agents/release.md`
      and `spec/publishing.md`, and made `bin/make-github-pages`
      subtree-merge-aware via `git commit-tree`.
- [x] **Hardened audit chains, transactions & redaction across persistence crates:**
      fixed retired-key signing in `fhir-store` (`0.3.9`, closes **F-162**);
      implemented `chain_witness` (`M3.16c`), `resign_history` (`M3.16d`),
      atomic `transact` / `transact_audited` (`BEGIN IMMEDIATE`, `M14.19a`, `T64c`),
      and single-snapshot `get_all` (`db:R4.5`, closes **F-163**) in
      `fhir-sqlite` (`0.6.11`, all mutation-verified under `T11.10`); added
      `H5.4` concurrency + `redaction.rs` (`T11.7`) in `fhir-oracle` (`0.6.8`);
      fixed `L15a` multilingual search/reconstruction (`closes F-103`),
      non-echoing error paths (`closes F-161`), and `RCA-ENF-7`
      `scripts/check-no-input-substitution.sh`.
- [x] **Lockfile hygiene (`2026-12-09`) & FerroTERM public-support/multi-release terminology tasks (`spec/lessons/ferrohealth/tasks.md` #1–#3):**
      updated `serde` to `1.0.230` (`1.0.229` yanked) and pinned
      `serde_json >= 1.0.157` across all nine workspaces; split the
      terminology row in `doc/fhir-feature-support.md`, added loaded/unloaded
      bidirectional drift checks in `fhir-axum` + CI path filter, added
      `fhir-axum/tests/terminology_releases.rs` (`10` R3/R4/R5 tests,
      mutation-verified), and fixed missing STU3 `ValueSet.expansion.identifier`
      (`SV2.20`, **F-164**).

## Next: where work stopped, 2026-12-07

Everything is released and pushed, and the website is deployed. In the order
suggested:

- [x] **`fhir-mysql CI` is red on `a4027c9`** before any test runs: the "Install a
      client" step fails because `apt-get install mysql-client` cannot configure
      the runner's `mysql-server` (`dpkg` error), twice in a row. Fixed
      2026-12-08 in `.github/workflows/fhir-mysql-ci.yml` (and
      `fhir-mariadb-ci.yml`) by checking `command -v` first (awaits CI run).
- [x] **Audit findings 4 to 8** of
      2026-12-07 (`docs/audits/codex/2026-12-07.md`, deleted 2026-12-10): all five addressed
      2026-12-08 (Findings 4, 5, 7, 8 fixed; Finding 6 mitigated via
      `Decimal::numeric_cmp` and filed as [**F-160**](spec/databases/audit.md#f-160)).
- [x] **MySQL: a write during an upgrade re-shred can fail with a deadlock**
      (`ERROR 1213`): fixed 2026-12-08 in `fhir-mysql` & `fhir-mariadb` `0.6.9`
      via bounded retry in `put`, `delete`, and `reshred_moved`.
- [x] `cargo doc -p fhir-core --all-features` fails under `-D warnings` on a
      redundant explicit link: fixed 2026-12-08 (`fhir-core` `3.3.10`).
- [x] `fhir-oracle/scripts/db.sh test` fails with `ORA-00955` unless
      `RUST_TEST_THREADS=1` is set: fixed 2026-12-08 in `fhir-oracle/scripts/db.sh`.
- [x] `docs/audits/codex/testing.md` — committed 2026-12-08 alongside §1/§3/§5
      fixes above.

## Released 2026-12-07: the `serde_json` fix, then three audit fixes

The published ports do not build with `serde_json` 1.0.155 or later: they call
`Number::from_string_unchecked`. Workaround for users:
`cargo update -p serde_json --precise 1.0.154`. All six ports now parse the
stored text instead. They pass their live suites with 1.0.154. With 1.0.156
(2026-12-07) every workspace builds, and the old code fails as reported.

- [x] **Publish the six map crates** (postgresql 0.6.8, mysql 0.6.7, mariadb
      0.6.7, sqlite 0.6.9, mssql 0.6.8, oracle 0.6.6): done 2026-12-07. A fresh
      resolution of a published store picks these up.
- [x] **Hosted CI** passed on `e539b4c`, and the website was deployed
      (`7385e60` on `fhir-rust.github.io`).
- [x] **Publish the six `-gen` and `-store` crates and `fhir-axum`:** done
      2026-12-07 with the publish-age override. Tagged at `b078075`;
      `check-published-match.sh` found 34 matched, 0 mismatched.
- [x] **RUSTSEC-2026-0649 and -0650:** every lockfile holds `serde_json` 1.0.157.
- [x] **Audit of 2026-12-07, the three high findings**
      (`docs/audits/codex/2026-12-07.md`, deleted 2026-12-10): all held; fixed as F-157,
      F-158 and F-159. Date searches were wrong on SQL Server too.
- [x] **Publish** the six ports, `fhir-core` 3.3.9, `fhir` 4.2.9 and
      `fhir-axum` 0.4.1 with those fixes: done 2026-12-07 with the publish-age
      override. Tagged at `a4027c9`; `check-published-match.sh` found 34 matched,
      0 mismatched.

## Outside review of 2026-12-03 (Codex): assessment, 2026-12-04

The review covered commit `b93c568`. Its file is deleted; this section and the
[audit register](spec/databases/audit.md#f-120-to-f-131) are the record.

**Assessment.** The findings that could be checked hold. Its six High findings
were fixed in `e924fff` (F-120 to F-125). Its five Medium findings are all still
present: F-127, F-129 and F-130 were reproduced on 2026-12-04, F-126 and F-128
confirmed by reading the code. The Period equality item it re-confirmed is still
open.

**Advice, in order.** F-130 first: it is small, and a release gate that passes on
a typing error undermines every release after it. Then F-127 and F-128, which
break a client doing what the documentation shows. Then F-126. F-129 last: it
is the largest, because element order has to come from the generator, in every
release. Decide the Period question in the spec before changing results.

- [x] **F-120 to F-125** (High): fixed 2026-12-04. The `fhir-loco` suite passed
      again that day; the six ports' live suites were not re-run.
- [x] **F-130: `check-published-match.sh` passed on an unknown name.** Fixed
      2026-12-04: an undeclared name and an unresolvable version fail; a version
      confirmed absent still passes. `scripts/test-check-published-match.sh`
      (stubbed `cargo` and `curl`, seven cases) failed three of them before the
      fix, and now runs in `gates.yml`. The hosted job has not run.
- [x] **F-127: typed client create omitted `resourceType`.** Fixed 2026-12-04:
      `create`, `create_conditional`, `update` and `update_if_match` add it and
      refuse a different one (model `R13.7a`). Two tests in
      `fhir/tests/main/client_r5.rs` failed before and pass. The example needed
      only a comment; it was not run (it writes to a public server).
- [x] **F-128: history `lastModified` was not a valid `_since`.** Fixed
      2026-12-04 in `fhir-loco` (`SV2.17`). The in-process suite failed before and
      passes after, feeding the value back as `_since`.
      - [ ] Run `pg_backend` against a live PostgreSQL; only the timestamp
            conversion is unit-tested for that backend.
- [x] **F-126: `/metadata` did not deserialize.** Fixed 2026-12-04: `date`,
      the R3 shape, and no empty `searchInclude`. Tested against the R3, R4 and
      R5 models (the `fhir` facade is now a `fhir-loco` dev-dependency), plus the
      live R5 response; three mutations each fail the test.
      - [ ] Validate the statements with the official FHIR® validator, which
            also checks invariants.
- [x] **F-129: XML element order:** fixed 2026-12-05 (model `R6.15`). The
      writer follows the order the typed model serializes. Order is compared with
      the definitions for every resource of the six releases.
      - [ ] Validate the XML with the official FHIR® validator or schema.
      - [ ] `fhir::xml::to_xml` (release-independent) leaves a resource inside
            `Bundle.entry` sorted by name. Decide whether to deprecate it.
      - [x] Bump done for this fix, committed and published in `fhir-r3`, `r4`,
            `r4b` 4.2.5+ and `r5`, `r6` 4.2.6+ (`4.2.9` released 2026-12-07).
- [ ] **Date `eq` against a Period is overlap**; FHIR® asks for containment.
      Decide and specify; keep a month-spanning fixture.
- [ ] **Not covered by the review:** live suites of the five server engines, the
      full release matrix, and an injected filesystem fault for export cleanup.

## Outside audit of 2026-11-30 (Antigravity): assessment, 2026-12-04

The audit covered commit `b882c8e` and listed A-01 to A-29, with sub-items. Its
file (`doc/audits/antigravity.md`) is deleted; git history has it, with its
seven remediation logs, up to the commit that removed it. This section is the
record of what remains.

**Assessment.** It was a substantial review, and its logs say most findings were
fixed the same week. Those fixes were verified offline only, with no live server
engine; the live runs of 2026-12-03 came later, but nothing here maps them to
each fix. On 2026-12-04 a sample of the fixes was checked in the code and found
present (among them A-01, A-02, A-04, A-06, A-07, A-11, A-19, A-21, A-26, A-27
and the bundled maps for A-12); the rest were not re-checked. The items below are still open.
Each was **confirmed by reading the code; none was reproduced**. No new F-ids
were filed: file one in the [audit register](spec/databases/audit.md) when an
item is reproduced.

**Advice, in order.** First the silent wrong answers: a failed database read
reported as "not found", and a `system|code` search that drops the restriction.
Both are small. Next, decide the chain format (A-03): the history MAC does not
cover who or why, and fixing it later costs a longer migration. Then mandatory
choices (A-23), which let the model call a prescription with no medication valid.
The server, port, model and supply-chain items follow.

### 1. Silent wrong answers

- [x] **Database errors read as absence (A-18):** filed and fixed as
      [F-132](spec/databases/audit.md#f-132), 2026-12-04.
      - [~] Give the Oracle sites without their own test one (re-shred lock,
            `drop_schema`, chunked metadata, `put`): offline unit tests
            (`found`, `read_meta_chunked_with`, `drop_schema_with`) added and
            passing in `oracle.rs`, plus live Oracle assertions added in
            `oracle_store.rs` (`put`, `read_meta_chunked`) and `upgrade.rs`
            (`a_failed_reshred_lock_stops_the_upgrade`) (2026-12-08; live Oracle
            23ai Free re-run pending).
- [x] **Quantity search drops `system`/`code` (A-18b):** filed and fixed as
      [F-133](spec/databases/audit.md#f-133), 2026-12-04 (`P6.2f`).
      - [x] Run `a_money_search_honours_its_system_and_code` live on the five
            server engines (2026-12-05, all pass).

### 2. Audit chain (A-03)

- [ ] **Specify a versioned preimage before changing code** (a `L12` migration).
      `chain::preimage` joins fields with an unescaped `|`, and leaves out the
      resource type, `actor_source`, `client`, `request_id` and `reason`, so
      those columns can be edited without breaking the chain.
      - [ ] Length-prefix every field; tell a null resource from an empty one.
      - [ ] Keep verifying existing rows under the old format.
      - [ ] Decide on a second HMAC (SHA3-256). The post-quantum inventory does
            not require one.

### 3. FHIR® model and client

- [x] **Mandatory `1..1` choices pass validation (A-23):** filed and fixed as
      [F-134](spec/databases/audit.md#f-134), 2026-12-05.
      - [ ] Decide whether `Deserialize` also refuses (a breaking change).
      - [x] Release `fhir-derive-macros` and the crates that use it.
- [x] **R2 XML does not round-trip a `Patient`:** a wrong report, closed
      2026-12-05. The reader is right; the test and the doc example gave R5's
      single-string `family` to R2, where it is a list, and failed before any
      XML. Both are corrected and CI now tests `fhir-r2` with `xml`.
- [x] **Client retry jitter and fallback (A-20):** filed and fixed as
      [F-135](spec/databases/audit.md#f-135), 2026-12-05.
- [~] **XML (A-22):** namespace resolution, XHTML `div`-only containment, and
      `xsi:*` attribute scope were fixed under **F-158** (`model:R6.16`,
      2026-12-08); `to_xml` still turns a serialization error into an empty
      document (not taken because making `to_xml` fallible changes its semver
      signature).
- [x] **`convert` and `resourceType` (A-24):** filed and fixed as
      [F-136](spec/databases/audit.md#f-136), 2026-12-05.
      - [x] The XML writer did too, and dropped data:
            [F-137](spec/databases/audit.md#f-137), 2026-12-05.
      - [x] Ports' shredder and reconstructor: no such inference (2026-12-05).
            Resource slots come from the schema and `resourceType` is special
            only at the root; R4 `ExampleScenario.instance` and R3
            `Claim.payee` round-trip on SQLite (new test).
- [x] **`fhir`'s `xml` and `client` features did not reach the release crates:**
      forwarded 2026-12-05; `tests/main/facade_features.rs` fails to compile
      without it, and CI checks every release.
      - [x] Release `fhir` so that users get it.

### 4. `fhir-loco`

- [x] **Errors echo submitted values (A-08c, `SV2.7`):** filed and fixed as
      [F-138](spec/databases/audit.md#f-138), 2026-12-05.
      - [x] Review the messages the stores and the shredder build, which pass
            through to the response (`SV2.7`, `T11.7`): reviewed and fixed
            2026-12-08 across all six ports' stores and shared-core `shred.rs`,
            plus `serde_json` error formatting in `fhir-axum` (see
            [**F-138**](spec/databases/audit.md#f-138) and
            [**F-161**](spec/databases/audit.md#f-161)).
- [x] **Instance `_history` ignores query parameters (A-08c):** filed and fixed
      as [F-139](spec/databases/audit.md#f-139), 2026-12-05.
      - [ ] Decide on a page limit without `_count`. It needs a continuation
            link, and a store read that does not load every version.
- [x] **`meta.versionId` is not stamped** on search, history or `$export`
      results (A-08c): filed and fixed as
      [F-140](spec/databases/audit.md#f-140), 2026-12-05.
- [x] **`$export` reads each whole file into memory, and nothing bounds
      concurrent jobs (A-07):** filed and fixed as
      [F-141](spec/databases/audit.md#f-141), 2026-12-05.
- [x] **Nothing bounds concurrent requests (A-07, `SV4.2`).** Fixed 2026-12-08
      in `fhir-axum` `0.4.2` (`FHIR_AXUM_MAX_IN_FLIGHT` + `InFlightGate` RAII
      shedding middleware).
- [ ] **No rate limit on refused requests (A-08b):** each `401` writes an
      access-log row.
- [ ] Smaller, each a decision:
      - [x] `405` and `413` have no `OperationOutcome`. Fixed 2026-12-10 in
            `fhir-axum` 0.4.3 (`SV2.6`), with the unrouted `404` and the
            cross-site `403`, which had the same defect.
      - [x] `If-Match` accepts unbalanced quotes (fixed 2026-12-08 in `fhir-axum`
            `0.4.2`, Finding 4).
      - [ ] `$export` kick-off and status write no access record (file fetches
            do).
      - [ ] Token `iat`/`nbf` clock-skew leeway (library behaviour not checked).
      - [ ] Unauthenticated `/api` still returns the application name (A-05).

### 5. Database ports

- [x] **SQL Server has no guard on the 2,100-parameter limit (A-16):** filed and
      fixed as [F-142](spec/databases/audit.md#f-142), 2026-12-05.
      - [x] Probe the other five ports' bind limits the same way: fixed as
            [F-147](spec/databases/audit.md#f-147), 2026-12-05.
      - [ ] **Oracle is slow on long value lists** (observed, not profiled):
            time single searches, then decide whether to cap below 65,535.
- [ ] **SQL Server transport policy (A-16, `O10.7`):** the port does not refuse
      `Encrypt=false` or `TrustServerCertificate=true` without an override.
      Decide whether the library or the service owns that refusal.
- [x] **`search_page` counts and pages in separate snapshots (A-18):** also on
      Oracle and SQLite. Filed and fixed as
      [F-143](spec/databases/audit.md#f-143), 2026-12-05.
      - [x] SQL Server: an abandoned read left `SNAPSHOT` isolation on the
            pooled connection ([F-146](spec/databases/audit.md#f-146),
            2026-12-05).
- [x] **MySQL and MariaDB `ColTy::Text` is `TEXT`, limited to 64 KiB (A-10):**
      fixed as [F-224](spec/databases/audit.md#f-224) (`M14.41`, `0.7.3` of
      `fhir-mysql` and `fhir-mariadb`): columns widened to `LONGTEXT` with
      live-verified `upgrade` table rebuilds.
- [x] **Read-before-lock in `reshred_moved` (A-18):** confirmed, filed and fixed
      as [F-144](spec/databases/audit.md#f-144), 2026-12-05.
- [x] **High: a write during a re-shred can be lost:** fixed, all six ports,
      [F-145](spec/databases/audit.md#f-145), 2026-12-05.
      - [ ] **By reading, not reproduced:** a writer still on the old map can
            write a moved column between the empty-source check and the drop.

### 6. CI, supply chain and documents

- [x] **Pin GitHub Actions to commit SHAs (A-28)** and verify the Oracle
      Instant Client download against a checksum: done 2026-12-05. 227 `uses:`
      pinned; Instant Client 23.26.4 by versioned URL and Oracle's published
      SHA-256. Not run on a hosted runner.
      - [x] Add a gate that refuses an unpinned `uses:`:
            `scripts/check-actions-pinned.sh`, in `gates.yml`, 2026-12-05.
- [x] **Delete or move `fhir/.github/workflows/release.yml`**, which GitHub never
      runs (A-28). Deleted the inert `0.14.1` workflow and migrated
      `[workspace.metadata.dist]` to root `dist-workspace.toml` and SHA-pinned
      `.github/workflows/release.yml` (`cargo-dist` `0.33.1`) covering both
      `fhir-cli` and `fhir-axum` (bumped `fhir` `5.2.0` → `5.2.1`,
      `fhir-cli` `0.3.0` → `0.3.1`, and `fhir-axum` `0.7.1` → `0.7.2` per
      `O10.11`). Added `bin/cargo-dist-apt` (`make dist-apt`,
      `[package.metadata.deb]`, `scripts/test-cargo-dist-apt.sh` in
      `gates.yml`). Verified with `cargo dist plan`,
      `cargo dist plan --tag=fhir-cli-v0.3.1`, and
      `cargo dist plan --tag=fhir-axum-v0.7.2`; hosted execution pending push.
- [ ] **Configure the lints and CI searches of `RCA-ENF-1`, `-5` and `-7`
      (A-28);** no workspace has `[workspace.lints]`. Measured 2026-12-05:
      - `RCA-ENF-4` is met: all nine workspaces set `overflow-checks`.
      - The `RCA-ENF-1` lints give 87 warnings in `fhir-store`, 177 in
        `fhir-sqlite` and 82 in `fhir-loco` (others not measured), so they
        cannot be set to `deny` yet; adopt by module (`RCA-ENF-3`).
      - [x] `RCA-ENF-5`: the three saturating calls are rewritten with
        `checked_*`, and `scripts/check-no-saturation.sh` +
        `scripts/test-check-no-saturation.sh` now enforce both halves in
        `gates.yml` (saturating/wrapping/overflowing and balanced-parenthesis
        unwrapped `checked_*` calls, updated 2026-12-09).
      - [x] `RCA-ENF-7`: hardened `pg_config`, `SslPolicy::from_env`, and
            `root_store` in `fhir-postgresql` (`RCA-IN-3`/`RCA-IN-4`, `M14.18a`),
            annotated genuine absent-only defaults, and gated CI via
            `scripts/check-no-input-substitution.sh` in `gates.yml`
            (2026-12-08).
- [x] **`fhir-loco` declares `tracing-subscriber` and never names it** (A-28):
      kept, and now commented, 2026-12-05. Removing it drops `tracing-log`,
      so dependencies' `log` records would no longer reach the server's logs.
- [x] **Refresh the conformance matrix (A-29):** done 2026-12-05 from the
      hosted logs at `e924fff`: `O10.12` is met on all six, current counts are
      under "Hosted CI", and `M14.31` records the SQL Server 2022 run.
- [x] **Ratify or revise the six dialect annexes (A-29, `X15.9`);** all six
      `fhir-<engine>/spec/14-<engine>-dialect.md` annexes ratified 2026-12-16
      against live-verified engine behavior.

Already listed elsewhere in this file: escaped `\|` (A-18b), the publish-match
gate (F-130), release tags and the website's divergence (A-29).

## Post-quantum cryptography — 2026-12-04

Inventory and status:
[`doc/post-quantum-cryptography.md`](doc/post-quantum-cryptography.md).

- [x] **TLS clients prefer `X25519MLKEM768`** (`O10.7a`): REST client and
      PostgreSQL, MySQL, MariaDB stores on aws-lc-rs; unit test in each.
      PostgreSQL measured against a server offering only the hybrid.
- [x] **`ring` banned** by `deny.toml` everywhere but `fhir-mssql`; inventory
      gate `scripts/check-crypto-inventory.sh` in `gates.yml`.
- [x] **Run the new CI steps once** (hybrid-only PostgreSQL, inventory gate):
      both green on hosted runners at `b633f92` (2026-12-10).
- [x] **Release the changed crates:** done 2026-12-06. All published, tagged and
      signed at `a1c5509`; `check-published-match.sh` says 34 matched. The
      owner approved `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow` (with
      `--locked`) for this release. `cargo deny` and `cargo audit` were run
      **after** publishing, not before as `agents/release.md` §3 requires. They
      found one thing: the yanked `pretty-hex` 0.4.3 in `fhir-mssql`'s lockfile,
      moved back to 0.4.2. A user's own resolution never picks a yanked crate.
- [ ] **Check the other platforms build `aws-lc-sys`:** Windows, musl and
      cross builds were not tried.
- [ ] **`mssql`: fall back to aws-lc-rs and stop enabling `ring`.** Done in the
      driver 2026-12-06 (`a8a0647` on `release/4.0`, pushed to all four remotes,
      tests and clippy green). Left: the owner releases the driver (3.0.1 or
      4.0; the driver working tree also holds uncommitted changes of the
      owner's to `Cargo.toml`, `rustls_tls_stream.rs`, `tls_local.rs` and its
      changelog, not touched), then upgrade `fhir-mssql`, drop its `ring`
      exception from `deny.toml` (`M14.40`), and measure an `Encrypt=strict`
      handshake.
- [x] **MySQL 8.4 and MariaDB 11.4 links stay classical** as measured;
      documented in `fhir-mysql/README.md` and `fhir-mariadb/README.md` to
      deployers (`doc/post-quantum-cryptography.md`, 2026-12-08); re-check
      with each server image.
- [x] **Document `ssl_groups`** in the PostgreSQL port's production guidance:
      documented in `fhir-postgresql/README.md` and
      `fhir-postgresql/book/src/operations.md` (2026-12-08).
- [x] **`fhir-loco` deployment guide:** documented in `fhir-axum/README.md`
      (2026-12-08) that the fronting TLS-terminating proxy and any backend TLS
      hop must offer hybrid `X25519MLKEM768`.
- [ ] **Measure the REST client** against a FHIR server.
- [ ] **Row MAC does not name its algorithm** (spec rule 6); decide the format
      before any second algorithm.
- [ ] **PASETO v4.public stays Ed25519** until there is a post-quantum token
      standard; review yearly.
- [ ] **Owner:** name who reviews this, and which dates apply.

## Coverage and search correctness — 2026-12-03

- [x] **Every workspace at or above 95 % lines** (cargo-llvm-cov, live
      engines); figures in [BENCHMARKS.md](BENCHMARKS.md#measured--line-coverage).
- [x] **Fix what the new tests found** — F-112 to F-118 in the
      [audit register](spec/databases/audit.md#f-112-to-f-119).
Where the 2026-12-04 session stopped: ten releases published and tagged, 34 of
34 crates matching, `main` pushed. Left to do:

- [x] **Publish the website:** done 2026-12-06 by a merge commit on
      `fhir-rust.github.io` (`70e4701`), no force-push. The Pages run passed.
- [x] **`make github-pages` will be rejected next time,** because `70e4701` is
      not in the subtree's history. *Fixed 2026-12-08: `bin/make-github-pages`
      now fetches `github-pages/main` first, skips when up to date,
      fast-forwards when linear, and otherwise creates a merge commit via
      `git commit-tree` with tree of `git subtree split` and parents
      `github-pages/main` and the split; verified across all five paths in a
      disposable bare remote repo without direct commits to the export repo.*
- [x] **Re-measure coverage** (`make test-coverage WORKSPACE=all`, ports need
      `scripts/db.sh up`). *Done 2026-12-24; see `BENCHMARKS.md`.*
- [x] **Run tests, not only checks, on Rust 1.98 and 1.99**
      Verified 2026-12-20: all nine workspaces passed both `cargo check
      --workspace --all-targets --locked` and `cargo test --workspace --locked`
      on Rust `1.98` and `1.99.1`, plus `cargo +1.100.1 check --workspace
      --all-targets --locked` across all nine workspaces. (The five
      server-engine live suites self-skipped without `*_TEST_DSN`; `fhir-axum`
      `pg_backend` passed separately against live PostgreSQL 19.)

- [x] **F-131: SQLite attached databases are not in WAL mode** (`M14.20`):
      fixed 2026-12-05; existing files convert on first use.
      - [ ] Try the conversion while a published release holds the file open.
- [x] **PostgreSQL and SQLite differ** on `expected_version = 0` for a deleted
      id — resolved 2026-12-16 (`H5.4e`, `SV2.5a`): both recreate at `v + 1`
      and answer `201`.
- [x] **F-119: partial-precision point dates** were compared as their first
      instant (all six ports): fixed 2026-12-06, owner decision "containment"
      ([F-119](spec/databases/audit.md#f-112-to-f-119), `P6.2i`). No schema
      change was needed, because the submitted text already sits beside every
      sort column.
      - [ ] **Period `eq`** is still overlap; containment would make it match
        the point-date rule. Needs the owner's say (the Period item above).
- [x] **Escaped pipe `\|`** and the other search escapes: fixed 2026-12-05
      ([F-150](spec/databases/audit.md#f-150), `P6.2g`). Release `fhir-store`
      0.3.8 before the ports, which now require it.
- [x] **SQL Server `=` ignores trailing spaces:** confirmed and fixed
      2026-12-05, in search ([F-152](spec/databases/audit.md#f-152)) and in id
      lookup, where it let `p1 ` overwrite and delete `p1`
      ([F-151](spec/databases/audit.md#f-151)).
- [x] **No port checks the FHIR® id syntax on write** (found with F-151) —
      resolved 2026-12-12 (`db:R4.6a`, **F-173**): all six ports refuse bad
      ids on write; stored rows remain readable and deletable.
- [x] **PostgreSQL `date` columns compared with `timestamptz` bounds:**
      confirmed and fixed 2026-12-05
      ([F-153](spec/databases/audit.md#f-153), `P6.2h`).
- [x] **PostgreSQL `history` `since`** and merge order: fixed 2026-12-05
      ([F-154](spec/databases/audit.md#f-154)).
- [x] **Date searches outside UTC** (`P6.2h`, 2026-12-29).
      `partial_precision_point_dates_cover_their_span` passed at UTC+13
      and UTC−11 on MySQL 8.4, MariaDB 11.4, SQL Server 2022 and Oracle
      26ai Free with each port's required-database flag set. Verified
      `@@session.time_zone` in new MySQL and MariaDB sessions after changing
      the global default, `DATEPART(tzoffset, SYSDATETIMEOFFSET())` after
      each SQL Server restart, and `SESSIONTIMEZONE` with Oracle's `ORA_SDTZ`.
      PostgreSQL and SQLite have dedicated time-zone tests.
- [x] **A second `purge` of one id replaced the first tombstone:** confirmed
      and fixed 2026-12-05 ([F-155](spec/databases/audit.md#f-155), `M3.18a`).
- [x] **Conditional delete and create acted on criteria matching everything:**
      fixed 2026-12-06 ([F-156](spec/databases/audit.md#f-156), `H5.4d`).
- [ ] **A search with an empty value matches everything;** FHIR® says to ignore
      an empty parameter. Decide: ignore, refuse or keep.
- [ ] **Owner decision: should `verify-audit` report a `row_mac` that is not
      `<key-id>:<hex>`?** It logs a warning today, by design. Removing a tag
      altogether is not reported either, so this alone would not stop forgery.
- [x] **`parse::meta::generate` would have overwritten the R5 element table**
      with one lacking its 78 `content_reference` entries (and not compiling).
      Fixed 2026-12-06: it writes through `codegen::meta_gen`.
- [ ] **Owner decision: remove or deprecate the legacy
      `r5::parse::meta::render_generated_rs`,** a public function that still
      omits `content_reference`.
- [x] **`pin-project-lite` 0.2.19** taken in every lockfile (2026-12-03).
- [ ] **Release tags for `fhir-r1`, `fhir-r7`–`fhir-r10` 0.0.5** are missing
      (`check-tags.sh`, `TG1.1`).
- [x] **A multi-crate release needs the publish-age check overridden** (or two
      days between layers): `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`
      with `--locked` is now documented as routine for same-day layered
      publishes in `agents/release.md` §5 (updated 2026-12-08).
- [x] **#142** (401 OperationOutcome) was merged by hand on 2026-11-27, and on
      GitHub with credit on 2026-12-25.
- [ ] **`fhir-axum` stays on edition 2021**: 2024 makes `set_var` unsafe,
      which its tests use under `forbid(unsafe_code)`.

## Coverage — 2026-11-26 (macOS arm64, cargo-llvm-cov 0.9.1)

- [x] **`fhir-sqlite-store` above 95%:** **98.92%** lines (4,307/4,354;
      `sqlite.rs` 98.67%, `sqlite_search.rs` 99.71%), full suite serial
      (`sqlite_store` 34, `upgrade` 14, all green; ~60 min instrumented),
      integration-test sources excluded as in `scripts/coverage.sh`. The
      100% item below stays open: 47 lines remain.

- [x] **`fhir-store` line coverage above 95%.** Was 91.73% (366/399); then 96.29%
      after refactoring; now **96.40%** (1,743/1,808 lines; `chain.rs` 99.02%,
      `lib.rs` 100.00%, `search.rs` 93.18%, measured 2026-12-08 via
      `./bin/test-coverage fhir-store`). Closed line 449 via the safe subprocess
      test `keyring_from_env_loads_signing_and_retired_keys_in_subprocess`
      (exercising signing + retired + malformed hex env vars under
      `#![forbid(unsafe_code)]`), and fixed **F-162** so retired-only `KeyRing`s
      verify without signing new rows. Remaining 65 uncovered lines are error
      formatting and calendar/reference edge paths across `chain.rs` (9) and
      `search.rs` (56).

## Work in progress handoff — 2026-11-20

- [~] **Raise `fhir-sqlite-store` production line coverage to 100%.** The last
      completed authoritative full-suite measurement is **97.71%**
      (3,671/3,757 lines; search SQL 926/926), produced on macOS arm64 with
      remapped paths and integration-test sources excluded from the denominator
      while all tests still executed. Since that measurement, the worktree adds
      deterministic rusqlite-authorizer fault injection, corrupt stored-map and
      conflicting-DDL upgrade tests, a 1,001-value multi-batch fold backfill,
      no-history and moved-column migration guards, and directly testable lazy
      row decoders for search, references, reconstruction, history, audit, and
      disclosure rows. The 22-test unit suite passes; the expanded 14-test
      upgrade suite passed 13 tests in one serial run, and its sole fixture
      failure (foreign-key enforcement on direct setup rows) was corrected and
      re-run successfully in isolation. The implementation and this evidence
      are committed and pushed as `d89cc3b`. Two subsequent authoritative full
      coverage attempts were interrupted at the user's stop requests; the
      second had not produced
      `/private/tmp/fhir-sqlite-full-post-commit.json`, and its process-status
      check was itself cancelled, so do not infer either a pass or a failure
      from that attempt. Next: first confirm no stale `cargo llvm-cov` process
      remains, then rerun
      `fhir-sqlite/scripts/coverage.sh`, use the new exact uncovered-line list to
      close the remainder, and raise `--fail-under-lines` from 95 to 100 only
      when that command passes. Do not cite 100% before then.

## Done (verified 2026-08-26, the state this file starts from)

- [x] All 19 canonical special files exist
      (`spec/special-files-for-public-repos/index.md`), including PHI.md,
      CODE_OF_CONDUCT.md (Contributor Covenant 2.1 + claim-accuracy clause),
      LICENSES/ with all five full texts, and `.github/FUNDING.yml` — most
      still uncommitted (see below).
- [x] Trademark fair use specified (`spec/hl7-trademarks-fair-use/`),
      mechanically checked (`scripts/check-trademarks.sh` passes on root
      `*.md` + `help/**`), and wired into `gates.yml` in the working tree.
- [x] Outreach plan exists (`help/outreach/index.md`, with claims register
      and prerequisites `PM-70`–`PM-75`) and correctly gates promotion on
      supply-chain work.
- [x] 34 crates published to crates.io (2026-08-22); audit register at 102
      findings with reproducible evidence per finding (none currently open).

## Next up

Grouped by `plan.md` workstream. Order within a group is priority order.

### Deployment verification

- [x] **Give Oracle readers a single committed version** (db:R4.5, T11.6,
      Oracle M14.19). On Oracle 26ai Free 23.26.2.0.0, a read immediately
      after schema installation succeeded and all 80 reads paired with
      writes on independent connections returned a whole version. With
      snapshot protection removed, the first pair mixed an old root status
      with a new repeating child. See the
      [matrix](spec/databases/conformance-matrix.md).
- [~] **Rehearse recovery on the mounted stores first** (O10.6, T11.16).
      The SQLite integration test exercised the full bundled R5 map on
      SQLite 3.54.1. It recovered the resource and its earlier version,
      installed checksum, disclosure attribution, both signed entries,
      and the checkpoint kept outside the two snapshot files. A later
      deletion was absent from restored history.
      PostgreSQL 18.7 passed a local full-R5 custom archive restore with
      the same checks, including the retained chain witness. Add a
      repeatable PostgreSQL store test. MySQL 8.4.13 also passed a local
      keyed logical restore over a Patient slice of the released R5 map.
      MariaDB 11.4.13 passed the equivalent keyed Patient-slice drill with
      its native dump and same-name database restore. Azure SQL Edge
      15.0.2000.1574 passed a native checksummed whole-database backup and
      restore with the same assertions. Oracle 26ai Free 23.26.2.0.0 passed
      a Data Pump export/import of the keyed Patient slice, including the
      pre-provisioned-user recovery required by M14.5/M14.28. Add checked-in
      drills for the five server ports, and repeat the SQL Server exercise on
      full SQL Server 2022 before treating it as product conformance.
      Track each engine's results in [F-104](spec/databases/audit.md#f-104).
- [x] **Exercise HTTP overload at the clinical listener** (SV4.2). Verified
      in-process on 2026-12-08 in `fhir-axum/tests/overload.rs` (`InFlightGate`
      holding 2 concurrent requests, asserting `503` + `Retry-After: 1` +
      `OperationOutcome` before reaching a handler, and verifying permit release
      on cancellation/abort); no reverse-proxy or socket-level load run.
      [Application defaults](fhir-axum/src/app.rs)
- [x] **Run multilingual search through each store** (`L15a`, `F-103`). On
      2026-11-18 SQLite R5 returned all three synthetic IDs for the voiced kana
      query. On 2026-12-08, `l15a_multilingual_search_and_reconstruction`
      (kana NFC/NFD, Latin `Ærø`/`Muñoz`, Greek/Cyrillic/Han/Hangul, Turkish
      `İ`/`ı`, literal `:exact`, and codepoint-exact reconstruction) was added
      to all six ports (`search_defects.rs` / `search_semantics.rs` /
      `search.rs`), live-verified and mutation-checked on SQLite (temporarily
      rewriting `sqlite_search.rs` `:exact` to use the folded `_norm` column
      failed on `family:exact=が` and restored cleanly to pass), and
      compile-checked on the five server ports. On 2026-12-15 the named test
      was confirmed green in all six [live jobs](spec/databases/conformance-matrix.md#hosted-ci)
      at `404a4ce`, closing F-103.
      [Fixtures and expected results](spec/databases/locale-accent-folding.md)
- [ ] **Verify the first regional profile requested by an adopter.** Record
      the implementation-guide package and version, base release, terminology
      versions, validator and configuration. Validate a synthetic accepted
      example and one that violates a named profile constraint. Exercise the
      required interactions on the selected backend and publish the observed
      outcomes and outstanding gaps alongside the support claim.
      [Scope of regional claims](spec/professionalization/index.md#rules)

### In flight — land it first

- [x] **Fix the countable inaccuracies before committing** — done
      2026-08-26, in the commit that landed LICENSE.md:
      - LICENSE.md now states the measurement: 41 `[package]` manifests, the
        34 publishable ones all carrying the SPDX expression (16 verbatim,
        18 via `license.workspace = true`), 7 `publish = false` internal
        crates declaring no licence field. Re-measured before editing.
      - LICENSE.md's "For automated tooling" list now points at `LICENSES/`
        for full texts and names the ports' `LICENSE-APACHE` as the header
        boilerplate the earlier section already said it was.
      - `spec/special-files-for-public-repos/index.md`'s status note now
        says all root files meet the trademark rules, gated by
        `scripts/check-trademarks.sh` in `gates.yml` — verified by that
        script passing on every root `*.md`.
- [x] **Resolve the AI_STATEMENT.md duplication** — done 2026-08-26: the
      root is the source; the spec-directory copy is now a pointer that
      records the resolution (the root carries everything the draft had
      plus the §8 failure register; the draft's one unique section, "Rules
      for contributors", lives near-verbatim in CONTRIBUTING.md §"Using AI
      tools" — verified by reading both before deleting anything). The
      draft's text stays in git history.
- [x] **Commit the professionalization pass** — done 2026-08-26: landed,
      pushed, and hosted-green (see `plan.md`'s end-of-day state). Stale by
      the time this session picked the file back up; `git status` against
      `origin/main` is clean.
- [x] Delete `fhir-tmp-stash/` — done 2026-08-27: it was untracked (one
      `.DS_Store`, nothing `git rm` would have touched), so removed directly
      from disk. Nothing to commit for this one.

### Security and supply chain

- [x] **Repair the local Rust compatibility check** (2026-11-18, RV1.5).
      `make ci-minimum-supported-rust-version` now calls the renamed
      script, resolves installed patch releases, and checks and tests whole
      workspaces with their lockfiles. A recording Cargo stand-in verified
      both commands in all nine directories using real Rust 1.98.1 and
      1.99.1 toolchains. The persistence core also passed an actual locked
      all-target check on 1.98.1. The full compatibility suite was outside
      this review.
- [x] **Widen `fhir-security.yml`'s `cargo deny` beyond `fhir/**`** — done
      2026-08-26: a nine-workspace matrix, each against its own `deny.toml`,
      path-triggered on any workspace plus the weekly cron. Verified
      locally first: all nine green, with `fhir-mssql`'s green resting on
      its deny.toml's dated F-67 ignores (`M14.34`) — the acceptance stays
      visible.
- [x] **Get an owner decision on F-67** — done 2026-08-28: **accept the risk
      formally, keep shipping on upstream `tiberius`, document it loudly.**
      Reached after investigating three alternatives, each priced before
      being set aside — a from-scratch driver (~3–4.5 months, and worse on
      the trust axis than the flawed 6-year incumbent), a fork carrying the
      one upstream fix that exists (`prisma/tiberius#419`; 1–2 weeks plus an
      open-ended maintenance tail, and unusable by a published crate as a
      git dependency regardless), and one newer alternative crate (`ms-tds`,
      disqualified on sight — its own description advertises
      offensive/exploitation tooling). Full account: `M14.34` in
      `fhir-mssql/spec/14-mssql-dialect.md`. `deny.toml`'s ignores, the audit
      register, and every document naming this risk now say so. Unblocks
      `PM-4`.
      **Superseded 2026-08-29: actually resolved, not just accepted.** The
      owner published `mssql` (github.com/joelparkerhenderson/mssql-rust), a
      `tiberius` fork maintained to carry the fixes forward — switching to
      it clears all four advisories (`rustls-webpki 0.103.15` now, none of
      the four packages remain in the tree). **F-67 closed** — but **F-98**
      was filed the same day (found bumping `sha2`/`sha3`; see
      `spec/databases/audit.md`), so the register is not empty.
- [x] Create git tags and GitHub releases for the published versions
      (`PM-70`) — done 2026-08-26: sixteen annotated tags at `e28964e`
      pushed, sixteen releases with `TG1.8`-compliant notes, `fhir 4.1.0`
      marked latest, `releases.atom` live; NEWS.md, MAINTAINERS.md,
      CHANGELOG.md, and the outreach register updated in the same change.
- [x] Sign commits and tags going forward — done 2026-08-27: SSH commit/tag
      signing configured `--local` to this repository (not global, so it
      cannot silently activate elsewhere) with a passphrase-protected
      ed25519 key held only on the maintainer's machine. The public key is
      committed at `.github/jph-code-signing.pub` for self-contained
      verification rather than relying on an external profile. Verified the
      configuration is structurally correct by attempting a real signed
      commit before the key was loaded in the agent: it failed cleanly on
      the passphrase prompt (`fatal: failed to write commit object`) rather
      than silently succeeding unsigned or hanging, and left no stray
      commit. Every commit and tag before 2026-08-27 stays unsigned
      (MAINTAINERS.md records the cutover and does not rewrite history).
- [x] Decide the publishing shape — decided by the owner 2026-08-26:
      **documented laptop publishing stays, permanently**, because GitHub is
      not reliable enough to hold the publish path (decided hours after an
      Actions major outage). Executed in the same change: the six inert
      per-port `publish.yml` workflows deleted per MAINTAINERS.md's own
      rule, the six `doc/ci.md` rows and `agents/release.md` updated, and
      MAINTAINERS.md's token row corrected — verified via the API that
      GitHub stores no registry secret and no `crates-io` environment
      exists (the row had claimed one); the only credential is the
      maintainer machine's `~/.cargo/credentials.toml`.
- [x] Enable GitHub private vulnerability reporting, dependabot, and add
      `.github/ISSUE_TEMPLATE/` — done 2026-08-26, secret scanning too:
      PVR flipped via the API and verified enabled; dependabot alerts and
      automated security fixes enabled, with `.github/dependabot.yml`
      registering every lockfile but capping cargo version-update PRs at
      zero — its first hour on default limits opened 47 major-bump PRs,
      each triggering a port's full live-database CI; all 47 closed with
      the reasoning, which also lives in the file (security advisories
      still open PRs regardless of the cap; `fhir-security.yml` fails the
      build on any known advisory).
      **Posture changed 2026-08-29 per `spec/dependabot/`:** the zero cap
      is lifted — each ecosystem now uses GitHub's default limit (5 open
      PRs) per directory instead. Repo-level alerts and automated security
      fixes were already on; re-verified via the API the same day
      (`vulnerability-alerts` 204, `automated-security-fixes` `enabled:
      true`) before writing this down. Bug-report and wrong-claim templates
      carry the never-paste-patient-data rule and a stated response
      expectation; SECURITY.md names the Security tab as a private channel
      alongside
      email.

### Compliance — licensing and trademarks

- [x] Widen the trademark gate beyond root + `help/**` — first tranche done
      2026-08-26: `doc/` (12 files), `fhir-store/` and `fhir-loco/`
      top-level pages, and the six ports' `README.md` are in the script's
      scope and compliant (23 files fixed mechanically; the six README
      edits identical modulo engine name). Corrected while sweeping: the
      six port READMEs claimed "MIT OR Apache-2.0" where the manifests
      carry the five-way expression.
- [x] Widen the trademark gate's remaining tranche — done 2026-08-26, and
      further than planned: the scope is now **tree-wide** (every markdown
      file, 216 more fixed mechanically) with three named structural
      exemptions (`fhir/fhir.md` generated transcript, mdbook `SUMMARY.md`
      manifests, `.github/` issue templates), each reasoned in the script.
      All seven mdbooks build with the footers; all 24 doc examples still
      compile. The sweep touched the README/LICENSE cargo packages into
      every model-family crate, so the remaining 13 published-matched
      crates were bumped (fhir-core 3.2.1, fhir-derive-macros 1.5.1,
      fhir-r2–r6 4.1.1, the five reservations 0.0.2) — all 34 crates now
      sat one unpublished version ahead — published in full 2026-08-26,
      34 matched at the gate.
- [x] Replace the ports' `LICENSE-APACHE` header-boilerplate files — done
      2026-08-26: all six are now copies of `LICENSES/apache-2.0/index.md` (§4 of
      Apache-2.0 requires recipients be given the License, and a header
      notice is not it); LICENSE.md's two statements about them updated in
      the same change.
- [x] Set `CITATION.cff`'s `license` field — done 2026-08-26: the five SPDX
      identifiers as a CFF list (CFF takes identifiers, not OR-expressions;
      the choice semantics live in LICENSE.md, which the file's comment
      points at). Matches the `snomed-rust` convention.

### Governance

- [ ] Nothing beyond the in-flight accuracy items — the document set is
      complete. Revisit if the family adds a convention this repo lacks.

### Privacy and patient data

- [ ] Keep PHI.md's limits section current as ports advance (it names:
      redaction/concurrency tests in five of six ports with `fhir-oracle`
      lacking both, dedicated audit-chain suites only in `fhir-postgresql`,
      five of six ports below Reference level, no Inferno run) — each of
      those is a dated claim that goes stale the day a port closes the gap.
      The first stale version of this very item ("audit/redaction/
      concurrency tests only in `fhir-postgresql`") was caught and corrected
      2026-08-26 while verifying PHI.md against the tree.
      **Re-verified 2026-12-09:** updated `PHI.md`'s uneven-test-depth bullet
      to reflect that `fhir-oracle` now carries `redaction.rs` (offline shred/
      search redaction passing unconditionally; live driver-trace capture and
      `H5.4` racing writers awaiting live Oracle 26ai Free execution), that
      `fhir-sqlite` covers the full `T11.8` set (including per-algorithm tamper
      isolation, `chain_witness`, and `resign_history`), and that `fhir-mssql`
      covers per-algorithm tamper isolation across all three signals; five of
      six ports still sit below Reference, and commit signing (`2026-08-27`),
      `store.purge`, and optional `SV2.20` terminology routes match the codebase.

### Outreach

- [ ] Was blocked on `PM-70`–`PM-75`. Tags/releases, signing, the F-67
      decision, the GPL-scanner note, and the licensing fixes are all now
      done — F-67 itself resolved outright 2026-08-29 (driver switch, see
      above), not merely accepted.
      **Still genuinely incomplete: `PM-72` benchmarks** — two of six ports
      (`fhir-postgresql` and `fhir-sqlite`) now have `bench.rs` harnesses and
      SQLite 3.54.1 now has a measured `10,000`-resource normalized vs
      `jsonb()` comparison (`BENCHMARKS.md`), while four ports (`mysql`,
      `mariadb`, `mssql`, `oracle`) lack `bench.rs` and PostgreSQL's
      relational vs `jsonb`+GIN comparison has not been run yet. That is what
      remains before `help/outreach/index.md` phase 1 executes. The claims
      register governs every public sentence regardless.

### Audit and harmonization

- [x] **Restore audit-register hygiene** — done 2026-08-26 in the F-93
      filing commit: the F-90 summary row now opens "**fixed** — closed in
      full 2026-08-12", matching its own narrative, and with that the
      table's open set (F-51, F-67) agrees with the intro's list again. The
      cell records its own correction, per F-73's rule.
- [ ] Serve as the family canon: when siblings re-sync
      `spec/special-files-for-public-repos/` and the trademark spec from
      here, keep this repo's copies accurate first (see the in-flight
      items).

## Capability roadmap (proposed, triaged) — 2026-09-03

**This section is different from the rest of the file.** Everything above is
a professionalization item: verified done, or a known gap in governance,
compliance, or hygiene. What follows is **not done, not speced, and not
normative** (`spec/index.md`'s precedence rule, restated in `GOVERNANCE.md`:
nothing in this file decides anything) — it is a candidate list of FHIR®
capabilities this repository does not yet serve, found by reading HL7®'s own
RESTful API description (`hl7.org/fhir/http.html`) against `fhir-loco`'s
spec (`SV1`–`SV4`) and the [conformance matrix](spec/databases/conformance-matrix.md),
rather than by guessing. Pursuing any item means writing the requirement
into the spec first ([`agents/spec-workflow.md`](agents/spec-workflow.md),
`C0.19`–`C0.22`), same as
everything else here — this list is the "should we" input to that step, not
a substitute for it.

Two things HL7 documents that this project has already, deliberately,
decided **not** to build are left off this list rather than listed as gaps:
a validation service and an authorization server (`SV1.4` — both explicitly
out of scope, restated here so nobody re-proposes them without reading why).

### Tier 1 — small-to-medium effort, no store-layer blocker

- [x] **Surface HTTP conditional delete where the store already has it** —
      done 2026-09-03: `DELETE /{version}/{rtype}?params` (`SV2.19`,
      `fhir-loco` 0.3.3). No match and single match both answer `204`
      (idempotent, matching instance-level `DELETE`); multiple matches
      answer `412` with `SV2.14`'s reason shape; no criteria at all is
      refused with `400` rather than treated as "delete the type's one
      resource if it has exactly one". Verified against both mounted
      backends — SQLite by a dedicated outcome-table test, PostgreSQL by a
      live-container run (`FHIR_LOCO_TEST_PG=1`), not assumed from the
      shared code path. `cargo fmt`/`clippy -D warnings` clean.
- **Conditional read** (`If-Modified-Since` / `If-None-Match` on `GET`,
  answering `304`) — a standard, small RESTful capability with no mention
  in `SV2` today; no store change implied, since it only needs the
  `last_updated`/ETag data `get` and `vread` already return.
- **`_elements` and `_summary` search/read parameters** — bandwidth-saving
  partial responses HL7 defines alongside `_count`/`_offset`/`_total`
  (`SV2.12`'s neighbours); adds a projection step after the store read,
  no store change.
- **`_since` on Bulk Data `$export`** — `SV2.15` refuses it by name today
  ("`_type` is the one supported parameter"), which means every export is
  a full dump; incremental export is the single most common real-world use
  of Bulk Data and the store already tracks `last_updated` per resource,
  so this is a filter addition to the existing per-resource-read
  implementation, not new store machinery.
- **Batch Bundles.** `SV2.18` refuses `POST /{version}` batch Bundles with
  `501`, naming the reason plainly: batch is not atomic and "is
  implementable without the [transaction] question" — it is refused only
  because nobody has built it yet. Building it is looping the existing
  per-resource routes over a Bundle's entries and assembling the response
  Bundle; no new store capability, unlike transaction Bundles below.

### Tier 2 — high value, blocked on store-layer work first

- **Bring `fhir-mysql`, `fhir-mariadb`, `fhir-mssql`, and `fhir-oracle` to
  audited-write parity with `fhir-postgresql`/`fhir-sqlite`.** *Done 2026-12-25* for
  writes (0.7.4, 0.7.5): version-guarded and conditional writes, `transact_audited`,
  `history_page` and `status` exist on all six, and since 0.7.6 so do `get_versioned`,
  `get_all`, `refs_of` and `access_log_for`. `fhir-axum` 0.6.0 mounts all six.
- **Transaction Bundles.** `SV2.18` refuses these with `501` too, but for a
  named, harder reason: atomicity needs the store's `put`/`delete` to run
  inside one caller-held transaction, and `transact_audited` is `•` on all six since 2026-12-25, so what is left is in
  `fhir-axum`.
  This is the capability most FHIR clients assume exists (`Bundle` of type
  `transaction` is core to the spec, not an extra); it is also genuinely
  hard here, since compensation-based atomicity was already investigated
  and rejected (a reader could observe a half-applied bundle, and a
  crash mid-unwind would leave it that way permanently, per `SV2.18`'s own
  reasoning). Worth a dedicated design pass, not a quick patch.
- **A real `export` store operation.** `export` is a named library
  operation in `spec/databases/00-conformance.md` (alongside `put`, `get`,
  `purge`) and shows `—` on **all six ports** in the matrix — it does not
  exist anywhere. `fhir-loco`'s current Bulk Data `$export` (`SV2.15`)
  works around this with a sequence of per-resource reads, which its own
  spec text already flags as **not one transaction-time snapshot**. A real
  `export` primitive (snapshot-consistent, streamed rather than read one
  row at a time) would fix that honestly-stated gap and likely outperform
  the current approach on large exports besides.
- **`$everything` and compartment-based export
  (`Patient/$export`, `Group/$export`).** All three need "compartment
  machinery" `SV2.15` says plainly the store does not have. `$everything`
  is one of the most commonly expected FHIR operations in practice
  (a clinician's "give me this patient's whole record" button); bundling
  it with compartment export makes sense because both need the same
  underlying capability — a compartment definition and a way to resolve
  "everything referencing or referenced by resource X" — built once.

### Tier 3 — real capability, needs a scope decision before design

- **Subscriptions** (the R4/R5 notification framework: `Subscription`
  resources, channel types, event delivery, retry). Not mentioned anywhere
  in `fhir-loco`'s spec — not deferred, not refused, simply absent. This is
  a materially different kind of capability from everything above: it
  needs background delivery, a retry/backoff policy, and a new failure
  mode (a subscriber that never acknowledges) that nothing in the current
  request/response model has to reason about. Worth a scope conversation —
  does `fhir-loco` become a service with background workers, or does this
  stay explicitly out of scope alongside validation and authorization? —
  before any `SVx` requirement gets written, not after.
- **JSON Patch** (`PATCH` route, restates HL7's `http.html` patch
  interaction) and conditional patch. No route exists today (`SV2.1`'s
  table has no `PATCH`). Needs a scope decision of its own: is a patch
  audited the same way `put_audited` is, and does partial-update semantics
  fit this crate's "translate, don't decide storage behaviour" principle
  (`SV1.1`) as cleanly as a full-resource `PUT` does?
- **System-level search and delete** (`GET {base}?_type=Type1,Type2`,
  system-level conditional delete). Lower real-world demand than the
  items above — mostly used by bulk tooling and admin scripts rather than
  clinical clients — listed for completeness rather than urgency.
- **Real cursor pagination for `_history`.** `SV2.17` already names this
  as "future work, not an implied promise" rather than a gap discovered
  today; repeated here only so it sits alongside the rest of this list
  instead of only inside one requirement's prose.

### Tier 4 — adoption tooling (proposed 2026-11-17; items 1–2 of the source list were not supplied)

Each of these touches a claim the project makes publicly, so the claims
register governs every sentence, and each starts from an artifact that
already exists rather than from nothing.

- [ ] **Migration tools from JSON-based FHIR stores.** Import of existing
      JSON/JSONB-backed resources (NDJSON, Bulk Data export files, a document
      table) into any port via `put`, with a lossless-round-trip check per
      resource (`R4.x`, db family) and a report of anything the shredder
      refuses. Needs a spec section first (`C0.19`–`C0.22`); decide whether it
      is a library function, a `fhir-loco` operation, or a new CLI crate
      (there is no CLI crate today).
- [ ] **Performance comparison against other FHIR implementations.** Partially
      addressed on `PM-72`: `fhir-postgresql` (`2026-07-24`) and `fhir-sqlite`
      (`2026-12-09`, including a `10,000`-resource same-engine normalized vs
      SQLite `jsonb()` benchmark) have measured harnesses, while four ports lack
      `bench.rs` and PostgreSQL's `jsonb`+GIN comparison remains unrun. `BENCHMARKS.md`
      (`W16.10`: numbers name what measured them and when) and
      `COMPARISONS.md` (qualitative) are the homes; no number may be
      presented for a port that has not produced it.
- [x] **Implementation guides for common FHIR use cases.** Task-oriented
      guides (store and search a Patient, history and `vread`, audited
      writes, running `fhir-axum`) added in [`doc/implementation-guides.md`](doc/implementation-guides.md),
      linked from `doc/index.md` and `index.md`, compiled under
      `scripts/check-doc-examples.sh`, and executed end to end in
      `fhir-sqlite-store/tests/main/implementation_guides.rs` (2026-12-08).
- [~] **Compliance documentation showing which FHIR features are
      supported.** *First, hand-derived version written 2026-11-17 and
      refreshed 2026-12-08 (conditional read `SV2.22`, `If-Match` delete
      `SV2.5a`, full `\|`/`\$` search escapes `P6.2g`, partial-date containment
      `P6.2i`, SNOMED CT® operations `SV2.20`, and per-port search modifier
      inventory added): [`doc/fhir-feature-support.md`](doc/fhir-feature-support.md).
      Updated 2026-12-08: `GET /{version}/metadata` now declares per-resource
      `searchParam` (`_id`, `_lastUpdated`, and compiled `RelMap` parameters)
      and `conditionalRead: "not-match"`, and `metadata_and_feature_support_doc_agree`
      checks `doc/fhir-feature-support.md` against `/metadata` automatically.* Publish a per-feature support statement — resources and
      releases (R3/R4/R5), interactions, search parameters and modifiers,
      operations — derived from the
      [conformance matrix](spec/databases/conformance-matrix.md) and
      `fhir-loco`'s `SV2`, ideally as a generated `CapabilityStatement`
      so it cannot drift from the code. It must report `•`/`~`/`?`/`—`
      honestly per port (e.g. batch/transaction Bundles `501`, `_since` on
      `$export` refused) and is distinct from `13-compliance-mapping.md`,
      which maps regulatory controls, not FHIR features.

Second batch (same date; item 1 of this list was not supplied). Each entry
says what already exists, so none is re-derived from scratch:

- [ ] **Performance benchmarks for each database backend.** This is `PM-72`
      (see Outreach above), not new work: `fhir-postgresql` and `fhir-sqlite`
      now have `bench.rs` harnesses (`2026-12-09`), while four ports (`mysql`,
      `mariadb`, `mssql`, `oracle`) remain unmeasured. Extending it to the other
      four must respect `W16.10` — dialect-specific
      numbers per engine, never the PostgreSQL figures with a name swapped
      (**F-64**).
- [ ] **Regular security audit.** `SECURITY.md` and the `fhir-security.yml`
      workflow exist; what is missing is a *recurring* human-reviewed audit
      with findings filed in `spec/databases/audit.md`. Needs a cadence and an
      owner decided first (`GOVERNANCE.md`).
- [x] **Better error messages for FHIR validation failures.** *Fixed 2026-12-08
      in `fhir-axum` `0.4.2` (`SV2.6`, `V9.3`): element-level `422` validation
      failures and `400` body-identity refusals emit FHIRPath locations in
      `OperationOutcome.issue[0].expression` (e.g. `["Observation.code"]`,
      `["Patient.birthDate"]`, `["Patient.id"]`) and map failures to specific
      FHIR `IssueType` codes (`required`, `value`, `invariant`, `structure`)
      without echoing submitted values (`SV2.7`), verified in
      `validation_and_identity_failures_carry_fhirpath_expression_and_issue_code`.*
      Note the scope line: validation is out of scope for `fhir-loco` (`SV1.4`),
      so this means clearer `OperationOutcome`s for the failures the store and
      deserialiser already raise (`09-validation.md`, `SV2.14`), not a
      validator.
- [ ] **Caching layer for frequently accessed resources.** Needs a scope
      decision before design (Tier 3 in kind): a cache over audited,
      versioned clinical data must keep `get`/`vread`/history and the access
      log honest — a cached read still has to be logged, and a stale read after
      `put`/`delete`/`purge` is a correctness bug. Conditional read (Tier 1)
      gives most of the client-side benefit with none of that risk.
- [x] **Complex FHIR search inventory and reference tests** (`P6.1`, `P6.5`,
      `SV2.13`, `SV2.16`). Compared the 18 bundled maps on 2026-12-29 and
      recorded [parameter counts and supported forms](doc/fhir-feature-support.md#search).
      Shared R5 requests check one-hop chains, refused filters, forward and
      reverse includes, deduplication and paging. Fixed [F-238](spec/databases/audit.md#f-238)
      in all six stores.
- [x] **Check search inventories in CI** (`P6.1`, `W16.10`). The map check
      compares resource, parameter, kind and compilation status across the
      six ports for each release. `python3 scripts/check-map-sizes.py --deferred r5`
      lists 148 R5 pairs without targets, including 84 composite and
      three special parameters. Reviewed the other 61 on 2026-12-29.
- [x] **Compile R5 Appointment.requested-period** (`P6.1`, `P6.2a`).
      Resolve a single element against its declared resource. The six R5
      maps now target the existing bounds of each requested period.
      The shared HTTP suite checks gaps, open bounds and duplicate matches.
      On 2026-12-29, upgraded an Appointment-only schema on each engine
      from the previous R5 map (`O10.4`). The saved Appointment matched
      its second period and missed the gap without a data rewrite.
- [x] **Compile R4 InsurancePlan.name** (`P6.1`, `O10.4a`). Both arms of
      `name | alias` compile across all six ports. Verified live on SQLite,
      PostgreSQL, MySQL, MariaDB, SQL Server, and Oracle Free 23
      ([F-239](spec/databases/audit.md#f-239) closed). All 199 R4 string
      parameters now have targets.
- [x] **Compile restricted search paths** (`P6.1`, [F-38](spec/databases/audit.md#f-38),
      [F-240](spec/databases/audit.md#f-240)). Compiled 35 R5 related-artifact
      references (`type`) and 12 email/phone tokens (`system`) with row-local
      `RowFilter` across all six SQL builders and `refs_of` (`_include`), and
      refused `QuestionnaireResponse.item-subject` (`where(extension(...).exists())`).
      Verified same-row filtering in SQLite and HTTP `backend_contract`.
- [x] **Resolve the other 14 R5 gaps** (`P6.1`). Compiled the 3 `deceased`
      choice boolean-presence parameters (`Patient.deceased` in R4/R5,
      `Person.deceased` and `Practitioner.deceased` in R5) via
      `TargetKind::BoolPresence`, reaching 100% of R4 tokens (668/668), 100%
      of `Patient` search parameters across R3/R4/R5, and R5 1,873/1,972.
      Audited and documented the remaining 12 non-composite/special R5 pairs
      in `doc/fhir-feature-support.md` (9 upstream HL7 R5 definition omissions
      or errors, 2 inline `Bundle.entry[0].resource` paths, and 1
      extension-filtered `QuestionnaireResponse.item-subject`).
- [x] **Cross-database integration tests** (`SV1.10`, `T11.10`, `L16`).
      On 2026-12-29 the SQLite request suite and five live server runs
      passed the same R5 cases in `fhir-axum/tests/requests/backend_contract.rs`.
      They compare search results, reconstructed Observations, instance
      history and historical reads after deletion. All six engines caught
      each isolated change to the test build — disabled `æ` expansion,
      reversed children, lost decimal precision, a dropped history tag
      and an incorrect historical version. See [F-237](spec/databases/audit.md#f-237)
      for the separate Oracle outage test.

## Engineering and clinical-safety audits (imported 2026-11-25)

Two external audits against commit `1a00c40`, both now deleted from
`docs/audits/` and recorded here. Non-normative: findings are unverified until
filed in `spec/databases/audit.md`.

### Engineering audit (VS Code contributor workflow)

- [x] **HTTP check runs against PostgreSQL when either side changes** — done
      2026-11-25: `fhir-loco-ci.yml` triggers on `fhir-postgresql/**` and has
      a `postgres-backend` job (PostgreSQL 18 service); `pg_backend` is
      `#[ignore]` and run with `--ignored`, so it fails without a database.
      Still to verify: a hosted run, and the failure with the service
      removed.
- [x] **Shared-core gate discovers generator files** — done 2026-11-25:
      `check-shared-core.sh` compares the union of `gen/src` and `gen/tests`
      paths across all six ports; verified with a PostgreSQL-only file and a
      SQLite-only file. `CONTRIBUTING.md` no longer hardcodes a file count.
- [~] **Focused VS Code opening path** — `CONTRIBUTING.md` table and a
      `persistence.code-workspace` pilot (linked project, tasks, CodeLLDB
      "Debug audit preimage") written 2026-11-25. Unverified interactively:
      Go to Definition on `preimage`, diagnostic click-through, breakpoint
      showing `version_id = 3`, `actor = "clinician"`, cold-index timing,
      Windows/Linux. Do not add a blanket `**/target/**` exclude (it hides
      tracked `fhir/src/r5/parse/all/target/`).
- [ ] Optional: R4-only rust-analyzer preset for `fhir/`
      (`cargo.noDefaultFeatures` + `features = ["r4"]`); measure time to first
      Go to Definition before adding more presets.

### Clinical information safety audit

Reproduced on SQLite and PostgreSQL 18.7, R4 and R5 maps, synthetic data.

- [x] **Keep the reference target type** (F-108). The six generators use
      the FHIRPath type restriction and fall back to `SearchParameter.target`
      (`2234992`). All 18 maps checked on 2026-12-29. R3 permits both
      Patient and Group on `Observation.patient`. R4 and R5 permit only
      Patient. The R5 HTTP tests exercise bare ids, typed ids, type
      modifiers and the broader `subject` parameter on all six engines.
- [x] **Refuse unsupported modifiers** (F-109). All six engines return a
      400 `not-supported` OperationOutcome for `status:not=entered-in-error`.
      The [modifier inventory](doc/fhir-feature-support.md#search-modifiers)
      records the supported pairs. `:not` remains unsupported.
- [x] **Use query precision for quantity and number equality** (F-110).
      Tested `5`, `5.0`, `5.00`, both interval endpoints, other units and
      systems, and a decimal probability on a child row. Ordering, exponent
      notation and unit conversion are outside this change.
- [~] **Enforce minimum cardinality at write** (`V9.1`, F-111). The shared
      shredder refuses an Observation without `code` before committing
      anything. `fhir-axum` returns 422 naming `Observation.code`.
      All six engines passed live on 2026-11-27. Checks inside contained,
      inline and spilled subtrees and a read-only inventory of existing
      rows remain open. Never invent a missing code.
- [x] Filed [F-108 to F-111](spec/databases/audit.md#f-108-to-f-111) and
      updated the feature matrix and README. On 2026-12-29 each of the
      three search regressions failed the shared R5 HTTP test on every
      engine when reintroduced in isolation. F-111 has separate shared
      shredder mutation evidence in the audit.
- [~] **Clinical acceptance suite** (synthetic, reviewer-signed): *2026-12-08:
      `fhir-axum/tests/clinical_acceptance.rs` (`synthetic_clinical_acceptance_suite`)
      exercises and passes all four scenarios end to end over HTTP + SQLite +
      R5/R4 models — amended `Observation` vs `vread`, allergy
      `none-known`/`unavailable`/`missing section`, `MedicationRequest`
      `status`/`intent`/`doNotPerform` + R5→R4 `LossReport`, and distinct MRNs
      under two assigning systems; remaining: external clinical reviewer
      sign-off.* corrected result is current while `vread` gives the earlier
      one; allergy none-known / unavailable / missing section stay distinct;
      medication order status/intent/negation survive readback and lossy
      conversion is surfaced; same MRN under two assigning systems never merges.
- [ ] **Pilot profile pinning.** One exchange profile with FHIR release, IG
      package and terminology versions pinned; record structural, profile,
      terminology and clinical-review results independently.
- [x] **PHI inventory correction.** *2026-11-26: `PHI.md` names the export
      files, their location, lifetime and the deployer's backup duty;
      `export::start_retention` (called from `app::prepare`) deletes job
      directories orphaned by a restart (UUID names only) and sweeps on a
      timer every `min(TTL, 60 s)`. 2026-12-08: proven end to end across a
      real two-process OS restart in `fhir-axum/tests/export_restart.rs`
      (`an_export_orphaned_by_a_process_restart_is_deleted_and_unreachable`),
      verifying both on-disk deletion (while preserving non-UUID sibling entries)
      and `404` responses on status and file URLs.* `PHI.md` says PHI is only in the
      database, but bulk export writes NDJSON files; expiry runs only at
      export kickoff over an in-memory registry, so a restart can orphan
      files. Document location/retention/backups; reconcile on restart and
      on a timer; prove with an export that expires across a restart.
- [~] **Erasure and access wording.** *2026-11-26: `PHI.md`'s answer and a new
      "Erasure" section state purge's one-resource scope, the tombstone, and
      what it does not reach (referencing resources, access log, backups,
      exports, policy; checked against SQLite `purge`). 2026-12-08: `PHI.md`
      updated to name the Rust `store.purge(rtype, id, &audit)` method (`C0.18`),
      and `fhir-axum/tests/purge_surface.rs` verifies end to end over HTTP
      across `read` (`410`), `vread` (`404`/`410`), search, referencing
      resources + `_include`, instance/type/system `_history` (tombstone only),
      new vs pre-existing `$export` files, `verify_audit()`, and preserved
      `access_log_for` rows. Remaining outside software scope: an adopting
      deployment's privacy lead sign-off.* "Can I erase a patient?" should state
      that purge acts on one resource type+ID and leaves a tombstone
      (M3.18); wider record disposition, consent and patient-context policy
      belong to the deployer (SMART scopes). Privacy lead verifies reads,
      searches with includes, history and exports.

## Release blocker: PostgreSQL crates diverge from crates.io (2026-11-27)

- [x] (2026-11-27: bumped and published all 34 crates; see CHANGELOGs) `fhir-postgresql CI` job "No version diverges from crates.io" (O10.11) is red on every `main` run back to 648bf92, before the F-111 work. Published `fhir-postgresql-gen` 0.6.3 differs from the tree (LICENSE.md, plus the F-111 `shred`/`model` changes). Fix: bump the affected crates' versions, changelog them, and publish. Owner release decision; not done. Confirm the other ports' crates are unpublished at their current versions (the SQLite check passes).

## Dependabot and review requests (2026-11-27)

Handled by subagents in separate worktrees, then merged locally and re-verified together; **nothing pushed, no PR commented on, merged or closed** (that is yours to do):

- [x] **#142 fhir-loco 401 carries an OperationOutcome** (maxfunke) — conflicted with the credential gate; ported onto main (`unauthorized()` now builds `outcome()`, keeps `WWW-Authenticate: Bearer`), author's test kept and extended to gated reads, `/metadata` and `$export-status`; mutation-verified. Close #142 in favour of the merged commit, crediting the author.
- [x] **#134 + #135 rusqlite 0.43** — merge only together (both link bundled SQLite; loco also has a rusqlite dev-dependency). Taken as one change in fhir-sqlite and fhir-loco; no source change; same bundled SQLite 3.54.1; full sqlite store suite and loco suite green.
- [x] **#133 jiff 1.0.1 (oracle), #138 (loco)** — taken. **#137 (mssql) is broken as proposed** (mssql 2.1's `jiff` feature implements `FromSql` for jiff 0.2 only, E0277); the working change is mssql driver 2.1 → 3.0.0 together with jiff 1.0. Only oracle, mssql and loco use jiff. Verified: fmt, clippy, MSRV `--locked`, offline suites, and the SQL Server (`azure-sql-edge`) live suite.
- [x] #136 serde_with and #141 README (docs draft) were already closed; nothing to do.
- [x] **Flaky deadlock in the mssql upgrade tests.** Resolved: `.github/workflows/fhir-mssql-ci.yml` runs `fhir-mssql-store` with `--test-threads=1` and `fhir-mssql/scripts/db.sh` exports `RUST_TEST_THREADS=1`.
- [x] **Local `cargo deny` reports `chrono` unmaintained** (*2026-12-08: stale
      `RUSTSEC-2026-0194`/`-0195` ignores were removed 2026-11-30;
      `RUSTSEC-2026-0543` (`chrono`, dev-only via `axum-test` → `expect-json`,
      still present in `fhir-axum/Cargo.lock`) is ignored with a dated note in
      `fhir-axum/deny.toml`, `fhir/deny.toml` stale `fhir-loco` comment updated
      to `fhir-axum`, and offline `cargo deny check licenses bans sources` passes
      for both `fhir` and `fhir-axum`*).

## Production and quality audits (imported 2026-11-26)

Two external audits, both deleted from `docs/audits/` and recorded here.
Non-normative until filed in `spec/databases/audit.md` (or the
`fhir-loco` spec). The GPT audit's summary referred to "16 prioritized work
items" in a full report that was never in the file; only its six headline
findings arrived, and all six were **verified against source 2026-11-26** at
`648bf92` (file:line below). Live-engine suites and the HTTP request suite
were not rerun for this triage.

### Production audit (GPT, against `648bf92`) — release blockers

- [~] **P0 — authenticate every FHIR read before store access (SV3.1).**
      *Landed 2026-11-26: `fhir::require_credential` layered over
      `fhir::routes()` and `export::routes()` (401 before any handler; the
      refused attempt is still disclosure-logged). Test
      `every_read_without_a_valid_token_is_refused` walks ten read/export
      paths with no token and a foreign-issuer token; mutation-verified
      (layer removed → `200` on `/r5/Patient/gate-1`). 24 tokenless reads in
      `tests/requests/fhir.rs` and 6 in `tests/pg_backend.rs` now carry a
      token. Full SQLite request suite green (28). NOT run: `pg_backend`
      (no PostgreSQL here; compiles only). **Decided 2026-11-26 (owner): gate
      `/{version}/metadata` too** — SV3.1 unchanged; the test now asserts
      401 for it without a token.*
      `read`, `vread`, `search`, `history`/`type_history`/
      `system_history` (`fhir-loco/src/controllers/fhir.rs`) never gate on
      `auth::audit_from`; only `disclose` calls it, and on failure it logs
      actor `"unauthenticated"` and the handler **returns the resource
      anyway**. Mutations and export are gated; reads are not. Fix: one
      router-level layer (or extractor) that refuses with 401 before any
      handler runs, except `/metadata` if SV3 says so; keep the
      rejected-attempt disclosure. Test: a table over every route in
      `routes()` asserting 401 without a token and with a wrong-key token,
      and fix the existing request test that reads without a credential.
      Mutation-verify by removing the layer (`T11.10`).
- [x] **P0 — no clinical content without a recorded disclosure (`PR12.5`, `SV3.12`).**
      *Decided and landed 2026-11-26; spec, docs, and all-site test completed
      2026-12-08: fail-closed by default (`503` `OperationOutcome`), opt-out via
      `FHIR_AXUM_DISCLOSURE_FAIL_OPEN=true`, specified as `SV3.12` in
      `fhir-axum/spec/03-trust-and-attribution.md` and documented accurately
      in `fhir-axum/README.md`. Test
      `a_read_whose_disclosure_cannot_be_recorded_is_refused` now verifies
      all disclosure sites (live read, `304`, `404`, `410`, `vread`,
      conditional create existing-match, `search`, instance/type/system
      `_history`, and `$export-file`) plus the fail-open opt-out and unit-tests
      `config::disclosure_fail_open`.*
      `disclose` (`fhir.rs`, "A logging failure is reported but never
      fails the request") and the export file handler send PHI after
      `log_access` fails. That doc comment is a deliberate choice that
      contradicts PR12.5's "every read appends an access record"; decide in
      the spec (fail-closed default, perhaps an explicit opt-out), then make
      `disclose` return `Result` and answer 503 OperationOutcome on
      failure. Test with a store whose access-log insert fails (the SQLite
      authorizer fault injection already exists).
- [x] **P0 for credentialed paging — client leaks the bearer to any origin.**
      *Landed 2026-11-26: `ReleaseClient::same_origin` resolves the link
      against `base_url` and refuses (`ReleaseClientError::Url`, origin only,
      no query echoed) any other scheme/host/port; `search_all` checks the
      budget before each request. Tests in `fhir/tests/client_r5.rs`
      (cross-origin refused and the foreign server gets no request;
      same-origin absolute and relative links followed with the token;
      `max_pages` 2 and 1 issue exactly 2 and 1 requests); both fixes
      mutation-verified. Spec: `R13.9a` added in `fhir/spec/13-assurance.md`.
      2026-12-08: re-verified `RUSTDOCFLAGS="-D warnings" cargo doc -p fhir-core
      --no-deps` (default and `--all-features`) and `cargo test --doc -p
      fhir-core` (default, `--features client`, and `--all-features`) — all pass
      with zero warnings.*

### Production audit — correctness

*The three SQLite store findings below are filed as **F-105**–**F-107** in
`spec/databases/audit.md` (2026-11-26). The `fhir-loco` and client
findings belong to those families' specs, not the database register.*

- [~] **Read pairs a body with a version fetched separately.**
      *2026-11-26: `fhir-loco` now reads through one
      `AnyStore::get_versioned` (`read`, conditional-create's existing
      branch), and `vread` reads once. PostgreSQL's `get` already returned
      `Got` from one snapshot; `SqliteStore::get_versioned` (and `get`) now
      read `version_id` inside the reconstruction's own transaction
      (`read_current`) instead of a later `status` call. Full SQLite store
      and fhir-loco suites green. Test
      `get_versioned_pairs_a_body_with_its_own_version` (second handle, 150
      racing writes) — the old `get`+`status` fails it 2/2 runs ("generation 0
      paired with version 6"). On 2026-12-08, PostgreSQL's
      `reads_never_tear_under_concurrent_writes` was updated to assert
      `got.version_id == n + 1` on every concurrent read (compile-verified;
      awaiting live PostgreSQL run).*
- [x] **`SqliteStore::status` says one transaction, takes none, and hides
      errors.** *Fixed 2026-11-26: deferred `unchecked_transaction` over
      both queries, `.optional().store()?` instead of `.ok()`; test
      `status_reports_a_failed_read_as_an_error_not_unknown` (authorizer
      denies `patient`, then `patient_history`), mutation-verified. Checked the
      other ports: PostgreSQL already uses one snapshot and `query_opt`;
      mysql, mariadb, mssql and oracle have no `status`.* Its comment claims "one read transaction over both tables",
      but the two `query_row`s run on the bare connection, and each `.ok()`
      turns any SQL error into "absent" — so a failing read reports
      `Unknown` (HTTP 404) rather than an error. Wrap in
      `unchecked_transaction` and use `.optional()` (found 2026-11-26). `read` calls
      `store.get` then `store.status`; a concurrent update between them
      yields an older body with a newer ETag/`meta.versionId` (a lost-update
      hazard for `If-Match`). `vread` likewise queries twice. Return body
      and version from one store call (one snapshot).
- [x] **Read replaces stored `meta`.** *Fixed 2026-11-26:
      `stamp_version` merges `versionId` into stored `meta`; test
      `a_read_keeps_stored_meta_and_adds_the_version` (security label kept,
      ETag equals `meta.versionId`), mutation-verified. SQLite backend only;
      PostgreSQL backend not run here.* `read` does
      `obj.insert("meta", {versionId})`, discarding stored
      `meta.security`, `meta.tag`, `meta.profile` — security labels are
      clinical-safety data. Merge `versionId` (and `lastUpdated`) into the
      stored `meta` instead. Test: a resource with a security label reads
      back with it.
- [x] **SQLite `_since` drops same-day history.** *Fixed 2026-11-26:
      `since_cutoff` converts an RFC 3339 instant (offset applied, sub-µs
      rounds up) to the stored form, passes the stored form through, and
      refuses anything else as `Unsupported`. Unit tests (offsets, day
      rollover, leap day, rounding carry, 11 malformed forms) and
      `an_rfc3339_since_earlier_the_same_day_admits_that_days_versions`,
      mutation-verified (unconverted: 0 of 4 versions).* Stored `last_updated` is
      `YYYY-MM-DD HH:MM:SS.ffffff` (space; `render_utc_micros`), but
      `history_page` compares it textually to the caller's RFC 3339
      `_since` (`T`). `' '` < `'T'`, so every version on the cutoff's
      date compares low and is omitted. The `history_page` doc comment's
      "every stored `last_updated` is RFC 3339" is wrong. Normalise
      `_since` to the stored form (UTC, offset applied, six fractional
      digits) before binding; test cutoffs earlier the same day, with an
      offset, and with fractional seconds. Checked 2026-11-26: SQLite only —
      PostgreSQL casts `($1::text)::timestamptz`, and the other four ports
      have no `_since` path.

### Quality-improvement audit (Mistral Medium 3.5) — triage

A generic checklist, not source-verified by its author; several items are
already done or contradict settled decisions. Kept here only where they add
something.

- **Already done / superseded:** coverage measurement and thresholds
  (`fhir-sqlite/scripts/coverage.sh`, `bin/test-coverage`), shared-core gate
  over `gen/tests` (F-48, 2026-11-25), mutation testing as policy (`T11.10`),
  fuzzing (`fhir-sqlite/fuzz`), CI gates (`gates.yml`), comparison page
  (`COMPARISONS.md`), citation (`CITATION.cff`), pagination and `$export`
  (`fhir-loco`), PASETO auth (its "implement SMART" item is SV3.10's
  deliberate non-goal).
- **Rejected:** retry/circuit-breaker/rate-limit layers in the store
  libraries (`C0.17`: no server concerns in a port); translations and
  social-media accounts before the outreach prerequisites (`PM-70`–`PM-75`).
- [x] Machine-readable conformance: `CapabilityStatement` per-resource `searchParam`
      and `conditionalRead` are generated from `RelMap`, and
      `metadata_and_feature_support_doc_agree` checks `doc/fhir-feature-support.md`
      against `/metadata` so the two cannot drift (`tasks.md`, `U11a`).
- [~] Concurrency tests beyond PostgreSQL (row-lock / If-Match races) for
      each server port's live suite. *MySQL, MariaDB, SQL Server, and SQLite
      already cover torn reads (`db:R4.5`), version serialization (`H5.4`), and
      SQLite `If-Match`/conditional-create races; Oracle's
      `racing_writers_get_distinct_versions_and_a_verifiable_chain` (`H5.4`)
      was added on 2026-12-08 and awaits live Oracle execution. Row-lock
      `If-Match` / conditional-create races apply only to PostgreSQL and SQLite
      (the two ports implementing `put_audited` / `conditional_create_audited`).*
- [ ] Unit or integration test for the five live server-engine suites in CI
      is already required (`FHIR_<PORT>_REQUIRE_DB=1`); verify each job
      actually ran green on the last push before claiming it.
- [ ] Outreach items (awesome-rust, chat.fhir.org, JOSS) belong to
      `help/outreach/index.md`; add them there only after its prerequisites.

## `fhir` as a thin wrapper — 2026-12-22

- [x] Companion features on `fhir` (`R12.19`, `R12.20`); typed conversion moved
      to `fhir-core`; `fhir-fake` off the facade, with sorted keys in messages.
- [x] Release binaries built by `fhir-cli-release.yml`; `release-apt.py` and
      `release-brew.py` package what it attached (no order between them). Attach
      the bottles it writes to a release in the tap before pushing the formula.
- [ ] A shared `fhir-relational` crate for the mapping and generator code now
      copied in all six ports (`X15.1` would change from identical copies to
      one crate).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
