//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[path = "main/adjuncts_in_ddl.rs"]
mod adjuncts_in_ddl;
#[path = "main/assets_current.rs"]
mod assets_current;
#[path = "main/corpus.rs"]
mod corpus;
#[path = "main/lexical_rules.rs"]
mod lexical_rules;
#[path = "main/min_cardinality.rs"]
mod min_cardinality;
#[path = "main/ords_bound.rs"]
mod ords_bound;
#[path = "main/path_bound.rs"]
mod path_bound;
#[path = "main/proptest_roundtrip.rs"]
mod proptest_roundtrip;
#[path = "main/required_bindings.rs"]
mod required_bindings;
#[path = "main/roundtrip.rs"]
mod roundtrip;
#[path = "main/row_budget.rs"]
mod row_budget;
#[path = "main/synthetic_definitions.rs"]
mod synthetic_definitions;
