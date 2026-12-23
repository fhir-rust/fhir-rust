//! Shared fixtures for the semantic suites.

use std::sync::Arc;

use fhir_mariadb_map::model::RelMap;
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::{Audit, StoreError};
use serde_json::Value;

use crate::common;

/// The R5 map trimmed to `want`, bound to a schema of the test's own.
pub fn sampled(schema: &str, want: &[&str]) -> RelMap {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mariadb-map/assets/fhir-mariadb-relmap-r5.json.gz");
    let bytes = std::fs::read(path).expect("bundled r5 map");
    let mut m = RelMap::from_gz_bytes(&bytes).expect("map parses");
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert_eq!(m.resources.len(), want.len(), "missing one of {want:?}");
    m.schema = schema.to_string();
    m
}

/// A store over `map` without touching the database's contents.
pub async fn connect(map: &RelMap) -> MariaDbStore {
    MariaDbStore::connect(common::dsn().expect("dsn"), Arc::new(map.clone()))
        .await
        .expect("connect")
}

/// A freshly installed schema, or `None` when there is no server.
pub async fn installed(map: &RelMap) -> Option<MariaDbStore> {
    common::dsn()?;
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    store.init("sum").await.expect("init");
    Some(store)
}

pub async fn put(store: &MariaDbStore, resource: Value) {
    store
        .put(&resource, &Audit::default())
        .await
        .unwrap_or_else(|e| panic!("put {resource}: {e}"));
}

pub fn params(q: &[(&str, &str)]) -> Vec<(String, String)> {
    q.iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Matching ids, in the store's default (id) order.
pub async fn ids(store: &MariaDbStore, rtype: &str, q: &[(&str, &str)]) -> Vec<String> {
    store
        .search(rtype, &params(q), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("search {rtype} {q:?}: {e}"))
}

/// A search that must be refused as the caller's fault, naming `needle`.
pub async fn refused(store: &MariaDbStore, rtype: &str, q: &[(&str, &str)], needle: &str) {
    match store.search(rtype, &params(q), 100, 0).await {
        Err(StoreError::Unsupported(m)) => assert!(m.contains(needle), "{q:?}: {m}"),
        other => panic!("{rtype} {q:?} should be refused, got {other:?}"),
    }
}

/// One statement's first column, read on a connection of the test's own.
pub async fn scalar(sql: &str) -> i64 {
    use mysql_async::prelude::Queryable;
    let mut conn = mysql_async::Conn::new(
        mysql_async::Opts::from_url(common::dsn().expect("dsn")).expect("dsn parses"),
    )
    .await
    .expect("raw connection");
    let n: Option<i64> = conn.query_first(sql).await.expect(sql);
    conn.disconnect().await.expect("disconnect");
    n.expect("one row")
}

/// The store's DSN with a pool of exactly one connection.
pub fn one_connection_dsn() -> String {
    format!("{}?pool_min=1&pool_max=1", common::dsn().expect("dsn"))
}

/// A connection of the test's own, outside every store's pool.
pub async fn raw() -> mysql_async::Conn {
    let opts = mysql_async::Opts::from_url(common::dsn().expect("dsn")).expect("dsn parses");
    mysql_async::Conn::new(opts).await.expect("raw connection")
}
