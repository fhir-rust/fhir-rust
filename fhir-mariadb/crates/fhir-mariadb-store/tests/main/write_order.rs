//! Writes to one resource id take turns, whether or not it has a current row,
//! and its versions are stamped in the order they are written (`H5.4`,
//! `H5.4b`, `M14.24`, `M14.32`).

use std::sync::Arc;
use std::time::Duration;

use fhir_mariadb_store::Audit;
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::ssl::SslMode;
use mysql_async::prelude::Queryable;
use serde_json::json;

use crate::support::{connect, installed, one_connection_dsn, put, raw, sampled};

fn patient(id: &str) -> serde_json::Value {
    json!({"resourceType": "Patient", "id": id, "active": true})
}

async fn fresh(schema: &str) -> Option<Arc<MariaDbStore>> {
    installed(&sampled(schema, &["Patient"]))
        .await
        .map(Arc::new)
}

fn spawn_put(
    store: &Arc<MariaDbStore>,
    id: &'static str,
) -> tokio::task::JoinHandle<Result<i64, fhir_mariadb_store::StoreError>> {
    let store = store.clone();
    tokio::spawn(async move {
        let done = store.put(&patient(id), &Audit::default()).await?;
        Ok(done.version_id)
    })
}

/// `H5.4b`: a deleted id has no row to lock, and still a put and a purge of it
/// happen one after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_put_and_a_purge_of_a_deleted_resource_take_turns() {
    let Some(store) = fresh("fhir_mariadb_ord_race").await else {
        return;
    };
    for round in 0..40 {
        store
            .put(&patient("p"), &Audit::default())
            .await
            .expect("put");
        store
            .delete("Patient", "p", &Audit::default())
            .await
            .expect("delete");
        let racers: Vec<_> = (0..3).map(|_| spawn_put(&store, "p")).collect();
        store
            .purge("Patient", "p", &Audit::default())
            .await
            .unwrap_or_else(|e| panic!("round {round}: purge: {e}"));
        for r in racers {
            r.await
                .expect("join")
                .unwrap_or_else(|e| panic!("round {round}: put: {e}"));
        }
        let versions: Vec<i64> = store
            .history("Patient", "p")
            .await
            .expect("history")
            .iter()
            .map(|h| h.version_id)
            .collect();
        assert!(versions.windows(2).all(|w| w[0] > w[1]), "{versions:?}");
    }
    let breaks = store.verify_audit().await.expect("verify");
    assert!(breaks.is_empty(), "{breaks:?}");
    store.drop_schema().await.expect("drop");
}

/// The server ends a deadlock by failing the lighter transaction. When that is
/// the purge, it is retried like any other write.
#[tokio::test]
async fn a_purge_that_loses_a_deadlock_is_retried() {
    let Some(store) = fresh("fhir_mariadb_ord_dead").await else {
        return;
    };
    put(&store, patient("p")).await;
    store
        .exec_raw("CREATE TABLE `fhir_mariadb_ord_dead`.`ballast` (`x` INT)")
        .await
        .expect("ballast");
    let mut heavy = raw().await;
    let rows: Vec<String> = (0..500).map(|i| format!("({i})")).collect();
    for sql in [
        "BEGIN".to_string(),
        format!(
            "INSERT INTO `fhir_mariadb_ord_dead`.`ballast` VALUES {}",
            rows.join(",")
        ),
        "SELECT `id` FROM `fhir_mariadb_ord_dead`.`patient_history` WHERE `id` = 'p' FOR UPDATE"
            .to_string(),
    ] {
        heavy.query_drop(&sql).await.expect(&sql);
    }
    let purge = tokio::spawn({
        let store = store.clone();
        async move { store.purge("Patient", "p", &Audit::default()).await }
    });
    // The purge locks the current row, then waits for the history row.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!purge.is_finished(), "the purge met no lock");
    heavy
        .query_drop(
            "SELECT `id` FROM `fhir_mariadb_ord_dead`.`patient` WHERE `id` = 'p' FOR UPDATE",
        )
        .await
        .expect("the heavier transaction survives");
    heavy.query_drop("ROLLBACK").await.expect("rollback");
    let report = purge.await.expect("join").expect("retried");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 1);
    store.drop_schema().await.expect("drop");
}

