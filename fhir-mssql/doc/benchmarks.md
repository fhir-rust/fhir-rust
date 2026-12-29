# Benchmarks

**This page was `fhir-postgresql`'s, with the crate name substituted in two of
five places** (audit **F-64**). Two of its four sections described a live
store this port did not have when they were written; `fhir-mssql` has had a
real store since 2026-08-04 (**F-65**, live-verified against
`azure-sql-edge`), but **no benchmark has been run against it** — the
`bench.rs` test and load benchmark remain `fhir-postgresql`'s alone, and a
real harness for this port is a recorded gap (F-64).

## Schema scale

See the [counts from the shipped map assets](../../BENCHMARKS.md#shipped-relational-maps).
The map counts exclude tables added by the database-specific DDL.

The DDL emitter is real (**F-08**): the generated schema installs on a live
SQL Server 2022 (`tests/mssql_ddl.rs`) — 131 statements, 102 tables, 4
triggers for a two-resource sample, and 0 errors. Full-R5 install time has
**not been measured**: the store exists now (**F-65**) but no timing harness
has been run against it.

## Search compilation (M3)

- R5: **92.4% of SearchParameters compile** since **F-38** removed 51
  compilations that silently dropped a `where()` value restriction (this
  page previously carried the pre-F-38 94.8%); every uncompiled parameter
  records its reason in the map asset (composites, specials, exists()-style
  expressions). Shared logic (`gen/`), so this figure is identical in every
  port.

## Round-trip correctness (R4.2)

- In memory, `corpus::roundtrip_full_corpus` on 2026-12-28 reconstructed
  7,044 original resources under normal write rules. It checked 354 more
  with minimum cardinality disabled and one with a shortened ID after
  verifying each refusal. [Breakdown by release](../../BENCHMARKS.md#in-memory-example-results).
- **There is no timed live put→get round trip for this port.** The 101s/13ms
  figure this page carried, and the "Live PostgreSQL" label on it, were
  `fhir-postgresql`'s own `live.rs` result. `fhir-mssql`'s store does round-trip
  live (`roundtrip_types.rs`, **F-65**) but nothing has timed it.

## Bulk load, reads, and index audit

**None of this applies to this port.** The gated-benchmark invocation and
every number the section here used to carry — 16.3s load, 6,146 resources/s,
1.18ms reads, `FHIR_MSSQL_BENCH=100000 … --test main -- bench::` — were
`fhir-postgresql`'s, with the crate name swapped into an invocation that does
not exist. There is no `bench.rs` in this workspace; the store (**F-65**) has
never been load-benchmarked.

## Not yet measured

Everything above "install a schema on a live server" and "in-memory
round-trip" (shared). The store exists now (**F-65**) — what is missing is a
benchmark harness pointed at it, a recorded gap under **F-64** (see
[`audit.md`](../../spec/databases/audit.md)).
