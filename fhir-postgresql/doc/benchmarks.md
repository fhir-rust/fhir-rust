# Benchmarks

The historical timings below come from release builds on an Apple Silicon
development machine running local PostgreSQL 18.4 on 2026-07-24.

## Historical schema scale (2026-07-24)

See the [shipped map sizes](../../BENCHMARKS.md#shipped-relational-maps) for current counts.

| Version | Resources | Tables | Data columns | Map asset (gz) |
| --- | --- | --- | --- | --- |
| R3 3.0.2 | 117 | 3,827 | 30,246 | 503 KB |
| R4 4.0.1 | 146 | 5,672 | 43,777 | 734 KB |
| R5 5.0.0 | 158 | 7,355 | 58,405 | 984 KB |

- `fhir-postgresql init` for full R5 (7,355 tables + 9,168 indexes, of which 1,813
  are generated search indexes): **5.8–9.5 s**, staged-schema install (see
  spec G2.5). A naive single transaction exhausts
  `max_locks_per_transaction`; the staging + rename design avoids any
  server configuration requirement.
- Chunked `drop_schema` of the same: ~5 s.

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
- On 2026-12-28, PostgreSQL 19 over hybrid-only TLS reconstructed 7,039
  original resources. The [full live run](../../BENCHMARKS.md#live-postgresql-example-results)
  also confirmed 357 expected refusals and identified three resources without IDs.
  Set `FHIR_POSTGRESQL_TEST_CORPUS_LIMIT=0` and `FHIR_POSTGRESQL_REQUIRE_CORPUS=1`
  with the three downloaded example sets to exercise the full corpus.
- Historical PostgreSQL 18.4 put→get run on 2026-07-24, before stricter write validation:
  **7,396/7,396 lossless** (3 examples lack ids and are skipped),
  **101 s** total including three full schema installs — roughly
  **13 ms per resource** for write + read + reconstruct, unindexed and
  before any batching of the read path.

## Bulk load, reads, and index audit (T15/T28)

Run `bin/test-benchmarks postgresql` from the repository root on comparable
hardware with a disposable database. The benchmark replaces the `benchtest`
schema. The command requires all 100,000 writes, 500 successful reads, the
index checks and at least 6,146 writes/s (`T11.5`).

- **Load: 100,000 resources (50k Patient + 50k Observation) in 16.3 s —
  6,146 resources/s** through full shredding, transactional put with
  history append, 12 concurrent workers over a 16-connection pool.
- **Read: 1.18 ms average** for a full multi-table reconstruction
  (500-read sample over the loaded data).
- **EXPLAIN audit**: canonical token (child-table identifier), reference
  (base-table subject), and date-range searches all plan index scans; the
  test fails on any sequential scan.

## Not yet measured

Million-resource scale (the 100k harness extends by env var), latency
distribution under mixed read/write load, and search throughput under
concurrency.
