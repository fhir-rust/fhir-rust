//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[path = "main/awkward_values.rs"]
mod awkward_values;
#[path = "main/bench.rs"]
mod bench;
#[path = "main/concurrency.rs"]
mod concurrency;
#[path = "main/erasure.rs"]
mod erasure;
#[path = "main/history_page.rs"]
mod history_page;
#[path = "main/implementation_guides.rs"]
mod implementation_guides;
#[path = "main/redaction.rs"]
mod redaction;
#[path = "main/roundtrip_types.rs"]
mod roundtrip_types;
#[path = "main/search_cursor.rs"]
mod search_cursor;
#[path = "main/search_defects.rs"]
mod search_defects;
#[path = "main/sqlite_store.rs"]
mod sqlite_store;
#[path = "main/store_api.rs"]
mod store_api;
#[path = "main/upgrade.rs"]
mod upgrade;
