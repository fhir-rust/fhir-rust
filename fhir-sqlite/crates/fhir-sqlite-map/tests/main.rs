//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[path = "main/sqlite_ddl.rs"]
mod sqlite_ddl;
