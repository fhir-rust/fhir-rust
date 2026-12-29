# Benchmarks

**Read this section before any number below.**

Two ports have been measured: `fhir-postgresql`, on a development machine, on
2026-07-24, and `fhir-sqlite`, on 2026-12-09. The other four have not. The shipped maps differ in
column count and compressed size. Each store timing applies only to the engine
and configuration measured.

This distinction is written down because the project got it wrong once, at
scale. Every non-PostgreSQL port's benchmark page used to carry
`fhir-postgresql`'s measured numbers with the engine name substituted —
including a live round-trip and a 6,146 resources/s bulk load for two ports that
had no store at all, and a gated benchmark command naming a test target that
existed in one port only. That is finding **F-64** (High, fixed 2026-08-03), and
the requirement it broke, `W16.10`, was already in the specification at the time:

> Measured numbers MUST name what measured them and when. A throughput figure
> inherited by substitution is not a measurement of the port that now carries
> it.

Per-port pages live at `fhir-<engine>/doc/benchmarks.md`. This page is the
repository-level summary.

## Measured — `fhir-store` audit chain

**Apple Silicon development machine, release (bench) profile, 2026-12-20,
Criterion 0.8.** Pure CPU: no database, so these say nothing about any engine.
Not produced by hosted CI. Reproduce with `make test-benchmarks`.

| Operation | 256 B | 4 KiB | 64 KiB |
| --- | --- | --- | --- |
| SHA-256 + SHA3-256 link, one row | 529.3 ns (`587.3 MiB/s`) | 5.87 µs (`676.5 MiB/s`) | 92.1 µs (`679.1 MiB/s`) |
| HMAC-SHA-256 tag, one row | 331.3 ns (`938.5 MiB/s`) | 1.88 µs (`2.07 GiB/s`) | 26.5 µs (`2.30 GiB/s`) |

The column headings give the repeated note length. Criterion uses the entire
input for throughput, respectively 326, 4,166 and 65,606 bytes.

The Criterion group named `verify_history` computes links and tags from
prepared inputs at about 410,500 rows/s (1,000 rows in 2.44 ms, 10 in
23.3 µs). It discards the tags and never compares a stored row. Measuring
end-to-end history verification requires a separate run of the verifier.

## Measured — `fhir-axum` SNOMED CT® expansion paging

**Apple M4 Max (`arm64`, macOS 27.2.1), `rustc 1.100.1`, release profile,
2026-12-09 (built on `e1863fb`).** Deterministic 10-ary inferred `IS_A`
hierarchies loaded from extracted RF2 Snapshots (FSN + Preferred US English
Synonym + `ModuleDependency` per concept) via `terminology_bench`. Not
produced by hosted CI. Reproduce with:

```sh
cargo test --manifest-path fhir-axum/Cargo.toml --release --locked \
  --test terminology_bench measure_ten_member_expansion_across_two_hierarchy_sizes \
  -- --ignored --nocapture
```

Measured `GET /r4/ValueSet/$expand?url=http://snomed.info/sct?fhir_vs=isa/138875005&count=10`
over `fhir-sqlite` + PASETO v4 + `fhir::r4::resources::ValueSet` validation (`n = 60`
warmed calls per offset after `10` warmups; cold load `n = 5`; RSS measured by
`/usr/bin/time -l` above `8.05 MiB` binary baseline):

| Hierarchy size | Cold load (median) | Load RSS delta | Offset | Direct `snomed::fhir::expand` (median / p95) | Full HTTP `oneshot` (median / p95) |
| --- | --- | --- | --- | --- | --- |
| `2,000` concepts | `4.96 ms` | `+4.75 MiB` | `0` | `103.4 µs` / `121.5 µs` | `158.5 µs` / `181.4 µs` |
| `2,000` concepts | `4.96 ms` | `+4.75 MiB` | `1990` | `99.2 µs` / `117.3 µs` | `164.8 µs` / `201.0 µs` |
| `20,000` concepts | `45.05 ms` | `+32.77 MiB` | `0` | `1,061.6 µs` / `1,141.8 µs` | `1,164.9 µs` / `1,353.2 µs` |
| `20,000` concepts | `45.05 ms` | `+32.77 MiB` | `19990` | `1,061.1 µs` / `1,176.7 µs` | `1,181.9 µs` / `1,268.9 µs` |

