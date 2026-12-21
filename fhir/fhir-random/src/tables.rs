//! The generated per-release tables: resource types and required value sets.
//!
//! Each file is written by `cargo run -p fhir-codegen -- <release> --random-tables`
//! from the release's specification JSON and committed. `fhir-codegen`'s test
//! `committed_tables_match_the_generator` fails when one is stale.

#[cfg(feature = "r2")]
pub(crate) mod r2;
#[cfg(feature = "r3")]
pub(crate) mod r3;
#[cfg(feature = "r4")]
pub(crate) mod r4;
#[cfg(feature = "r4b")]
pub(crate) mod r4b;
#[cfg(feature = "r5")]
pub(crate) mod r5;
#[cfg(feature = "r6")]
pub(crate) mod r6;
