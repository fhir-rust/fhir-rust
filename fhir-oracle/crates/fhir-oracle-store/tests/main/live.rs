//! Shared helpers for the live modules below. Every live test shares the one
//! `R5` schema (`M14.5`), so the suite runs with `--test-threads=1`.

use std::sync::{Arc, LazyLock};

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::oracle::OracleStore;
use serde_json::Value;

pub use crate::common::creds;

/// Decode the map once per test binary. Each test owns the resource maps
/// it needs so a schema change in one test cannot affect the next.
pub static R5: LazyLock<RelMap> = LazyLock::new(|| RelMap::bundled("r5").expect("bundled r5 map"));

pub fn sampled(want: &[&str]) -> RelMap {
    let resources = want
        .iter()
        .map(|&name| {
            let resource = R5
                .resources
                .get(name)
                .unwrap_or_else(|| panic!("unknown R5 resource {name}"));
            (name.to_owned(), resource.clone())
        })
        .collect();
    let map = RelMap {
        fhir_version: R5.fhir_version.clone(),
        schema: "R5".to_string(),
        resources,
    };
    assert_eq!(
        map.resources.len(),
        want.len(),
        "duplicate resource in {want:?}"
    );
    map
}

pub async fn connect(map: RelMap) -> Option<OracleStore> {
    open(|| map).await
}

// Check credentials before decoding R5, even for a filtered run.
async fn open(map: impl FnOnce() -> RelMap) -> Option<OracleStore> {
    let (user, password, connect) = creds()?;
    Some(
        OracleStore::connect(user, password, connect, Arc::new(map()))
            .await
            .expect("connect"),
    )
}

pub async fn fresh(want: &[&str]) -> Option<OracleStore> {
    let store = open(|| sampled(want)).await?;
    store.drop_schema().await.expect("drop");
    Some(store)
}

/// An empty, freshly installed schema holding `want`.
pub async fn installed(want: &[&str]) -> Option<OracleStore> {
    let store = fresh(want).await?;
    store.init("sum").await.expect("init");
    Some(store)
}

/// A driver connection beside the store, to read the catalog and stored rows.
pub fn raw() -> oracle::Connection {
    let (user, password, connect) = creds().expect("caller already has a store");
    oracle::Connection::connect(user, password, connect).expect("raw connect")
}

pub fn scalar(sql: &str) -> String {
    raw()
        .query_row_as::<Option<String>>(sql, &[])
        .unwrap_or_else(|e| panic!("{e}: {sql}"))
        .unwrap_or_default()
}

pub async fn put(store: &OracleStore, resource: &Value) {
    store
        .put(resource, &fhir_oracle_store::Audit::default())
        .await
        .unwrap_or_else(|e| panic!("put {resource}: {e}"));
}

pub fn params(query: &[(&str, &str)]) -> Vec<(String, String)> {
    query
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Ids matching `query`, in the store's default (id) order.
pub async fn ids(store: &OracleStore, rtype: &str, query: &[(&str, &str)]) -> Vec<String> {
    store
        .search(rtype, &params(query), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("{rtype} {query:?}: {e}"))
}

/// The refusal a query gets; it must be the client-safe kind (`A7.11`).
pub async fn refusal(store: &OracleStore, rtype: &str, query: &[(&str, &str)]) -> String {
    match store.search(rtype, &params(query), 100, 0).await {
        Err(fhir_oracle_store::StoreError::Unsupported(m)) => m,
        other => panic!("{rtype} {query:?}: expected a refusal, got {other:?}"),
    }
}
