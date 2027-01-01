# Test and Local CI Optimization Specification

**Status:** active specification (2026-12-19). Defines the non-weakening rules, workspace dependency classification, execution tiers, `cargo-nextest` configuration, clean-room cache boundaries, and multi-mirror pre-push deduplication for the HL7® FHIR® Rust monorepo.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHALL NOT`, `SHOULD`, `SHOULD NOT`, `RECOMMENDED`, `MAY`, and `OPTIONAL` in this document are to be interpreted as described in RFC 2119 and RFC 8174.

Related documents: [Specification index](../../index.md), [Repository guide](../../../AGENTS.md), and [Databases conformance testing](../../databases/11-conformance-testing.md).

---

## 1. Repository Layout & Bottlenecks

Unlike single-workspace Rust repositories, `fhir-rust` has **no root `Cargo.toml`**. Nine independent Cargo workspaces live side by side (`fhir/`, `fhir-store/`, `fhir-axum/`, `fhir-sqlite/`, `fhir-postgresql/`, `fhir-mysql/`, `fhir-mariadb/`, `fhir-mssql/`, `fhir-oracle/`), plus repo-wide verification scripts in [`scripts/`](../../../scripts/) and the vendored static site in [`fhir-rust.github.io/`](../../../fhir-rust.github.io/).

Routine local verification previously suffered from four bottlenecks:

1. **Workspace-wide `fhir` compilation (`--workspace`):** running `cargo clippy --workspace --all-targets` in `fhir/` checks all 14 workspace crates (including `fhir-r2`..`fhir-r6` and `wiremock`/`reqwest`) in one pass (`92.92 s` real / `404.15 s` user CPU), whereas the default `r5` facade single-pass check finishes in `4.38 s` real.
2. **Serial unit tests under integration test-groups:** `fhir-axum/.config/nextest.toml` applies the `loco-scratch` (`max-threads = 1`) group to `package(fhir-axum)` to protect `target/test-scratch/` during request integration suites, which also serialized all 50 `--lib` unit tests (`31.16 s` real across three `RelMap::bundled` loads) even though `--lib` tests never touch `target/test-scratch/`.
3. **Full R5 SQLite schema install/upgrade in `--lib`:** `fhir-sqlite-store`'s `corrupted_schema_objects_surface_specific_read_and_audit_errors` takes `62.13 s` in unoptimized dev mode, dominating `fhir-sqlite`'s 112 `--lib` tests (`62.73 s` real total vs `25.94 s` for the other 111 tests).
4. **Uncoordinated multi-mirror pushes and docs-only runs:** `origin` pushes to several mirrors (now GitHub, GitLab and Codefloe), and docs/site/port-specific changes had no unified classifier or mirror-deduplicated pre-push hook.

---

## 2. Non-Weakening Invariants

- **No weakened compiler or test guards:** `-D warnings`, `[profile.release] overflow-checks = true`, `retries = 0` in all `nextest` profiles, `#![forbid(unsafe_code)]`, and all existing `scripts/check-*.sh` gates MUST remain intact.
- **No silent skips:** Any suite omitted from `--smoke` or `--changed` MUST be named in the terminal summary as deferred, and any `--full` gate lacking local prerequisites (e.g., an unset `FHIR_<PORT>_TEST_DSN` for a server database port) MUST record `SKIP` with its reason and exit non-zero (`exit 2`) unless `CI_ALLOW_SKIP=1` is set (`T11.12`).
- **Deferred checks stay enforced upstream:** Multi-release `fhir` feature matrices (`r2`, `r3`, `r4`, `r4b`, `r6`, `xml`, `client`), `fhir-sqlite`'s `corrupted_schema_objects_surface_specific_read_and_audit_errors`, integration/request suites, doctests, `rustdoc` (`-D warnings`), `check-doc-examples.sh`, `check-cross-port-conformance.sh`, `check-tutorial-runs.sh`, `check-tutorial-server.sh`, `cargo-deny`, MSRV, fuzzing, and live database port suites remain enforced in `--fast`, `--full`, and GitHub Actions CI ([`.github/workflows/gates.yml`](../../../.github/workflows/gates.yml) and per-family `*-ci.yml` workflows).

---

## 3. Execution Tiers & `nextest` Configuration

