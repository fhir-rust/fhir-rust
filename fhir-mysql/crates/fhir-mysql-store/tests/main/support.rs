//! Shared fixtures for the semantic suites.

use std::sync::Arc;

use fhir_mysql_map::model::RelMap;
use fhir_mysql_store::Audit;
use fhir_mysql_store::mysql::MySqlStore;
use serde_json::Value;

use crate::common;

/// The R5 map trimmed to `want`, bound to a schema of the test's own.
pub fn sampled(schema: &str, want: &[&str]) -> RelMap {
    // Decode the bundled map once per test process. Each test owns just the
    // resource definitions it needs, including when it edits them for upgrades.
    static R5: std::sync::LazyLock<RelMap> =
        std::sync::LazyLock::new(|| RelMap::bundled("r5").expect("bundled R5 map"));
    let mut resources = std::collections::BTreeMap::new();
    for &name in want {
        let resource = R5
            .resources
            .get(name)
            .unwrap_or_else(|| panic!("missing R5 resource {name}"));
        resources.insert(name.to_owned(), resource.clone());
    }
    assert_eq!(
        resources.len(),
        want.len(),
        "duplicate resource in {want:?}"
    );
    RelMap {
        fhir_version: R5.fhir_version.clone(),
        schema: schema.to_owned(),
        resources,
    }
}

/// A store over `map` without touching the database's contents.
pub async fn connect(map: &RelMap) -> MySqlStore {
    MySqlStore::connect(common::dsn().expect("dsn"), Arc::new(map.clone()))
        .await
        .expect("connect")
}

/// A freshly installed schema, or `None` when there is no server.
pub async fn installed(map: &RelMap) -> Option<MySqlStore> {
    common::dsn()?;
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    store.init("sum").await.expect("init");
    Some(store)
}

pub async fn put(store: &MySqlStore, resource: Value) {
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
pub async fn ids(store: &MySqlStore, rtype: &str, q: &[(&str, &str)]) -> Vec<String> {
    store
        .search(rtype, &params(q), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("search {rtype} {q:?}: {e}"))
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
