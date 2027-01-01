//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/audit.rs"]
mod audit;
#[path = "main/awkward_values.rs"]
mod awkward_values;
#[path = "main/bench.rs"]
mod bench;
#[path = "main/chain_portability.rs"]
mod chain_portability;
#[path = "main/concurrency.rs"]
mod concurrency;
#[path = "main/connection.rs"]
mod connection;
#[path = "main/history_page.rs"]
mod history_page;
#[path = "main/live.rs"]
mod live;
#[path = "main/long_text.rs"]
mod long_text;
#[path = "main/m2_semantics.rs"]
mod m2_semantics;
#[path = "main/redaction.rs"]
mod redaction;
#[path = "main/search_cursor.rs"]
mod search_cursor;
#[path = "main/search_matrix.rs"]
mod search_matrix;
#[path = "main/search_semantics.rs"]
mod search_semantics;
#[path = "main/ssl_default.rs"]
mod ssl_default;
#[path = "main/store_api.rs"]
mod store_api;
#[path = "main/support.rs"]
mod support;
#[path = "main/timing_range.rs"]
mod timing_range;
#[path = "main/upgrade.rs"]
mod upgrade;
#[path = "main/upgrade_refusals.rs"]
mod upgrade_refusals;
#[path = "main/upgrade_resume.rs"]
mod upgrade_resume;
#[path = "main/version_time.rs"]
mod version_time;
