//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/oracle_constraints.rs"]
mod oracle_constraints;
#[path = "main/oracle_ddl.rs"]
mod oracle_ddl;
