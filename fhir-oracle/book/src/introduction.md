# Introduction

> ## ⚠ Read this first
>
> `fhir-oracle` is a Rust library. It has no `serve` command or CLI
> ([`C0.17` and `C0.18`](../../../spec/databases/00-conformance.md)).
> For HTTP use the separate
> [`fhir-axum` service](https://github.com/fhir-rust/fhir-rust/tree/main/fhir-axum).
> Its Oracle backend takes a connect string and a password for each
> mounted FHIR® version.

`fhir-oracle` stores [FHIR®](https://hl7.org/fhir/) resources in Oracle
Database 12.2 or later as relational tables with typed columns, child
tables, primary keys and foreign keys.

Two claims define the project, and both are enforced by tests:

1. **Losslessness.** Any valid FHIR resource that goes in comes back
   semantically identical — array order, decimal precision, partial dates,
   extensions, and all. The entire official example corpus for R3, R4, and
   R5 (7,399 resources) round-trips through the shred/reconstruct engine —
   shared, engine-independent Rust, correct here as in every other port —
   with zero failures.
2. **Relational honesty.** Live data lives in typed columns you can query,
   join, index, and constrain with ordinary SQL. The only `CLOB` in the
   system holds write-once history snapshots, unbounded text search columns
   (backed by a bounded/digest adjunct pair — see [The storage
   model](storage-model.md)), and anonymous contained resources — never data
   the schema claims to model directly.

The trade fhir-oracle makes is generation over convention: the schema (7,358
tables for R5) is generated from the FHIR specification itself, and a single
generic engine shreds and reconstructs every resource type by walking the
generated map. Nothing about a specific resource is hand-written.

## Why not a JSON column?

A JSON column makes writing FHIR trivial and everything downstream harder:
queries become path-spelunking, the optimizer sees no per-column statistics,
value typing is enforced nowhere, and analytical SQL reads like an apology.
For a clinical system the important operations are reads, searches, joins,
and audits — exactly what normalized storage is good at. This is sharper on
Oracle than on most engines: a `CLOB` (the type any sufficiently long text
column must use) cannot even be compared with `=` or indexed at all — see
[The storage model](storage-model.md) for how search still works over one.

## Status

**Store level** (`C0.8`), reached 2026-08-04. The DDL emitter installs the
full R5 schema — 9,636 statements — on Oracle 26ai with 0 invalid objects.
The live store suite covers reads during writes, racing updates to an
existing resource, redaction, upgrades and backfill. Two unguarded creates
of the same new id can still race because there is no history row to lock
(`M14.42`). See [Operations](operations.md) and
the [conformance matrix](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/conformance-matrix.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
