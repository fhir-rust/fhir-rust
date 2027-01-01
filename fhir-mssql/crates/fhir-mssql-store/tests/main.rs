//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/awkward_values.rs"]
mod awkward_values;
#[path = "main/concurrency.rs"]
mod concurrency;
#[path = "main/conditional_writes.rs"]
mod conditional_writes;
#[path = "main/guarded_writes.rs"]
mod guarded_writes;
#[path = "main/mssql_store.rs"]
mod mssql_store;
#[path = "main/reads.rs"]
mod reads;
#[path = "main/redaction.rs"]
mod redaction;
#[path = "main/roundtrip_types.rs"]
mod roundtrip_types;
#[path = "main/search_cursor.rs"]
mod search_cursor;
#[path = "main/search_semantics.rs"]
mod search_semantics;
#[path = "main/ssl_live.rs"]
mod ssl_live;
#[path = "main/store_failures.rs"]
mod store_failures;
#[path = "main/store_paths.rs"]
mod store_paths;
#[path = "main/timing_range.rs"]
mod timing_range;
#[path = "main/transactions.rs"]
mod transactions;
#[path = "main/upgrade.rs"]
mod upgrade;
