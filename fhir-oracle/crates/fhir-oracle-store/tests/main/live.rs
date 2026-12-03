//! Shared helpers for the live modules below. Every live test shares the one
//! `R5` schema (`M14.5`), so the suite runs with `--test-threads=1`.

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::oracle::OracleStore;
use serde_json::Value;

use crate::common;

pub fn creds() -> Option<(String, String, String)> {
    let found = common::dsn().and_then(|connect| {
        let user = std::env::var("FHIR_ORACLE_TEST_USER").ok()?;
        let password = std::env::var("FHIR_ORACLE_TEST_PASSWORD").ok()?;
        Some((user, password, connect.to_string()))
    });
    if found.is_none() {
        assert!(
            !common::require_db(),
            "Oracle test credentials are required"
        );
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
    }
    found
}

/// The bundled R5 map cut down to `want`, in the uppercase schema (`M14.5`).
pub fn sampled(want: &[&str]) -> RelMap {
    let mut m = RelMap::bundled("r5").expect("bundled r5 map");
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert_eq!(m.resources.len(), want.len(), "{want:?} not all mapped");
    m.schema = "R5".to_string();
    m
}

pub async fn connect(map: RelMap) -> Option<OracleStore> {
    let (user, password, connect) = creds()?;
    Some(
        OracleStore::connect(&user, &password, &connect, Arc::new(map))
            .await
            .expect("connect"),
    )
}

/// An empty, freshly installed schema holding `want`.
pub async fn installed(want: &[&str]) -> Option<OracleStore> {
    let store = connect(sampled(want)).await?;
    store.drop_schema().await.expect("drop");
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
