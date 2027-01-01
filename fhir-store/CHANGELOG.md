# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

This file did not exist before 2026-08-29: this crate was extracted from
~860 duplicated lines across the six database ports (**F-45**) and had never
had a changelog of its own. It starts here rather than being backfilled,
since the extraction predates this file and reconstructing that history
would be guessing at dates this crate itself has no record of.

## 0.6.0 — 2027-01-01

- **Breaking:** `chain::preimage` takes an `Envelope` (actor, actor source,
  client, request id, reason), and `AuditRow` carries it in `by`.
- The history pre-image has a new version, which covers every audit column,
  length-prefixed (`M3.16`). Rows written before still verify, with
  `preimage_v1`.
- A program built on 0.5 or earlier reports rows written by 0.6 as breaks, so
  upgrade every writer and verifier together.

Also contains what was prepared as 0.5.2, which was not published:

## 0.5.2 — not published

- `search::range_pred`, the predicate of a quantity search on a `Range`
  (`P6.1b`, F-251).
- The number prefixes `sa` and `eb` are accepted, as "above" and "below"
  (`P6.1b`).
- A reference with more than `Type/id`, such as `Patient/p1/_history/2`, is
  matched by its whole text (`P6.2j`, F-267).

## 0.5.1 — 2026-12-27

- Added shared history page allocation and microsecond cutoff helpers
  for the database stores (`P6.2h`, `P6.3`).

## 0.5.0 — 2026-12-26

- **Breaking (MSRV):** raised `rust-version` from `1.98` to `1.99` (`RV1.1`,
  `RV1.6`, following Rust stable `1.101.0`).
- Updated `Cargo.lock` (`block-buffer 0.12.3`, `cc 1.16.0`, `libc 0.2.192`,
  `proc-macro2 1.0.112`).

## 0.4.2 — 2026-12-25

- One more test, of the values a date search binds at the end of the year 9999
  (**F-212**). No change in behaviour.

## 0.4.1 — 2026-12-24

- **Documentation:** the README names the current version (**F-223**).
- More tests of search values and re-signing refusals (**F-212**). No change in
  behaviour.

## 0.4.0 — 2026-12-23

- **Breaking:** `Got` and `PutOutcome` gain `last_updated`, the stored time of
  the version, so that a server can report it (`fhir-axum SV2.21a`).
- **Added:** `chain::{MacCounts, ResignPolicy, ResignRefused}`, with which
  `resign_history` states how many unsigned rows its caller accepts
  (`M3.16d`).
- **Added:** `search::{date_range_utc, date_range_ymd, endless_range_pred,
  YEAR_10000}`. A range to the end of 9999 has no upper bound, so its last day is
  found (**F-211**). `date_bounds_utc` and `date_bounds_ymd` are deprecated.

## 0.3.9 — 2026-12-10

- **Fixed** (**F-162**, `M3.16b`, `M3.16d`): `KeyRing` now tracks `has_signing`
  separately so rings holding only retired keys (`from_files(None, &retired)` or
  `<PREFIX>_CHAIN_KEYS_RETIRED` without `<PREFIX>_CHAIN_KEY`) verify old rows
  while returning `None` from `signing()`, never signing new rows with a retired
  key.
- **Tests:** added safe subprocess `KeyRing::from_env` integration test
  (`keyring_from_env_loads_signing_and_retired_keys_in_subprocess`) covering
  signing + retired + malformed hex env vars (`96.40%` line coverage).
- **Changed:** pinned `serde_json` dependency floor to `1.0.157`
  (`RUSTSEC-2026-0649` / `-0650`) and updated lockfile to `serde 1.0.230`.
- **Docs:** updated remaining references from `fhir-loco` to `fhir-axum` in crate
  docs and guides.

## 0.3.8 — 2026-12-06

Adds `search::split_or_escaped`, `search::split_pipes` and `search::unescape`
(`P6.2g`, **F-150**). `split_or` is unchanged.

## 0.3.7 — 2026-12-03

Adds `search::split_or`, which splits a comma-separated search value and honours the `\,` and `\\` escapes (`P6.2b`).

Adds `search::cursor_comparison`, the one rule for which sorts a page cursor can follow (`P6.3a`, F-122), and `search::date_step_micros`. `date_bounds_utc` now ends a timestamp's range one unit of its written precision after its start, not always one second (`P6.2e`, F-124), clamping at the end of year 9999.

## 0.3.6 — 2026-11-30

The single copy of engine-agnostic search helpers (`search`: date bounds, number precision, LIKE escaping) now lives here instead of six drifting copies, and `chain` gains hex helpers, `zeroize` for key material and a stricter key-id check. 0.3.5 (bumped without an entry) carried the test-folding repackaging.

## 0.3.4 — 2026-11-27

`ChainKey::from_env` treats a key or key-id variable that is set but not valid Unicode as an error, never as absent (RCA-IN-4): previously an unusable key silently weakened the chain to unkeyed. Licence expression gains `OGL-UK-3.0` and `CC-BY-SA-4.0`; MSRV 1.98; `thiserror` dropped; release builds keep overflow checks. Version bump to clear O10.11: the tree had diverged from published 0.3.3.

## 0.3.3 — 2026-10-16

Maintenance release. `hmac` 0.13 / `sha2` 0.11 (the chain MAC now imports `KeyInit` for `new_from_slice`, as `hmac` 0.13 requires; output is byte-identical), `sha3` 0.12, `getrandom` 0.4; lockfile refresh.

## 0.3.2 — 2026-09-04

Same class of gap as 0.3.1, one version later: a repo-wide documentation
audit corrected `README.md`'s dependency example from `fhir-store = "0.3.0"`
to `"0.3.1"` — accurate against the source tree, but the *published* 0.3.1
artifact still carries the old `"0.3.0"` line, since crates.io versions are
immutable. `check-published-match.sh` caught it on the next hosted run
(O10.11), exactly as designed. Released as a patch, no other source change,
to ship the corrected line. No source change beyond `README.md` and this
entry.

## 0.3.1 — 2026-09-02

`AGENTS.md` and `CLAUDE.md` added since 0.3.0 published; `README.md`'s own
dependency example was already corrected to `fhir-store = "0.3.0"`
locally but never republished. Released as a patch: `O10.11` requires
the published version to match its source, and this is exactly the gap
`check-published-match.sh` closed the same day (F-98/F-102) — this
release is verified against the *fixed* gate, not the one that missed
it. `cargo fmt`/`clippy -D warnings` clean; `cargo deny` advisories ok;
full test suite (14 tests, the audit hash chain) green.

## 0.3.0 — 2026-08-29

**MSRV declared for the first time: 1.96.** `RV1.4` was unmet here until now
— the six ports promised 1.90 and CI built on exactly that toolchain, but
this crate's own floor had never been measured. Measured against 1.96 (the
current `RV1.1` ceiling, spec `spec/rust-msrv-n-minus-2/`) with `cargo +1.96
check --all-targets --workspace --locked` before being written down, per
`RV1.5`. CI gained a matching `msrv` job (`.github/workflows/fhir-store-ci.yml`).
