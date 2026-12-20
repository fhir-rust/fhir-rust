//! Folded integration test binary for stateless suites and the shared `requests` harness.
//! Suites that initialize process-lifetime `OnceLock`s (`mount.rs` via `store::init`, and the
//! ten `app::boot` binaries) remain separate `tests/*.rs` binaries because `STORES`, `VERIFIER`,
//! and `TERMINOLOGY` cannot be re-initialized in one process.

#[path = "main/config.rs"]
mod config;
mod requests;
#[path = "main/terminology_identity.rs"]
mod terminology_identity;