| Tier | Entry point | Scope | Stop behaviour |
| --- | --- | --- | --- |
| Pre-push | [`.githooks/pre-push`](../../../.githooks/pre-push) | Classifies `remote_sha..local_sha` via [`bin/ci-changes`](../../../bin/ci-changes); runs `bin/ci-local` (`CI_PRE_PUSH_MODE=changed\|smoke\|fast\|full\|off`, default `changed`) with 4-mirror SHA-256 stamp deduplication; refuses a ref with new content whose commit is not the checked-out one, since the gates test the checked-out files | Fail-fast in `--smoke` |
| `--changed [BASE]` | [`bin/ci-local`](../../../bin/ci-local) `--changed [BASE]` | Inspects uncommitted worktree when dirty, else `HEAD~1..HEAD`, else `BASE..HEAD` + worktree; docs/site-only changes run 0 Cargo invocations | Fail-fast (`--keep-going` overrides) |
| `--smoke` | `./bin/ci-local --smoke` (`make smoke`) | Stage 1: fast `scripts/check-*.sh` gates, `bin/test-ci-local`, and `cargo fmt --all --check`; Stage 2: single-pass `cargo clippy ... -- -D warnings`; Stage 3: `--lib` unit suites via `cargo nextest --config-file .config/nextest.toml --profile smoke` | Fail-fast (`--keep-going` overrides) |
| `--fast` | `./bin/ci-local --fast` (`make ci-fast`) | Adds script self-tests (`test-check-no-saturation.sh`, `test-check-published-match.sh`), `fhir/bin/check-llms`, multi-release `fhir` clippy, full non-DB workspace tests (honoring workspace `.config/nextest.toml` `live-db`/`loco-scratch` groups), doctests, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` | Keep-going (`--fail-fast` overrides) |
| `--full` | `./bin/ci-local --full` | Adds `check-doc-examples.sh`, `check-cross-port-conformance.sh`, `check-tutorial-runs.sh`, `check-tutorial-server.sh`, multi-release `fhir` feature tests, and live server DB tests when `FHIR_<PORT>_TEST_DSN` is set | Keep-going (`--fail-fast` overrides) |

The root [`.config/nextest.toml`](../../../.config/nextest.toml) defines `[profile.default]` (`fail-fast = false`, `retries = 0`, `slow-timeout = { period = "60s" }`), `[profile.ci]` (`retries = 0`, `fail-fast = false`, `slow-timeout = { period = "60s" }`), and `[profile.smoke]` (`fail-fast = true`, `retries = 0`, `status-level = "fail"`, `final-status-level = "slow"`). When `CARGO_NEXTEST=0` or `cargo-nextest` is absent, `bin/ci-local` falls back to `cargo test`.

---

## 4. Clean-Room Compiler Wrapper Handling

By default (`CI_KEEP_CACHE` unset), `bin/ci-local` strips `kache/shims` from `PATH`, unsets `RUSTC_WRAPPER`, `CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER`, and `CC_KNOWN_WRAPPER_CUSTOM`, and unsets `CC`, `CXX`, `HOST_CC`, and `HOST_CXX` only when their existing value references `kache`. Setting `CI_KEEP_CACHE=1` preserves the caller's compiler cache environment.

---

## 5. Change Classification & Fan-Out Rules

[`bin/ci-changes`](../../../bin/ci-changes) classifies changed paths (`--stdin`, `--base REF`, or dirty worktree + untracked files) into `rust`, `crates`, `docs`, `site`, `scripts`, and `ci` from the actual `Cargo.toml` path-dependency graph:

- `fhir-axum/` -> only that single workspace.
- `fhir-<engine>/` -> `fhir-axum` and that port (`fhir-axum` path-depends on every port's `-map` and `-store`).
- `fhir/` -> `fhir fhir-axum` (`fhir-axum` dev-depends on `../fhir`).
- `fhir/doc/fhir-specifications/` -> those two and all 6 database ports, which generate their maps from the definitions and test against them.
- `fhir-store/` -> `fhir-store` plus all 6 database ports and `fhir-axum`.
- `doc/fhir-feature-support.md` -> `docs=true`, `rust=true`, `crates='fhir-axum'` (read by `CapabilityStatement` tests).
- `fhir/README.md`, `fhir/fhir-r*/README.md` -> `docs=true`, `rust=true`, `crates='fhir'` (`include_str!` doctests).
- All other Markdown, `spec/`, `doc/`, `llms.txt`, `llms.json`, `fhir-rust.github.io/`, and crate `CHANGELOG.md`/`spec/`/`book/` files -> `rust=false`, **0 Cargo invocations**.
- `rust-toolchain.toml` or any unclassified path -> conservative catch-all across all 9 workspaces.

---

## 6. Multi-Mirror Pre-Push Deduplication

[`.githooks/pre-push`](../../../.githooks/pre-push) (installed via [`bin/install-hooks`](../../../bin/install-hooks) or `make install-hooks`) avoids running identical checks four times across `origin`'s four mirror push targets:

1. It computes a SHA-256 fingerprint over `(CI_PRE_PUSH_MODE, CI_ALLOW_SKIP, CI_KEEP_CACHE, CARGO_NEXTEST, HEAD, git diff --binary HEAD, git status --porcelain=v1 -z --untracked-files=all, and untracked file contents/modes/symlinks)`.
2. On pass, it writes the fingerprint and verified targets to `$(git rev-parse --git-dir)/ci-local-pre-push.stamp`.
3. Consecutive mirror pushes with the same fingerprint and covered targets exit `0` immediately; an older mirror lagging behind runs only the missing delta crates; any failure removes the stamp. `CI_PRE_PUSH_NO_CACHE=1` forces a fresh run, and `CI_PRE_PUSH_DRY_RUN=1` prints the planned targets.

[`bin/test-ci-local`](../../../bin/test-ci-local) exercises `bin/ci-changes` across single ports, shared `fhir/`/`fhir-store/`, docs-only zero-Cargo skips, `bin/ci-local --list`, and an isolated 4-mirror temporary repository.

---

## 7. Measured Baseline vs `--smoke` / `--changed` Timings

Measured on macOS (`arm64`, 16 CPUs, warm `target/` artifacts, clean-room `kache` disabled) on 2026-12-19 using `/usr/bin/time -p`:

| Command / Slice | Baseline | Optimized (`--smoke` / `--changed`) | Notes |
| --- | --- | --- | --- |
| `fhir` clippy | `92.92 s` real / `404.15 s` user (`--workspace`) | `4.38 s` real / `5.52 s` user (`--all-targets` default facade; `0 s` cached in `--smoke`) | Multi-release matrices deferred to `--fast` / CI |
| `fhir-axum --lib` | `31.16 s` real / `29.93 s` user (serialized by `loco-scratch`) | `13 s` in `--smoke` (parallel under root `.config/nextest.toml`) | Request suites stay serialized in `--fast` |
| `fhir-sqlite --lib` | `62.73 s` real / `149.87 s` user (all 112 tests) | `25.94 s` real / `91.78 s` user (111 tests; `24 s` in `--smoke`) | `corrupted_schema_objects` (`62.13 s`) deferred to `--fast` |
| `./bin/ci-local --crate fhir-mssql --smoke` | — | `19.30 s` real / `36.02 s` user / `2.19 s` sys | 10 gates (0 skipped) |
| `./bin/ci-local --crate fhir --smoke` | — | `11.08 s` real / `10.90 s` user / `2.69 s` sys | 10 gates (0 skipped) |
| `./bin/ci-local --changed` (scripts/config only) | — | `12.25 s` real / `9.02 s` user / `5.34 s` sys | 10 repo gates, 0 Cargo invocations |
| `./bin/ci-local --smoke` (all 9 workspaces) | — | `120.21 s` real / `276.29 s` user / `20.54 s` sys | 37 gates (0 skipped) |

---

## 8. Deferred Work

- `--fast` and `--full` end-to-end wall-clock runs across all 9 workspaces and live server containers (`fhir-postgresql`, `fhir-mysql`, `fhir-mariadb`, `fhir-mssql`, `fhir-oracle`) remain governed by hosted CI and per-port `scripts/db.sh` workflows.
- Optimizing `RelMap::bundled("r5")` asset deserialization under `dev` builds (`12–13 s` per port in `*-gen::assets::tests`) is unattempted.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
