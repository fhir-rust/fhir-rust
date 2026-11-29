//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[path = "main/chain_integration.rs"]
mod chain_integration;
