//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/mariadb_ddl.rs"]
mod mariadb_ddl;
