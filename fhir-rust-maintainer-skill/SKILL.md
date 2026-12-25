---
name: fhir-rust-maintainer-skill
description: Maintain the fhir-rust monorepo - the spec-driven workflow, shared-core changes that must land across all six database ports at once, the root gate scripts, per-crate release and published-match rules, tasks/plan/audit tracking and repo-specific traps. Use when fixing, extending, reviewing or releasing anything in fhir/, fhir-store/, the six fhir-<engine> ports or fhir-axum/. For using the crates as a dependency or explaining FHIR® concepts, see fhir-skill.
---

# fhir-rust-maintainer-skill - changing this repository

Use the checklists in `references/` for the step-by-step work: [shared-core](references/shared-core-checklist.md), [spec change](references/spec-change-checklist.md), [verification commands](references/verification-commands.md), [pre-commit](references/pre-commit-checklist.md). Documentation changes go straight to [`../agents/documentation.md`](../agents/documentation.md) (its F-01/F-08/F-16 substitution trap is the point).

Task-oriented layer over the canonical docs. Do not restate them; read them.
Spec says what must be true; `AGENTS.md` says how to work; when they conflict the spec wins.

## Read first, in order

1. `AGENTS.md` (root): five rules, four families, commit conventions. `CLAUDE.md` adds agent-harness traps.
2. The one matching topic file in `agents/`: `spec-workflow.md`, `rust.md`, `testing.md`, `databases.md`, `documentation.md`, `security.md`, `release.md` (index in `agents/index.md`).
3. `spec/index.md` (root of all specs). Database family: `spec/databases/` (conformance in `00-conformance.md`, `conformance-matrix.md`, `audit.md` with F-numbers, dialect/portability in `15-portability-and-dialects.md`). Model: `fhir/spec/index.md` + `fhir/AGENTS.md`. Server: `fhir-axum/spec/index.md` (SV ids) + `fhir-axum/AGENTS.md`. Each port also has `spec/14-<engine>-dialect.md` annexes and its own `AGENTS.md`.

## Layout

- `fhir/` model workspace (members `fhir-core`, `fhir-r1`..`fhir-r6`, name reservations `fhir-r7`..`r10`, `fhir-derive-macros`); `fhir-store/` shared library; `fhir-{postgresql,sqlite,mysql,mariadb,mssql,oracle}/` each its own workspace with `crates/*`, `book/`, `scripts/db.sh`; `fhir-axum/` server.
- Root: `scripts/` gates, `bin/` (`ci-local`, `ci-changes`, `install-hooks`, `test-ci-local`, `make-ci-minimum-supported-rust-version`, `make-github-pages`, `test-benchmarks`, `test-coverage`), `Makefile` (targets: `smoke`, `test-changed`, `ci-fast`, `test-ci-local`, `install-hooks`, `github-pages`, `ci-minimum-supported-rust-version`, `test-benchmarks`, `test-coverage`), `doc/`, `audits/`, `fhir-rust.github.io/` (site), `plan.md`, `tasks.md`, `llms.txt`/`llms.json`.
- There is no root Cargo workspace: build and test inside each crate directory (`cd fhir-sqlite && cargo test`).

## The five rules (from AGENTS.md, as actions)

1. Normative text lives once, at `/spec/databases`; never copy a section into a port.
2. A shared-core change (`shred.rs`, `reconstruct.rs`, `fold.rs`, `canon.rs`, `model.rs`, `value.rs`, `error.rs`, `gen/`) is ONE commit across all six ports. Gate it: `./scripts/check-shared-core.sh --diff`.
3. A dialect difference is a numbered `M14.x` departure in that port's annex.
4. Never claim a conformance level not earned - check the conformance matrix.
5. State what you did not verify (skipped test, unset DSN, untried engine) in the commit message.

## Commands

