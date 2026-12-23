//! The time limit on statements, and the work it does not apply to (`M14.39`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use fhir_mariadb_store::chain::{ChainKey, KeyRing, ResignPolicy};
use fhir_mariadb_store::mariadb::{DEFAULT_STATEMENT_TIMEOUT, MariaDbStore};
use fhir_mariadb_store::ssl::SslMode;
use fhir_mariadb_store::{Audit, UpgradeOpts};
use serde_json::json;

use crate::support::{installed, one_connection_dsn, put, sampled, scalar};
use crate::upgrade::with_multiple_birth_moved;

/// The limit a store's session has, in milliseconds, read through its own pool.
async fn session_limit(store: &MariaDbStore) -> i64 {
    let probe = format!("`{}`.`probe`", store.schema());
    for sql in [
        format!("DROP TABLE IF EXISTS {probe}"),
        format!(
            "CREATE TABLE {probe} AS SELECT CAST(@@max_statement_time * 1000 AS SIGNED) AS `ms`"
        ),
    ] {
        store.exec_raw(&sql).await.expect(&sql);
    }
    scalar(&format!("SELECT `ms` FROM {probe}")).await
}

/// A store given only a DSN has the default limit, and gets it back after work
/// that ran without one on the same connection.
#[tokio::test]
async fn a_store_connected_by_dsn_has_the_default_limit() {
    let map = sampled("fhir_mariadb_lim_dsn", &["Basic"]);
    let Some(plain) = installed(&map).await else {
        return;
    };
    let default = i64::try_from(DEFAULT_STATEMENT_TIMEOUT.as_millis()).expect("fits");
    // Also where the DSN says not to reset pooled connections.
    let kept = format!("{}&reset_connection=false", one_connection_dsn());
    for dsn in [one_connection_dsn(), kept] {
        let store = MariaDbStore::connect(&dsn, plain.map().clone())
            .await
            .expect("connect");
        assert_eq!(session_limit(&store).await, default);
        store.verify_audit().await.expect("verify");
        store.backfill_norm().await.expect("backfill");
        assert_eq!(session_limit(&store).await, default, "after maintenance");
        store.close().await.expect("close");
    }
    plain.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_query_past_the_limit_is_ended() {
    let Some(dsn) = crate::common::dsn() else {
        return;
    };
    let store = MariaDbStore::connect_with_timeout(
        dsn,
        Arc::new(sampled("fhir_mariadb_lim_slow", &["Basic"])),
        SslMode::Disabled,
        Some(Duration::from_millis(200)),
    )
    .await
    .expect("connect");
    let started = Instant::now();
    let c = "information_schema.collations";
    let msg = store
        .exec_raw(&format!(
            "SELECT COUNT(*) FROM {c} a, {c} b, {c} c, {c} d, {c} e WHERE a.id + b.id > c.id + d.id"
        ))
        .await
        .expect_err("ended")
        .to_string();
    assert!(msg.to_lowercase().contains("execution"), "{msg}");
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// Work whose length follows the size of the data is not cut off, however short
/// the limit on ordinary statements.
#[tokio::test]
async fn maintenance_has_no_limit() {
    let full = sampled("fhir_mariadb_lim_free", &["Patient"]);
    let Some(plain) = installed(&full).await else {
        return;
    };
    put(
        &plain,
        json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true}),
    )
    .await;
    let hurried = |map| async {
        MariaDbStore::connect_with_timeout(
            crate::common::dsn().expect("dsn"),
            Arc::new(map),
            SslMode::Disabled,
            Some(Duration::from_millis(1)),
        )
        .await
        .expect("connect")
        .with_chain_keys(KeyRing::new(vec![
            ChainKey::from_hex("held", &"22".repeat(32)).expect("test key"),
        ]))
    };
    let store = hurried(with_multiple_birth_moved(&full)).await;
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    store.upgrade_with("new", opts).await.expect("upgrade");
    store.backfill_norm().await.expect("backfill");
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.chain_witness().await.expect("witness");
    let accept = ResignPolicy::AcceptUnsigned {
        absent: 1,
        unverifiable: 0,
    };
    store
        .resign_history(&Audit::default(), "test", accept)
        .await
        .expect("resign");
    store.drop_schema().await.expect("drop");
    assert!(store.init("new").await.expect("install") > 0);
    assert_eq!(store.init("new").await.expect("same map"), 0);
    store.drop_schema().await.expect("drop");
}
