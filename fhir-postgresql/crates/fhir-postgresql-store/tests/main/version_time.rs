//! `last_updated` never runs backwards along a resource's versions (M14.17), so
//! a client that polls history with `_since` does not miss one.

use fhir_postgresql_store::{CondCreate, CondDelete};
use serde_json::json;

use crate::support::{fresh, params, raw, wait_until_blocked};

/// A writer that began first and waited longest writes the last version. Its
/// time must be the latest too.
#[tokio::test]
async fn a_writer_that_waited_gets_a_later_time() {
    let Some(store) = fresh("cov_time", &["Patient"]).await else {
        return;
    };
    let store = std::sync::Arc::new(store);
    let patient = |id: &str, family: &str| json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]});
    store.put(&patient("held", "Held")).await.expect("seed");

    let mut holder = raw().await;
    let watch = raw().await;
    let pid: i32 = watch_pid(&holder).await;
    let hold = holder.transaction().await.expect("begin");
    hold.execute(
        "SELECT 1 FROM cov_time.patient WHERE id = 'held' FOR UPDATE",
        &[],
    )
    .await
    .expect("hold");

    // Waits for the row, holding the lock on these criteria.
    let first = store.clone();
    let deleting = tokio::spawn(async move {
        first
            .conditional_delete("Patient", &params(&[("family", "Held")]))
            .await
    });
    wait_until_blocked(&watch, pid, 1).await;
    // Begins now, and waits for the criteria lock.
    let second = store.clone();
    let late = patient("x", "Late");
    let creating = tokio::spawn(async move {
        second
            .conditional_create("Patient", &params(&[("family", "Held")]), &late)
            .await
    });
    wait_until_blocked(&watch, pid, 2).await;

    // Two versions while it waits.
    store.put(&patient("x", "Early")).await.expect("put");
    assert!(store.delete("Patient", "x").await.expect("delete"));
    hold.rollback().await.expect("release");
    let deleted = deleting.await.expect("join").expect("delete");
    assert!(matches!(deleted, CondDelete::Deleted));
    let created = creating.await.expect("join").expect("create");
    assert!(matches!(created, CondCreate::Created(ref p) if p.version_id == 3));

    let rising: bool = watch
        .query_one(
            "SELECT bool_and(up) FROM ( \
                 SELECT last_updated > lag(last_updated) OVER (ORDER BY version_id) AS up \
                 FROM cov_time.patient_history WHERE id = 'x') q",
            &[],
        )
        .await
        .expect("times")
        .get(0);
    assert!(rising, "a later version has an earlier time");
    let same: bool = watch
        .query_one(
            "SELECT p.last_updated = h.last_updated FROM cov_time.patient p \
             JOIN cov_time.patient_history h USING (id, version_id) WHERE id = 'x'",
            &[],
        )
        .await
        .expect("current")
        .get(0);
    assert!(same, "the current row and its history row disagree");
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

async fn watch_pid(client: &tokio_postgres::Client) -> i32 {
    client
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("pid")
        .get(0)
}

/// A server clock set back must not put a new version before the last one,
/// whichever operation writes it.
#[tokio::test]
async fn a_clock_set_back_does_not_reorder_versions() {
    let Some(store) = fresh("cov_clock", &["Patient"]).await else {
        return;
    };
    let patient = json!({"resourceType": "Patient", "id": "p", "active": true});
    store.put(&patient).await.expect("put");
    store
        .execute_raw_for_test(
            "ALTER TABLE patient_history DISABLE TRIGGER ALL;
             UPDATE patient_history SET last_updated = now() + interval '1 day';
             ALTER TABLE patient_history ENABLE TRIGGER ALL;",
        )
        .await
        .expect("a version from the future");
    let watch = raw().await;
    let behind = || async {
        watch
            .query_one(
                "SELECT count(*) FROM cov_clock.patient_history \
                 WHERE last_updated < now() + interval '1 hour'",
                &[],
            )
            .await
            .expect("count")
            .get::<_, i64>(0)
    };
    store.put(&patient).await.expect("update");
    assert!(store.delete("Patient", "p").await.expect("delete"));
    assert_eq!(behind().await, 0);
    let report = store
        .purge("Patient", "p", &fhir_postgresql_store::Audit::cli())
        .await
        .expect("purge");
    assert_eq!(report.versions_erased, 3);
    assert_eq!(behind().await, 0);
}
