# SNOMED CT® `$expand` ten-member paging benchmark

**Date:** 2026-12-09
**Scope:** [spec/lessons/ferrohealth/tasks.md](tasks.md#performance-evidence) Task 6 (`count=10` at `offset=0` and late valid offset across two deterministic hierarchy sizes).

## Environment and reproduction

- **Revision:** `e1863fb` (`main`, plus working-tree changes in `fhir-axum` and docs)
- **Machine:** Apple M4 Max (`arm64`, 128 GiB RAM, macOS 27.2.1)
- **Toolchain & profile:** `rustc 1.100.1 (20ddd0171 2026-11-25)`, `--release --locked`
- **HTTP mount:** R4 over `fhir-sqlite` (narrowed `CodeSystem`/`ValueSet` `RelMap`), PASETO v4 bearer authentication, US English Preferred language refset (`900000000000509007`)
- **Synthetic fixture:** Deterministic 10-ary inferred `IS_A` hierarchy rooted at `138875005`, where every concept carries one FSN, one Preferred Synonym, and one `ModuleDependency` (`900000000000207008 -> 900000000000012004`) snapshot row

Reproduce all measurements offline with:

```sh
cargo test --manifest-path fhir-axum/Cargo.toml --release --locked \
  --test terminology_bench measure_ten_member_expansion_across_two_hierarchy_sizes \
  -- --ignored --nocapture
```

Before recording timings at each size, the harness verifies HTTP `200`, typed HL7® FHIR® `R4` `ValueSet` validation (`fhir::validate::Validate`), `expansion.total == N`, `expansion.offset`, and exact `(code, display)` equality of all 10 entries against the sorted expected tree at both `offset=0` and `offset=N-10`.

## Measured results

Memory figures come from `/usr/bin/time -l` on isolated child processes (baseline `terminology_bench` binary without loaded RF2 or HTTP router: `8.05 MiB` max RSS, `3.38 MiB` peak footprint). Each warmed latency cell reflects `60` measured iterations following `10` warmups (`5` iterations for cold load).

| Metric | `2,000` concepts | `20,000` concepts | Ratio (`20k / 2k`) |
| --- | --- | --- | --- |
| Cold RF2 load — min / median / mean | `4.92 ms` / `4.96 ms` / `5.14 ms` | `44.49 ms` / `45.05 ms` / `45.59 ms` | `9.08×` (median) |
| Load-only max RSS (delta above `8.05 MiB` baseline) | `12.80 MiB` (`+4.75 MiB`) | `40.81 MiB` (`+32.77 MiB`) | `6.90×` (delta) |
| Load-only peak footprint (delta above `3.38 MiB` baseline) | `7.67 MiB` (`+4.30 MiB`) | `35.70 MiB` (`+32.33 MiB`) | `7.52×` (delta) |
| Full HTTP server max RSS / peak footprint | `55.34 MiB` / `42.02 MiB` | `105.28 MiB` / `99.19 MiB` | `+49.94 MiB` RSS |
| `offset=0`, direct `snomed::fhir::expand` min / med / p95 | `88.5 µs` / `103.4 µs` / `121.5 µs` | `844.1 µs` / `1,061.6 µs` / `1,141.8 µs` | `10.27×` (median) |
| `offset=0`, full HTTP `oneshot` min / med / p95 | `145.6 µs` / `158.5 µs` / `181.4 µs` | `1,043.0 µs` / `1,164.9 µs` / `1,353.2 µs` | `7.35×` (median) |
| `offset=N-10`, direct `snomed::fhir::expand` min / med / p95 | `89.5 µs` / `99.2 µs` / `117.3 µs` | `891.7 µs` / `1,061.1 µs` / `1,176.7 µs` | `10.70×` (median) |
| `offset=N-10`, full HTTP `oneshot` min / med / p95 | `150.2 µs` / `164.8 µs` / `201.0 µs` | `1,007.9 µs` / `1,181.9 µs` / `1,268.9 µs` | `7.17×` (median) |

## Cost attribution and optimization decision

1. **Page offset has negligible effect (`offset=0` vs `offset=N-10`).**
   `99.2 µs` vs `103.4 µs` at `2,000` concepts and `1,061.1 µs` vs `1,061.6 µs` at `20,000` concepts lie within measurement noise. `snomed::fhir::expand` traverses all `descendants(138875005)` into a `HashSet<SctId>`, collects and sorts all `N` identifiers to compute `total` and deterministic page order, and performs display lookups only on the `10` sliced entries (`filtered[offset..end]`).
2. **Evaluation in `snomed-fhir` dominates growth as the hierarchy scales; HTTP overhead is nearly fixed.**
   The HTTP router, PASETO v4 verification, Tokio `spawn_blocking` dispatch, `ValueSet` construction (`uuid::Uuid::new_v4()` + `jiff::Timestamp::now()`), and JSON response body generation add roughly `55–66 µs` at `2,000` concepts (`158.5 - 103.4`) and `103–121 µs` at `20,000` concepts (`1,181.9 - 1,061.1`). At `20,000` concepts, direct `snomed::fhir::expand` accounts for **~90 %** of total HTTP request latency and scales ~10× for a 10× hierarchy increase.
3. **Decision.**
   Do **not** add caching or custom indexes inside `fhir-axum` now (`~1.17 ms` median HTTP request latency at `20,000` concepts, `~45 ms` cold load, `+32.8 MiB` RSS). If a future workload loads a full international edition (~370,000 concepts) and requires faster paged `$expand` under concurrency, investigate **`snomed-fhir` / `snomed-store`** (for example cached pre-sorted concept vectors or bitmap hierarchy closure) rather than the RF2 loader or `fhir-axum`'s HTTP layer.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
