# Benchmarks

**This page was `fhir-postgresql`'s, with the crate name substituted in two of
five places** (audit **F-64**). The install-time and load-benchmark numbers
below were `fhir-postgresql`'s own measurements, presented as this port's —
including a load test that belonged to PostgreSQL, and a claim of
"staged-schema install" this port does not do (**F-27** already found the
second half of that same substitution, in `tasks.md`).

## Schema scale

See the [counts from the shipped map assets](../../BENCHMARKS.md#shipped-relational-maps).
The map counts exclude tables added by the database-specific DDL.

`SqliteStore::init` executes schema DDL and metadata inserts in one
immediate transaction. A failure rolls back that transaction. The December 9
benchmark below measured a full R5 install at 6.174 seconds.

## Search compilation (M3)

- R5: **1,823 of 1,972 SearchParameters compiled (92.4%)**, counted in the
  shipped map asset on 2026-12-10 (an earlier 94.8% included 51 that dropped a
  `where()` restriction, **F-38**); every
  uncompiled parameter records its reason in the map asset (composites,
  specials, exists()-style expressions).

## Round-trip correctness (R4.2)

- In memory, `corpus::roundtrip_full_corpus` on 2026-12-28 reconstructed
  7,044 original resources under normal write rules. It checked 354 more
  with minimum cardinality disabled and one with a shortened ID after
  verifying each refusal. [Breakdown by release](../../BENCHMARKS.md#in-memory-example-results).
- **No live corpus round-trip benchmark exists for this port.** The 101s/13ms
  figure this page carried was `fhir-postgresql`'s own `live.rs` result.
  `fhir-sqlite` has no equivalent harness — its live suite tests correctness
  (`concurrency.rs`, `redaction.rs`, `upgrade.rs`), not throughput.

## Bulk load, reads, audit verify, and `EXPLAIN QUERY PLAN` (`T11.5`, `T28`, `PM-72`)

**Apple M4 Max (`arm64`, macOS 27.2.1), `rustc 1.100.1`, bundled SQLite 3.54.1,
release profile, 2026-12-09 (base `b633f92`).** Reproduced with:

```sh
FHIR_SQLITE_BENCH=10000 cargo test --manifest-path fhir-sqlite/Cargo.toml \
  --release --locked -p fhir-sqlite-store --test main bench:: -- --nocapture
```

- **Full R5 install and drop (`158` resources, `7,520` map tables):**
  `store.init` in **`6.174 s`**; `store.drop_schema` in **`0.015 s`**.
- **Single-commit writes (`synchronous=FULL`, `SHA-256` + `SHA3-256` hash chain):**
  `1,000` `store.put` calls in **`0.221 s`** (**`4,533.1 resources/s`**,
  `median 0.18 ms`, `p95 0.26 ms`).
- **Batched atomic transactions (`100` resources per `BEGIN IMMEDIATE`):**
  `9,000` resources via `store.transact` in **`0.416 s`** (**`21,636 resources/s`**).
- **Multi-table reconstruction (`store.get`, `500` reads — `250` `Patient` + `250` `Observation`):**
  `min 189.5 µs`, **`median 474.3 µs`**, **`p95 573.5 µs`**, `mean 374.4 µs`.
- **Hash-chain verification (`store.verify_audit`, `10,000` history rows):**
  **`15.7 ms`** (**`636,563 rows/s`**, `0` breaks).
- **Unconditional `EXPLAIN QUERY PLAN` gate (`M14.21`, `F-165`):**
  `bench::explain_query_plan_uses_search_indexes_without_table_scans` runs in
  every `cargo test` without gating, asserting that `10` canonical
  `build_search_sql` query shapes use B-tree indexes with zero `SCAN` steps
  (and fails after `DROP INDEX` / on correlated `EXISTS` mutation per `T11.10`).

On comparable hardware, run `bin/test-benchmarks sqlite` from the repository
root to check both successful write counts and both rates against the
December 9 measurements. Hosted CI tests the comparison logic only.

### Same-engine Normalized Relational vs Native SQLite `jsonb()` (`10,000` resources)

Measured on the same machine, profile, and WAL + `synchronous=FULL` durable
settings across `5,000` `Patient` + `5,000` `Observation` resources (`50` warmed
iterations after `10` warmups; exact sorted ID equality asserted before timing).
Raw `jsonb()` batch ingest (`100`/tx, unvalidated, no audit chain) inserts
`10,000` blobs in `0.029 s` (`346,172 resources/s`) versus `21,636 resources/s`
for shredded, validated, hash-chained `store.transact`:

| Clinical search (`LIMIT 50`) | Normalized median / p95 | SQLite `jsonb()` median / p95 | Speedup |
| --- | --- | --- | --- |
| Repeating identifier (`Patient?identifier=mrn\|MRN424`, 1 hit) | **`29.0 µs`** / `68.8 µs` | `2,814.9 µs` / `2,898.3 µs` | **`97.0×`** |
| Repeating LOINC coding (`Observation?code=loinc\|1042-2`, 17 hits) | **`44.8 µs`** / `62.9 µs` | `2,946.3 µs` / `3,096.2 µs` | **`65.7×`** |
| Scalar reference (`Observation?subject=Patient/bench-p42`, 1 hit) | **`34.3 µs`** / `49.2 µs` | `952.0 µs` / `1,089.9 µs` (unindexed); `869.4 µs` / `994.6 µs` (expr index) | **`27.7×`** |
| Unicode folded prefix (`Patient?family=Muller42`, 50 hits) | **`70.0 µs`** / `110.2 µs` | `1,575.4 µs` / `1,781.8 µs` | **`22.5×`** |

SQLite's native `lower()`/`LIKE` also lacks general Unicode diacritic folding
for `Müller42` without custom Rust normalization.

## Not yet measured here

An automated throughput CI regression floor (`T11.5`), larger corpus scale
(`> 10,000` resources in `bench.rs`), and measurements from hosted CI runners.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
