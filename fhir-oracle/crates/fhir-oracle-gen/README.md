# fhir-oracle-gen

Reads the FHIR® specification packages and emits the relational map and the DDL.

Part of **`fhir-oracle`**, which stores FHIR R3, R4 and R5 resources in Oracle Database as real relational tables — typed columns, and child tables tied to their resource by foreign keys — and gives them back losslessly.

> This crate opens no database. The store is
> [`fhir-oracle-store`](https://crates.io/crates/fhir-oracle-store).

## Install

```toml
[dependencies]
fhir-oracle-gen = "0.9"
```

## What it does

A **build-time** tool, not a runtime dependency. It reads one FHIR version's
`StructureDefinition`s and `SearchParameter`s and produces the map the `map`
crate consumes:

```rust
use fhir_oracle_gen::generate;

let map = generate(std::path::Path::new("fhir-definitions-json"), "r5")?;
let statements = fhir_oracle_map::ddl::ddl(&map);
```

The output ships as a committed `assets/*.json.gz`, so consumers never need the
FHIR packages themselves.

## Determinism

Same input, same map, same statements, **in the same order** (`G2.x`). This is
not a nicety: the map's checksum is what a store records at `init`, and what an
`upgrade` compares against to decide whether a migration is needed.

## Scale

The cost of generating from the specification rather than hand-writing is
thousands of tables per FHIR version — **7,520 for R5**. That is fine for a
database and impossible for a human, so every name is recorded in the map and
nothing is typed twice.

## What it emits

| Artifact | Contents |
| --- | --- |
| relational map | tables, columns, types, search-parameter compilation |
| DDL | Oracle DDL |

The generator resolves bare elements against the declared base resource.
Examples include R5 Appointment’s `requestedPeriod` and R4 InsurancePlan’s
`name | alias`. Each arm of a relative union must resolve and support the
requested search type. The map records why a parameter failed. See the
[compiled search inventory](../../../doc/fhir-feature-support.md#compiled-search-parameters)
for counts by release and parameter type.

This crate is identical across all six ports (`X15.1`). Only the `ddl.rs` it
drives, over in the `map` crate, differs.

## Further reading

| | |
| --- | --- |
| [Port README](../../README.md) | this engine's overview, quick start, and trust boundary |
| [Dialect annex](../../spec/14-oracle-dialect.md) | every declared departure from the shared core, by number |
| [Specification](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/index.md) | the normative core, shared by all six ports |
| [Conformance matrix](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/conformance-matrix.md) | what each port actually satisfies today |
| [Audit register](https://github.com/fhir-rust/fhir-rust/blob/main/spec/databases/audit.md) | every known divergence, with evidence |

## Status, honestly

A conformance level is a claim about what has been **verified for this port**,
not about what its code contains. This crate is part of a port at
**Store** level (`C0.8`): the schema, the store and search run in tests against Oracle 26ai Free; CI runs it against `gvenzl/oracle-free`. Not **Reference**: the full example corpus has not been shown to round-trip through the store (`T11.1`), and encryption of the connection is undecided (`M14.22`).

The conformance matrix is the document to trust — a README, a book chapter, and
a `tasks.md` checkbox have all been wrong in this repository before.

## License

`MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0` — you choose.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