```sh
cd fhir-<engine>            # or fhir/, fhir-store/, fhir-axum/
cargo build && cargo test   # passes with no database; proves little for ports
scripts/db.sh up && scripts/db.sh test    # the real gate for a port (live engine in a container)
cargo clippy --all-targets -- -D warnings && cargo fmt --check

# repo root gates and local CI
./bin/ci-local --changed                # scoped smoke run for modified paths
./bin/ci-local --smoke                  # fast repo gates, fmt, clippy, --lib tests
./scripts/check-shared-core.sh --diff   # six-port identity of shared files (130 files)
./scripts/check-cross-port-conformance.sh
./scripts/check-doc-examples.sh         # doc samples compile/match
./scripts/check-doc-links.sh            # relative markdown links and anchors
./scripts/check-readme-versions.sh      # documented dependency versions select this tree's crates
./scripts/check-tutorial-runs.sh        # tutorial 1/3/4/5 + recipes executed
./scripts/check-tutorial-server.sh      # tutorial 7 executed against fhir-axum
./scripts/check-forbid-unsafe.sh
./scripts/check-trademarks.sh           # HL7(R)/FHIR(R) fair use
./scripts/check-tags.sh                 # tag naming (TG1.x)
./scripts/check-site-sync.sh
./scripts/check-published-match.sh [--diff]   # slow; needs CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow
make ci-minimum-supported-rust-version  # MSRV (1.98) and next release, all workspaces
make test-coverage WORKSPACE=all        # cargo-llvm-cov, 97-99% line floors; ports need scripts/db.sh up
```

Integration tests are folded: one `tests/main.rs` per crate, modules at `tests/main/<stem>.rs`
wired with `#[path]`. Run one with `cargo test --test main -- <module>::`. In `fhir-axum`,
stateless suites (`config`, `terminology_identity`) and `requests` live in `tests/main.rs`;
the eleven `OnceLock`-initializing suites (`mount.rs` and the ten `app::boot` binaries,
including `live_backend`) remain separate because `STORES`, `VERIFIER`, and `TERMINOLOGY`
are process-lifetime `OnceLock`s.
A new test file needs a `mod` line, and in a port's gen crate an entry in `GEN_TESTS` in `scripts/check-shared-core.sh`.

## Release and versioning

- Each port/crate versions independently (`W16.11`); read current versions from `Cargo.toml` (e.g. `fhir` 4.2.x, `fhir-store` 0.3.x, `fhir-axum` 0.4.x), not from docs.
- The gate that matters most (`O10.11`): a published version must match the source that claims it. Adding/moving a `tests/` file changes the packaged crate - bump the version instead of editing toward the published copy.
- Trusted publishing, tags and publishing history: `agents/release.md`, `spec/publishing.md`, `spec/trusted-publishing`, `spec/git-tags-name-published-versions`. Per `AGENTS.md`, ask before pushing.
- Cross-cutting policies each have a spec dir under `spec/` (rust-checked-arithmetic, rust-msrv-n-minus-2, licenses, dependabot, llms-json-and-llms-txt, professionalization, agent-skills).

## Tracking

`plan.md`/`tasks.md` at root and per crate; audit findings are F-numbers in `spec/databases/audit.md` (close a finding only by fixing the thing, say `closes F-NN`). Never tick a `tasks.md` box without checking the conformance matrix (F-27 history). Reference requirement ids in commits, e.g. `fix(sqlite): fold NFD before lowercase (L4)`.

## Traps

- `grep` hits the same string six times; scope to one port.
- `R4.x` exists in both `fhir/spec/04-resources.md` and `spec/databases/04-...`; cite qualified (`db:R4.2`, `model:R4.2`).
- `fhir-store` is a library, not the HTTP server (that is `fhir-axum`).
- README/doc text-substitution across ports (F-01/F-08/F-16): never rename an engine while keeping another engine's claims.
- `fhir/fhir.md` is ~22 MB generated (distinct from root `llms.txt`, ~6.6 KB); it is excluded from the `fhir` package `include` list.
- Never real patient data anywhere. Mark HL7®/FHIR® with the registered mark and disclaimer (run the trademark script).
- These skills are the repo-root folders `fhir-skill/` and `fhir-rust-maintainer-skill/` (requirement: `spec/agent-skills`); keep them consistent with each other.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
