//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/oracle_store.rs"]
mod oracle_store;
#[path = "main/root_extension.rs"]
mod root_extension;
#[path = "main/upgrade.rs"]
mod upgrade;
