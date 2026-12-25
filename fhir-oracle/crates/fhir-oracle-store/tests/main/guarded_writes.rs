//! A write or delete under a version precondition (`H5.4a`, `H5.4c`, `H5.4e`),
//! and the time a version carries.

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::{Audit, StoreError, oracle::OracleStore as Store};
use serde_json::{Value, json};

use crate::common;

const WRITERS: i64 = 6;

fn map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("map");
    map.resources.retain(|k, _| k == "Patient");
    map.schema = "R5".to_string();
    map
}

async fn fresh() -> Option<Arc<Store>> {
    let connect = common::dsn()?.to_string();
    let user = std::env::var("FHIR_ORACLE_TEST_USER").ok()?;
    let password = std::env::var("FHIR_ORACLE_TEST_PASSWORD").ok()?;
    let map = map();
    let store = Store::connect(&user, &password, &connect, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.ok();
    store.init("guarded").await.expect("init");
    Some(Arc::new(store))
}

fn patient(id: &str, n: i64) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": format!("F{n}")}]})
}

/// The conflict's `(expected, found)`.
fn conflict<T: std::fmt::Debug>(r: Result<T, StoreError>) -> (i64, i64) {
    match r {
        Err(StoreError::Conflict { expected, found }) => (expected, found),
        other => panic!("expected a version conflict, got {other:?}"),
    }
}

async fn versions(store: &Store, id: &str) -> Vec<(i64, char)> {
    let history = store.history("Patient", id).await.expect("history");
    history.iter().map(|h| (h.version_id, h.op)).collect()
}

#[tokio::test]
async fn a_guarded_write_happens_only_at_the_expected_version() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let put = async |n, expected| store.put_audited(&patient("p", n), expected, &audit).await;

    assert_eq!(conflict(put(1, Some(1)).await), (1, 0));
    assert!(versions(&store, "p").await.is_empty());

    let first = put(1, Some(0)).await.expect("no current resource");
    assert_eq!((first.id.as_str(), first.version_id), ("p", 1));
    assert!(first.created);
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(first.last_updated, history[0].last_updated);

    assert_eq!(conflict(put(2, Some(0)).await), (0, 1));
    let second = put(2, Some(1)).await.expect("current version");
    assert_eq!((second.version_id, second.created), (2, false));
    assert_eq!(conflict(put(3, Some(1)).await), (1, 2));
    assert_eq!(put(3, None).await.expect("unguarded").version_id, 3);
    assert_eq!(versions(&store, "p").await, [(3, 'U'), (2, 'U'), (1, 'C')]);
    let got = store.get("Patient", "p").await.expect("get").expect("p");
    assert_eq!(got, patient("p", 3));

    // Deleted: only "no current resource" matches, and versions go on.
    assert!(
        store
            .delete_audited("Patient", "p", &audit)
            .await
            .expect("d")
    );
    assert_eq!(conflict(put(5, Some(4)).await), (4, 4));
    let again = put(5, Some(0)).await.expect("recreated");
    assert_eq!((again.version_id, again.created), (5, true));
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_guarded_delete_happens_only_at_the_expected_version() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let delete = async |id: &str, expected| {
        store
            .delete_expected_audited("Patient", id, expected, &audit)
            .await
    };

    for id in ["gone", ""] {
        assert!(!delete(id, None).await.expect("unguarded"));
        assert!(!delete(id, Some(0)).await.expect("no current resource"));
        assert_eq!(conflict(delete(id, Some(1)).await), (1, 0));
    }

    for n in 1..=2 {
        store.put(&patient("g", n), &audit).await.expect("put");
    }
    assert_eq!(conflict(delete("g", Some(1)).await), (1, 2));
    assert_eq!(conflict(delete("g", Some(0)).await), (0, 2));
    assert!(store.get("Patient", "g").await.expect("get").is_some());
    assert_eq!(versions(&store, "g").await.len(), 2);

    assert!(delete("g", Some(2)).await.expect("current version"));
    assert!(store.get("Patient", "g").await.expect("get").is_none());
    assert_eq!(conflict(delete("g", Some(2)).await), (2, 3));
    assert_eq!(conflict(delete("g", Some(3)).await), (3, 3));
    assert!(!delete("g", Some(0)).await.expect("already gone"));
    assert!(
        !store
            .delete_audited("Patient", "g", &audit)
            .await
            .expect("d")
    );
    assert_eq!(versions(&store, "g").await.len(), 3);
    store.drop_schema().await.expect("drop");
}

/// Of several writers that read one version, one wins, and the others are told
/// of the conflict rather than of a lock or a constraint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_of_several_guarded_writers_wins() {
    let Some(store) = fresh().await else { return };
    for round in 0..10 {
        let id = format!("r{round}");
        for expected in 0..=1 {
            let racers: Vec<_> = (0..WRITERS)
                .map(|n| {
                    let (store, id) = (store.clone(), id.clone());
                    tokio::spawn(async move {
                        let audit = Audit::cli();
                        // Half of those that expect a resource delete it.
                        if expected == 1 && n % 2 == 0 {
                            store
                                .delete_expected_audited("Patient", &id, Some(1), &audit)
                                .await
                                .map(|deleted| assert!(deleted))
                        } else {
                            store
                                .put_audited(&patient(&id, n), Some(expected), &audit)
                                .await
                                .map(drop)
                        }
                    })
                })
                .collect();
            let mut won = 0;
            for racer in racers {
                match racer.await.expect("join") {
                    Ok(()) => won += 1,
                    Err(StoreError::Conflict { .. }) => {}
                    Err(e) => panic!("round {round}, expecting {expected}: {e}"),
                }
            }
            assert_eq!(won, 1, "round {round}, expecting {expected}");
        }
        assert_eq!(versions(&store, &id).await.len(), 2);
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// A writer that waited for another carries a later time than it, not the time
/// it began to wait (F-197, F-226).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn times_rise_with_versions_when_writers_wait() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    store.put(&patient("p", 0), &audit).await.expect("seed");
    for _ in 0..10 {
        let racers: Vec<_> = (0..WRITERS)
            .map(|n| {
                let store = store.clone();
                tokio::spawn(async move { store.put(&patient("p", n), &Audit::cli()).await })
            })
            .collect();
        for racer in racers {
            racer.await.expect("join").expect("put");
        }
    }
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(history.len(), 61);
    for pair in history.windows(2) {
        assert!(
            pair[0].last_updated >= pair[1].last_updated,
            "version {} is older than {}",
            pair[0].version_id,
            pair[1].version_id
        );
    }
    store.drop_schema().await.expect("drop");
}

/// Nor is a version older than the one before it when the clock was set back.
#[tokio::test]
async fn times_do_not_follow_a_clock_that_was_set_back() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    // A deletion written while the clock was wrong, without digests, as rows
    // from before the chain are.
    store
        .exec_raw(
            r#"INSERT INTO "patient_history" ("id", "version_id", "last_updated", "op", "actor")
               VALUES ('p', 1, TIMESTAMP '2999-01-01 00:00:00.000001', 'D', 'test')"#,
        )
        .await
        .expect("seed");
    let put = store.put(&patient("p", 2), &audit).await.expect("put");
    assert_eq!(put.version_id, 2);
    store.delete("Patient", "p", &audit).await.expect("delete");
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(history.len(), 3);
    for h in &history {
        assert_eq!(
            h.last_updated, "2999-01-01T00:00:00.000001",
            "version {}",
            h.version_id
        );
    }
    store.purge("Patient", "p", &audit).await.expect("purge");
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(history[0].last_updated, "2999-01-01T00:00:00.000001");
    store.drop_schema().await.expect("drop");
}
