# Benchmarks

**This page was `fhir-postgresql`'s, with the crate name substituted in two of
five places** (audit **F-64**). The install-time and load-benchmark numbers
below were `fhir-postgresql`'s own measurements, presented as this port's —
including a `bench.rs` gated benchmark this port does not have, and a claim of
"staged-schema install" this port does not do (**F-27** already found the
second half of that same substitution, in `tasks.md`).

## Schema scale

See the [counts from the shipped map assets](../../BENCHMARKS.md#shipped-relational-maps).
The map counts exclude tables added by the database-specific DDL.

- Install time for full R5 has **not been measured for this port**. The
  5.8–9.5s figure this page carried was `fhir-postgresql`'s, install strategy
  and all: this port installs via a direct statement-by-statement install, not
  atomic — MariaDB has no transactional DDL, so the staged-schema-then-rename
  dance PostgreSQL uses has no equivalent (corrected under **F-27**).
  `max_locks_per_transaction` is a PostgreSQL setting this port's engine does
  not have.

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
  `fhir-mariadb` has no equivalent harness — its live suite tests correctness
  (`concurrency.rs`, `redaction.rs`, `upgrade.rs`), not throughput.

## Bulk load, reads, and index audit (T15/T28)

**There is no `bench.rs` in this port.** The gated-benchmark invocation and
every number in this section — 16.3s load, 6,146 resources/s, 1.18ms reads —
were `fhir-postgresql`'s, with `FHIR_POSTGRESQL_BENCH` substituted for
`FHIR_MARIADB_BENCH`. `cargo test --release -p fhir-mariadb-store --test main -- bench::`
does not exist and would not run.

An EXPLAIN-style index-usage audit is real work this port has not done.

## Not yet measured

Everything a `bench.rs` would answer: load throughput, read latency, and
index-usage audit under this port's own engine. Building that harness is real
work, tracked as a gap rather than assumed done.