/// A writer that waited is stamped when it writes, not when it started to wait.
#[tokio::test]
async fn a_version_is_stamped_after_the_wait_for_the_lock() {
    let Some(store) = fresh("fhir_mariadb_ord_time").await else {
        return;
    };
    put(&store, patient("p")).await;
    let mut holder = raw().await;
    holder.query_drop("BEGIN").await.expect("begin");
    holder
        .query_drop(
            "SELECT `id` FROM `fhir_mariadb_ord_time`.`patient` WHERE `id` = 'p' FOR UPDATE",
        )
        .await
        .expect("hold");
    let (a, b) = (spawn_put(&store, "p"), spawn_put(&store, "p"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!a.is_finished() && !b.is_finished());
    // Stamped by the same clock, while the other two wait.
    put(&store, patient("marker")).await;
    holder.query_drop("COMMIT").await.expect("release");
    a.await.expect("join").expect("put");
    b.await.expect("join").expect("put");

    let marker = &store.history("Patient", "marker").await.expect("history")[0].last_updated;
    let p = store.history("Patient", "p").await.expect("history");
    let times: Vec<&String> = p.iter().map(|h| &h.last_updated).collect();
    assert_eq!(times.len(), 3);
    assert!(
        times[0] >= times[1] && times[1] > marker,
        "{times:?} {marker}"
    );
    store.drop_schema().await.expect("drop");
}

/// Whatever the clock says, no version is older than the one before it, and the
/// chain still verifies.
#[tokio::test]
async fn a_version_is_never_older_than_the_one_before_it() {
    const AHEAD: &str = "2999-01-01 00:00:00.000001";
    let Some(store) = fresh("fhir_mariadb_ord_clock").await else {
        return;
    };
    // A deletion written while the clock was wrong. It carries no digests, as
    // rows from before the chain do not.
    store
        .exec_raw(&format!(
            "INSERT INTO `fhir_mariadb_ord_clock`.`patient_history` \
             (`id`, `version_id`, `last_updated`, `op`, `actor`) \
             VALUES ('p', 1, '{AHEAD}', 'D', 'test')"
        ))
        .await
        .expect("seed");
    put(&store, patient("p")).await;
    store
        .delete("Patient", "p", &Audit::default())
        .await
        .expect("delete");
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(history.len(), 3);
    assert!(history.iter().all(|h| h.last_updated == AHEAD));
    store
        .purge("Patient", "p", &Audit::default())
        .await
        .expect("purge");
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!((history.len(), history[0].op), (1, 'X'));
    assert_eq!(history[0].last_updated, AHEAD);
    store.drop_schema().await.expect("drop");
}

/// `M14.32`: the lock belongs to the session, not to the transaction, so it must
/// be given up after a write, after a failed write and after an abandoned one.
#[tokio::test]
async fn a_write_gives_its_lock_up_however_it_ends() {
    let Some(store) = fresh("fhir_mariadb_ord_free").await else {
        return;
    };
    let other = connect(store.map()).await;
    // Also where the DSN says not to reset pooled connections.
    let dsn = format!("{}&reset_connection=false", one_connection_dsn());
    let store = MariaDbStore::connect_with(&dsn, store.map().clone(), SslMode::Disabled)
        .await
        .expect("connect");
    let soon = |what: &'static str| {
        let other = &other;
        async move {
            let (doc, audit) = (patient("p"), Audit::default());
            let write = other.put(&doc, &audit);
            tokio::time::timeout(Duration::from_secs(10), write)
                .await
                .unwrap_or_else(|_| panic!("the lock outlived {what}"))
                .expect("put");
        }
    };
    put(&store, patient("p")).await;
    soon("a write").await;

    store
        .exec_raw(
            "CREATE TRIGGER `fhir_mariadb_ord_free`.`obstacle` BEFORE INSERT \
             ON `fhir_mariadb_ord_free`.`patient` FOR EACH ROW \
             SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'obstacle'",
        )
        .await
        .expect("obstacle");
    store
        .put(&patient("p"), &Audit::default())
        .await
        .expect_err("a write that fails");
    store
        .exec_raw("DROP TRIGGER `fhir_mariadb_ord_free`.`obstacle`")
        .await
        .expect("clear");
    soon("a failed write").await;

    let mut holder = raw().await;
    holder.query_drop("BEGIN").await.expect("begin");
    holder
        .query_drop(
            "SELECT `id` FROM `fhir_mariadb_ord_free`.`patient` WHERE `id` = 'p' FOR UPDATE",
        )
        .await
        .expect("hold");
    let audit = Audit::default();
    let doc = patient("p");
    tokio::time::timeout(Duration::from_secs(1), store.put(&doc, &audit))
        .await
        .expect_err("abandoned while it waits");
    holder.query_drop("COMMIT").await.expect("release");
    soon("an abandoned write").await;
    store.drop_schema().await.expect("drop");
}
