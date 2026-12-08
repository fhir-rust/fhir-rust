//! fhir-oracle-store: the Oracle layer.
//!
//! # Trademarks
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.
//!
//! # Live-verified, 2026-08-04 — Store level (`C0.8`)
//!
//! Written 2026-08-04 with no Oracle Instant Client on the build host, and
//! for a time unverified beyond a clean `cargo build` (**F-66**). Instant
//! Client for macOS arm64 turned out to be a direct, no-login download; once
//! installed, this store connected to a live
//! `gvenzl/oracle-free:23-slim-faststart` and its full CRUD/history/search/
//! audit surface was run against it in `tests/oracle_store.rs` (**F-68**,
//! `T11.2`): **7 of 7 tests pass, 0 ignored.** Running it live found and
//! fixed five real defects — uppercase schema case-folding, `R4.5`'s
//! candidate mechanism failing outright, a double schema-qualification bug,
//! a timestamp-binding bug, and a boolean bound as text in token search —
//! see `oracle.rs`'s module doc and `audit.md` **F-68** for the account.
//!
//! `get` reconstructs each resource in one serializable transaction
//! (`db:R4.5`, `M14.19`), verified with a concurrent writer on Oracle 26ai
//! Free. Tests for racing writers (`H5.4`, in `oracle_store.rs`) and PHI
//! redaction (`T11.7`, in `redaction.rs`; offline shred/search checks already
//! run without a server) are written and await live Oracle execution. See the
//! [conformance matrix](../../../spec/databases/conformance-matrix.md).
//!
//! See `oracle.rs`'s own module doc for the architecture decisions behind
//! the implementation.
// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]

/// The tamper-evident audit chain, shared by every port (`M3.16`).
pub use fhir_store::chain;
pub mod oracle;
pub mod oracle_search;
pub mod pool;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("pool: {0}")]
    Pool(String),
    /// A database failure, as the engine reported it.
    #[error("oracle: {0}")]
    Db(String),
    #[error("shred: {0}")]
    Shred(#[from] fhir_oracle_map::ShredError),
    /// Optimistic-concurrency failure: the caller's expected version does
    /// not match the stored one (HTTP 412 at the API layer).
    #[error("version conflict: expected {expected}, found {found}")]
    Conflict { expected: i64, found: i64 },
    /// A client-safe rejection: the request asked for something this server
    /// does not do, described in terms of the request itself (a parameter
    /// name, a modifier, a sort key). Safe to return verbatim — it names
    /// what the caller sent, never what is stored (spec A7.11).
    #[error("{0}")]
    Unsupported(String),
    /// An internal failure. The text is diagnostics for the operator and may
    /// mention schema or values, so it belongs in the log behind an incident
    /// id, never in a response body.
    #[error("{0}")]
    Other(String),
}

/// The engine-agnostic value types, shared by every port.
///
/// Re-exported rather than redefined: these were duplicated in all six ports
/// until **F-45**, and a re-export means a caller written against one port
/// compiles against another without a conversion.
pub use fhir_store::{
    AccessRecord, Audit, ChainBreak, CondCreate, CondDelete, Got, HistEntry, PurgeReport,
    PutOutcome, ResourceStatus, SearchOutcome, TxOp, TxOutcome, UpgradeOpts, UpgradeReport,
};
