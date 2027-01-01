//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/audit_policy.rs"]
mod audit_policy;
#[path = "main/awkward_values.rs"]
mod awkward_values;
#[path = "main/concurrency.rs"]
mod concurrency;
#[path = "main/conditional_writes.rs"]
mod conditional_writes;
#[path = "main/guarded_writes.rs"]
mod guarded_writes;
#[path = "main/mariadb_store.rs"]
mod mariadb_store;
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
#[path = "main/ssl_default.rs"]
mod ssl_default;
#[path = "main/ssl_live.rs"]
mod ssl_live;
#[path = "main/statement_timeout.rs"]
mod statement_timeout;
#[path = "main/store_failures.rs"]
mod store_failures;
#[path = "main/store_semantics.rs"]
mod store_semantics;
#[path = "main/support.rs"]
mod support;
#[path = "main/timing_range.rs"]
mod timing_range;
#[path = "main/transactions.rs"]
mod transactions;
#[path = "main/upgrade.rs"]
mod upgrade;
#[path = "main/upgrade_resume.rs"]
mod upgrade_resume;
#[path = "main/write_order.rs"]
mod write_order;