Latency is invariant between `offset=0` and the final page and scales linearly
with match-set size inside `snomed::fhir::expand` (from ~65 % of total request
time at 2,000 concepts to ~90 % at 20,000 concepts), while the HTTP/auth/JSON
wrapper adds roughly `55–120 µs`. See
[expansion-benchmark.md](spec/lessons/ferrohealth/expansion-benchmark.md).

## Measured — line coverage

**Apple Silicon development machine, live databases for the server ports,
2026-12-25** (`cargo-llvm-cov 0.9.2`). Not produced by hosted CI, except that
`fhir-store` is also measured there. Reproduce with
`make test-coverage WORKSPACE=all`; `bin/test-coverage` holds each workspace to the
last whole percent it reached. The target is 99 % (**F-212**).

| Workspace | Lines | Lines any test runs | Engine under test |
| --- | --- | --- | --- |
| `fhir` | 99.29 % | 99.44 % | none |
| `fhir-store` | 99.72 % | 99.90 % | none |
| `fhir-axum` | 97.97 % | 98.42 % | all six |
| `fhir-sqlite` | 98.52 % | 99.15 % | SQLite |
| `fhir-postgresql` | 98.67 % | 99.06 % | PostgreSQL 19 |
| `fhir-mysql` | 98.46 % | 99.03 % | MySQL 8.4 |
| `fhir-mariadb` | 98.55 % | 99.04 % | MariaDB 11.4 |
| `fhir-mssql` | 97.96 % | 98.38 % | Azure SQL Edge |
| `fhir-oracle` | 98.07 % | 98.48 % | Oracle Free 23 |

The target and the floors use "Lines any test runs", since 2026-12-25. "Lines" is the
summary figure of the tool. A crate is built twice,
with and without its unit tests, and the summary misses a line that only one of the two
builds runs. The next column counts a line once any test has run it, from the same run's
`cobertura.xml`. For comparisons across December 25, use the **Lines** column
on both dates. To compare the second column, regenerate both reports with
the same counting rule. A difference between columns within a row measures
the effect of counting each source line once.

Since December 27, `bin/test-coverage` also enforces the earlier LLVM summary
floors independently (99 % for `fhir` and `fhir-store`, 97 % for `fhir-axum`
and `fhir-mssql`, 98 % for the remaining ports).

