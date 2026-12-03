//! Shared setup for the store-API suites. A reduced map (only the resource
//! types a test touches) keeps each install to seconds rather than minutes
//! without changing how any retained resource is shredded or searched.

use std::path::PathBuf;
use std::sync::Arc;

use fhir_postgresql_map::RelMap;
use fhir_postgresql_store::Store;

use crate::common;

fn spec_defs() -> Option<PathBuf> {
    let root = std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../fhir/doc/fhir-specifications"
            ))
        });
    let defs = root.join("r5").join("fhir-definitions-json");
    defs.exists().then_some(defs)
}

/// The R5 map cut down to `types`, or `None` when there is no live database.
pub fn reduced_map(schema: &str, types: &[&str]) -> Option<RelMap> {
    let _db = common::test_db()?;
    let defs = spec_defs()?;
    let mut map = fhir_postgresql_gen::generate(&defs, schema).expect("generate");
    map.resources
        .retain(|name, _| types.contains(&name.as_str()));
    assert_eq!(map.resources.len(), types.len(), "every type is mapped");
    Some(map)
}

/// A second handle on a schema, possibly with a different map.
pub async fn connect(map: RelMap) -> Store {
    let cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    Store::connect(cfg, Arc::new(map)).await.expect("connect")
}

/// A freshly installed schema holding only `types`.
pub async fn fresh(schema: &str, types: &[&str]) -> Option<Store> {
    let Some(map) = reduced_map(schema, types) else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return None;
    };
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    assert!(store.init("reduced-checksum").await.expect("init"));
    Some(store)
}

pub fn params(p: &[(&str, &str)]) -> Vec<(String, String)> {
    p.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}
