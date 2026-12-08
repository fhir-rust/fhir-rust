# Test automation performance audit

7 December 2026

Start with the SQLite round-trip fixture. Six existing tests ran in **4.46 seconds instead of 112.20 seconds** when they shared a decoded map and each installed only the tables it exercised. For faster pull-request feedback, trial a cheaper build profile for the model corpus and correct the fuzz build cache. Each of those jobs spent tens of minutes compiling in a successful hosted run.

## 1. Reduce SQLite setup per test

Six R5 column-type tests use only Patient and Observation. Their shared helper reads and decompresses the R5 relational map and installs the full schema in a fresh database for every test. A neighboring history test already limits its schema to those two resource types. [Round-trip fixture](../../../fhir-sqlite/crates/fhir-sqlite-store/tests/main/roundtrip_types.rs#L41) · [History fixture](../../../fhir-sqlite/crates/fhir-sqlite-store/tests/main/history_page.rs#L30)

| Fixture used by the six tests | First run | Second run | Mean |
| --- | ---: | ---: | ---: |
| Decode and install the full map per test | 111.83 s | 112.56 s | 112.20 s |
| Decode per test, install Patient and Observation | 21.72 s | 21.74 s | 21.73 s |
| Decode and narrow once per process, install both resources per test | 4.37 s | 4.55 s | 4.46 s |

I timed a temporary harness using the existing assertions and checkout libraries at `06c3fc3`, on Apple Silicon with Rust 1.100.1. Each timing covered a prebuilt test binary running serially with a fresh on-disk SQLite database for each test. All six passed in every run. The seventh test in the module uses its own R3/R4 fixture and was filtered out of every timing. The roughly 25× improvement applies to these six tests. For scale, one hosted run spent 551.40 seconds in the 89-test debug integration binary and 524.94 seconds in its release counterpart. [Hosted debug run](https://github.com/fhir-rust/fhir-rust/actions/runs/47801968346/job/146570040531) · [Hosted release run](https://github.com/fhir-rust/fhir-rust/actions/runs/47801968346/job/146570040425)

Implement the two-resource fixture in this module with a `OnceLock<Arc<RelMap>>` for the immutable map. Keep database creation, schema installation and store calls per test. Verify all seven tests with assets present, then compare the whole integration binary under normal CI parallelism. Extend the technique to other fixtures only after checking which tables their assertions require. Full-schema initialization, migration and backup tests still need their full fixtures. The map cache pays off when tests share a libtest process. Under nextest, each test starts its own process.

## 2. Compile the model corpus in a cheaper profile

The four-release corpus job spent **27m 51s building** its release binary and **2.41s executing** all eight selected tests. Cargo built the entire `main` integration target with thin LTO before libtest applied the four module filters. This job offers a direct way to improve feedback while retaining the full official example corpus. [Hosted corpus log](https://github.com/fhir-rust/fhir-rust/actions/runs/47783387775/job/146507523776) · [Workflow command](../../../.github/workflows/fhir-ci.yml#L604) · [Release profile](../../../fhir/Cargo.toml#L223)

Trial the following from `fhir/` after the existing fetch steps. Keep the single compiler job because the workflow records a previous memory failure with concurrent model builds.

```sh
CARGO_BUILD_JOBS=1 cargo test --locked --features "r3 r4 r4b" --test main -- \
  roundtrip_r5_examples:: roundtrip_r4_examples:: \
  roundtrip_r4b_examples:: roundtrip_r3_examples:: --nocapture
```

Compare cold and warm builds on the same hosted runner class. Record peak memory, build time, test time and the per-release example and allowlist counts. Adopt the change if the same corpus executes and total time falls. If optimized execution is required, trial a corpus-specific profile with LTO disabled.

## 3. Cache the instrumented fuzz build where Cargo writes it

The model fuzz jobs configure the cache for `fhir/target`. Their logs show the executable under `fhir/fuzz/target/x86_64-unknown-linux-gnu/release/`. On the same pull request, the JSON target compiled for **31m 54s** and the XML target for **14m 51s**. Each fuzzer then ran for 121 seconds. [JSON job](https://github.com/fhir-rust/fhir-rust/actions/runs/47783387775/job/146507523815) · [XML job](https://github.com/fhir-rust/fhir-rust/actions/runs/47783387775/job/146507524072) · [Push configuration](../../../.github/workflows/fhir-ci.yml#L512) · [Scheduled configuration](../../../.github/workflows/fhir-ci.yml#L559)

Point the cache at the fuzz workspace, or set an explicit target directory shared by the cache and cargo-fuzz. Compare two successive eligible runs with the same nightly, lockfile, features and instrumentation. Check which compiled dependencies the cache actually retains, its transfer time and Cargo's rebuild time. Keep both targets, seeds and the existing 120-second and 300-second fuzz budgets. The compile times measure the opportunity. The recoverable portion still needs a hosted trial.

## 4. Skip broad disk cleanup in lightweight security jobs

Across nine security matrix jobs, deleting preinstalled runner tools took **19m 24s of 23m 05s aggregate job time** (84%). The jobs ran concurrently, so the 19m 24s measures runner consumption. Try running these dependency checks without the cleanup step and record minimum free space, longest job duration and aggregate runner time. Start with this workflow because the measured jobs used warm tooling. Retain cleanup in disk-heavy model builds until those jobs have their own measurements. [Hosted security matrix](https://github.com/fhir-rust/fhir-rust/actions/runs/47804994594) · [Cleanup step](../../../.github/workflows/fhir-security.yml#L77)

## 5. Run the default model doctests once

The R5 matrix row runs bare `cargo test`, which includes the root package's doctests, then immediately runs `cargo test --doc` for that same package. The second step took **36 seconds** in the sampled pull request. Remove that step after confirming the first command reports the same doctests. Keep the separate `fhir-core` package and feature coverage. [R5 job](https://github.com/fhir-rust/fhir-rust/actions/runs/47783387775/job/146507523911) · [Matrix and commands](../../../.github/workflows/fhir-ci.yml#L91)

The SQLite fixture was the only change timed locally. Hosted timings above came from completed workflow logs. Whole-suite SQLite savings, hosted profile and cache savings, and live database port timings remain unmeasured.
