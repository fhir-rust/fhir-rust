//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/awkward_values.rs"]
mod awkward_values;
#[path = "main/conditional_writes.rs"]
mod conditional_writes;
#[path = "main/guarded_writes.rs"]
mod guarded_writes;
#[path = "main/integrity.rs"]
mod integrity;
#[path = "main/live.rs"]
mod live;
#[path = "main/oracle_store.rs"]
mod oracle_store;
#[path = "main/reads.rs"]
mod reads;
#[path = "main/redaction.rs"]
mod redaction;
#[path = "main/root_extension.rs"]
mod root_extension;
#[path = "main/search.rs"]
mod search;
#[path = "main/search_cursor.rs"]
mod search_cursor;
#[path = "main/store_failures.rs"]
mod store_failures;
#[path = "main/timing_range.rs"]
mod timing_range;
#[path = "main/transactions.rs"]
mod transactions;
#[path = "main/upgrade.rs"]
mod upgrade;
#[path = "main/upgrade_state.rs"]
mod upgrade_state;