What is not covered is described under
[F-212](spec/databases/audit.md#f-212).

## Shipped relational maps

Measured on 2026-12-29 with `python3 scripts/check-map-sizes.py`. The counts
sum the tables and columns in each resource map before dialect-specific DDL
adds schema-wide tables. Run with `--write` to refresh after regeneration.

<!-- map-sizes -->

| Port | Release | Resources | Map tables | Columns | Gzip bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| fhir-postgresql | R3 | 117 | 3,866 | 31,027 | 659,774 |
| fhir-postgresql | R4 | 146 | 5,810 | 44,730 | 957,781 |
| fhir-postgresql | R5 | 158 | 7,520 | 59,432 | 1,362,155 |
| fhir-sqlite | R3 | 117 | 3,866 | 31,027 | 659,774 |
| fhir-sqlite | R4 | 146 | 5,810 | 44,730 | 957,781 |
| fhir-sqlite | R5 | 158 | 7,520 | 59,432 | 1,362,155 |
| fhir-mysql | R3 | 117 | 3,866 | 31,027 | 659,774 |
| fhir-mysql | R4 | 146 | 5,810 | 44,730 | 957,781 |
| fhir-mysql | R5 | 158 | 7,520 | 59,432 | 1,362,155 |
| fhir-mariadb | R3 | 117 | 3,866 | 31,027 | 659,774 |
| fhir-mariadb | R4 | 146 | 5,810 | 44,730 | 957,781 |
| fhir-mariadb | R5 | 158 | 7,520 | 59,432 | 1,362,155 |
| fhir-mssql | R3 | 117 | 3,866 | 34,424 | 705,420 |
| fhir-mssql | R4 | 146 | 5,810 | 48,768 | 1,011,292 |
| fhir-mssql | R5 | 158 | 7,520 | 64,051 | 1,422,236 |
| fhir-oracle | R3 | 117 | 3,866 | 34,424 | 705,420 |
| fhir-oracle | R4 | 146 | 5,810 | 48,768 | 1,011,292 |
| fhir-oracle | R5 | 158 | 7,520 | 64,051 | 1,422,236 |

<!-- /map-sizes -->

## In-memory example results

Each port's `corpus::roundtrip_full_corpus` checks the filenames and contents
of the three example archives. R4 also contains one package metadata file.
The 2026-12-28 run separated successful reconstruction under normal write
rules from two kinds of retry after a required refusal.

| Release | Original resources | Strict success | Retried without minimum cardinality | Retried with corrected ID |
| --- | ---: | ---: | ---: | ---: |
| R3 | 1,664 | 1,508 | 156 | 0 |
| R4 | 2,911 | 2,712 | 198 | 1 |
| R5 | 2,824 | 2,824 | 0 | 0 |
| Total | 7,399 | 7,044 | 354 | 1 |

The 354 retries preserve the original JSON. The other retry shortens a
67-character ID to 64 characters and checks only that modified resource.
The separate 10,000 generated cases per port exercise reconstruction with
cardinality and required bindings disabled.

## Live PostgreSQL example results

On 2026-12-28 the full PostgreSQL 19 test over hybrid-only TLS reconstructed
7,039 original resources (1,508 R3, 2,709 R4, 2,822 R5). The store refused
354 cardinality violations, one overlong ID and two decimals outside the
port's exponent expansion limit (`M14.33`). Three resources had no ID.
This accounts for all 7,399 resources without retrying an altered input.

## Measured — `fhir-postgresql`

**Apple Silicon development machine, PostgreSQL 18.4 local, release builds,
2026-07-24.** Working numbers for risk tracking, not tuned results, and **not
produced by hosted CI** — which under `C0.9` makes them weaker evidence than a
green pipeline.

### Schema install and scale

| Version | Resources | Tables | Data columns | Map asset (gz) |
| --- | --- | --- | --- | --- |
| R3 3.0.2 | 117 | 3,827 | 30,246 | 503 KB |
| R4 4.0.1 | 146 | 5,672 | 43,777 | 734 KB |
| R5 5.0.0 | 158 | 7,355 | 58,405 | 984 KB |

- Full R5 install — 7,355 tables and 9,168 indexes, of which 1,813 are generated
  search indexes: **5.8–9.5 s**, staged-schema install (`G2.5`). A naive single
  transaction exhausts `max_locks_per_transaction`; the staging-and-rename
  design avoids requiring any server configuration.
- Chunked `drop_schema` of the same: **~5 s**.

*This table and the timings describe the July PostgreSQL build. See the
[shipped maps](#shipped-relational-maps) for current sizes.*

### Round-trip correctness and cost

- In July 2026 the in-memory run took about 5.6 s. The [current test](#in-memory-example-results) reports refusals separately.
- Historical PostgreSQL 18.4 `put` → `get` before stricter write validation: **7,396 / 7,396 lossless**
  (three examples lack ids and are skipped) in **101 s**, including three full
  schema installs — roughly **13 ms per resource** for write + read +
  reconstruct, unindexed and before any batching of the read path.

### Bulk load and reads

From the repository root, run `bin/test-benchmarks postgresql` against
a disposable test database. It replaces the `benchtest` schema and compares
the measured throughput against the July figure.

- **Load: 100,000 resources** (50k `Patient` + 50k `Observation`) in **16.3 s** —
  **6,146 resources/s** — through full shredding and transactional `put` with
  history append, 12 concurrent workers over a 16-connection pool.
- **Read: 1.18 ms average** for a full multi-table reconstruction, over a
  500-read sample.
- **`EXPLAIN` audit:** canonical token, reference and date-range searches all
  plan index scans. The Rust test checks the plans and the benchmark
  wrapper checks the load rate.

### Search compilation

- R5: **1,824 of 1,972 SearchParameters compiled (92.5%)**, counted in the
  shipped map asset on 2026-12-29 (an earlier 94.8% included 51 that dropped a
  `where()` restriction, **F-38**). Every uncompiled
  parameter records its reason in the map asset — composites, specials, and
  `exists()`-style expressions.

*Generator-derived; holds for all six ports.*

## Measured — `fhir-sqlite`

**Apple M4 Max (`arm64`, macOS 27.2.1), `rustc 1.100.1`, bundled SQLite 3.54.1,
release profile, 2026-12-09 (base `b633f92`).** Not produced by hosted CI.
Reproduce with:

```sh
FHIR_SQLITE_BENCH=10000 cargo test --manifest-path fhir-sqlite/Cargo.toml \
  --release --locked -p fhir-sqlite-store --test main bench:: -- --nocapture
```

- **Full R5 install / drop (`158` resources, `7,520` map tables):** **`6.174 s`**
  `init`, **`0.015 s`** `drop_schema`.
- **Bulk load (WAL + `synchronous=FULL` + dual-hash chain):** `1,000` single
  `store.put` commits in **`0.221 s`** (**`4,533.1 resources/s`**, `median 0.18 ms`,
  `p95 0.26 ms`); `9,000` resources in `100`-row `store.transact` batches in
  **`0.416 s`** (**`21,636 resources/s`**).
- **Multi-table read (`500` `store.get`):** `min 189.5 µs`, **`median 474.3 µs`**,
  **`p95 573.5 µs`**, `mean 374.4 µs`.
- **`verify_audit` (`10,000` history rows):** **`15.7 ms`** (**`636,563 rows/s`**, `0` breaks).
- **`EXPLAIN QUERY PLAN` gate:** runs unconditionally on `10` canonical search
  shapes (`bench::explain_query_plan_uses_search_indexes_without_table_scans`),
  zero `SCAN` steps (**F-165**).
- **Same-engine Normalized Relational vs SQLite `jsonb()` (`10,000` resources, `50` warmed runs):**
  normalized queries ran in **`29.0–70.0 µs` median** (`62.9–110.2 µs` p95)
  versus **`952.0–2,946.3 µs` median** (`1,089.9–3,096.2 µs` p95) on native
  `jsonb()` (`22.5×–97.0×` faster across repeating tokens, scalar reference,
  and folded Unicode prefix; see [fhir-sqlite/doc/benchmarks.md](fhir-sqlite/doc/benchmarks.md)).
  Conversely, raw unvalidated `jsonb` batch inserts ran at `346,172 resources/s`
  versus `21,636 resources/s` for full shredded, validated, hash-chained
  transactions.

## Not measured

Stated as a list rather than left for a reader to infer:

- **Four of the six ports have no store benchmark at all** — mysql,
  mariadb, mssql, oracle. None has a `bench.rs`. Building a shared harness is a
  recorded gap from F-64's fix, not an oversight discovered here.
- **PostgreSQL relational vs JSONB+GIN comparison remains unmeasured.** While
  `fhir-sqlite` now includes a `10,000`-resource same-engine normalized vs
  SQLite `jsonb()` benchmark (showing `22.5×–97.0×` query speedups against a
  `16×` write-validation/shredding/hash-chain cost), PostgreSQL's `jsonb` +
  GIN comparison on matching hardware has not been run yet.
- **Scale beyond 100k resources (PostgreSQL) / 10k resources (SQLite).** Both
  harnesses extend by environment variable; neither has been run further here.
- **Latency distribution under mixed read/write load**, and **search throughput
  under concurrency**. Per-operation percentiles are reported for `fhir-sqlite`,
  not mixed-concurrency read/write contention throughput or PostgreSQL percentiles.
- **Any number from hosted CI.** Every figure on this page comes from one
  developer machine.
- **Controlled throughput runs (`T11.5`).** Run `bin/test-benchmarks postgresql`
  on a comparable development machine with a disposable test database, or
  `bin/test-benchmarks sqlite` for the SQLite workload. These commands check
  the exact write counts and require the recorded rates above, at the printed
  precision. PostgreSQL recreates the `benchtest` schema. Hosted CI tests
  the comparison logic only. A controlled runner and comparable measurements
  for the four remaining engines are still outstanding.

## Methodology, if you want to reproduce or extend this

1. Bring up the pinned engine: `cd fhir-postgresql && scripts/db.sh up`, then
   `scripts/db.sh corpus` to lay out the specification example corpus.
2. Build in release mode. Debug numbers for this workload are not merely slower;
   they are a different shape, because shredding is allocation-heavy.
3. State the machine, the engine version, and the date, in that order, beside
   any number you publish — `W16.10` requires it, and F-64 is what happens when
   it is not done.
4. A number that came from a port other than the one it is written under is a
   defect, not an estimate.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
