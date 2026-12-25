//! Several writes in one transaction, whether a resource is deleted, and the
//! history of a type or of everything (`P6.3`).

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::{
    Audit, HistEntry, ResourceStatus, StoreError, TxOp, TxOutcome, oracle::OracleStore as Store,
};
use serde_json::{Value, json};

use crate::common;

const RACERS: i64 = 6;
const ROUNDS: i64 = 12;

fn map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("map");
    map.resources
        .retain(|k, _| k == "Patient" || k == "Organization");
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
    store.init("transact").await.expect("init");
    Some(Arc::new(store))
}

fn patient(id: &str, n: i64) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": format!("F{n}")}]})
}

async fn versions(store: &Store, id: &str) -> Vec<(i64, char)> {
    let history = store.history("Patient", id).await.expect("history");
    history.iter().map(|h| (h.version_id, h.op)).collect()
}

fn organization(id: &str, n: i64) -> Value {
    json!({"resourceType": "Organization", "id": id, "name": format!("O{n}")})
}

fn put(resource: Value, expected: Option<i64>) -> TxOp {
    TxOp::Put { resource, expected }
}

fn delete(rtype: &str, id: &str) -> TxOp {
    TxOp::Delete {
        rtype: rtype.to_string(),
        id: id.to_string(),
    }
}

#[tokio::test]
async fn a_transaction_happens_as_a_whole_or_not_at_all() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    assert!(store.transact(&[]).await.expect("empty").is_empty());

    store.put(&patient("old", 0), &audit).await.expect("seed");
    let done = store
        .transact_audited(
            &[
                put(patient("new", 1), Some(0)),
                put(organization("o", 1), None),
                delete("Patient", "old"),
                delete("Patient", "gone"),
                put(patient("new", 2), Some(1)),
            ],
            &Audit::principal("alice", "test"),
        )
        .await
        .expect("transaction");
    let shape: Vec<_> = done
        .iter()
        .map(|o| match o {
            TxOutcome::Put(p) => (p.id.as_str(), p.version_id, p.created),
            TxOutcome::Delete(gone) => ("", 0, *gone),
        })
        .collect();
    assert_eq!(
        shape,
        [
            ("new", 1, true),
            ("o", 1, true),
            ("", 0, true),
            ("", 0, false),
            ("new", 2, false)
        ]
    );
    assert_eq!(versions(&store, "new").await, [(2, 'U'), (1, 'C')]);
    assert_eq!(versions(&store, "old").await, [(2, 'D'), (1, 'C')]);

    // The last write fails, for each reason one can. The first ones vanish.
    let no_id = json!({"resourceType": "Patient"});
    for (last, why) in [
        (put(patient("new", 9), Some(1)), "version"),
        (put(no_id, None), "id"),
        (
            put(json!({"resourceType": "Nope", "id": "x"}), None),
            "type",
        ),
        (delete("Nope", "x"), "type"),
    ] {
        let failed = store
            .transact(&[
                put(patient("late", 1), None),
                delete("Patient", "new"),
                last,
            ])
            .await;
        match (why, failed) {
            ("version", Err(StoreError::Conflict { expected, found })) => {
                // Deleted earlier in the same transaction, at version 3.
                assert_eq!((expected, found), (1, 3));
            }
            ("version", other) => panic!("expected a conflict, got {other:?}"),
            (_, failed) => assert!(failed.is_err(), "{why}"),
        }
        assert!(versions(&store, "late").await.is_empty(), "{why}");
        assert_eq!(versions(&store, "new").await, [(2, 'U'), (1, 'C')], "{why}");
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// Transactions over the same ids in opposite orders neither wait for each other
/// for ever nor mix: what one wrote last, it wrote everywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_transactions_over_the_same_ids_all_succeed() {
    let Some(store) = fresh().await else { return };
    for round in 0..ROUNDS {
        // The ids are new in each round: there is no row to lock yet.
        let ids: Vec<String> = (0..4).map(|n| format!("t{round}-{n}")).collect();
        let racers: Vec<_> = (0..RACERS)
            .map(|n| {
                let (store, mut ids) = (store.clone(), ids.clone());
                if n % 2 == 0 {
                    ids.reverse();
                }
                tokio::spawn(async move {
                    let ops: Vec<_> = ids.iter().map(|id| put(patient(id, n), None)).collect();
                    store.transact(&ops).await
                })
            })
            .collect();
        for racer in racers {
            racer.await.expect("join").expect("transaction");
        }
        let mut last = Vec::new();
        for id in &ids {
            assert_eq!(versions(&store, id).await.len(), 6, "round {round}");
            let mut current = store
                .get("Patient", id)
                .await
                .expect("get")
                .expect("current");
            last.push(current["name"].take());
        }
        last.dedup();
        assert_eq!(last.len(), 1, "round {round}: {last:?}");
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_status_tells_deleted_from_unknown() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let status = async |id: &str| store.status("Patient", id).await.expect("status");
    assert_eq!(status("s").await, ResourceStatus::Unknown);
    assert_eq!(status("").await, ResourceStatus::Unknown);
    store.put(&patient("s", 1), &audit).await.expect("put");
    store.put(&patient("s", 2), &audit).await.expect("put");
    assert_eq!(status("s").await, ResourceStatus::Active(2));
    store.delete("Patient", "s", &audit).await.expect("delete");
    assert_eq!(status("s").await, ResourceStatus::Deleted(3));

    // An erasure leaves a marker (`M3.18a`), which is not a resource either.
    let live = store.put(&patient("s", 4), &audit).await.expect("put");
    assert_eq!(status("s").await, ResourceStatus::Active(live.version_id));
    store.purge("Patient", "s", &audit).await.expect("purge");
    assert!(store.get("Patient", "s").await.expect("get").is_none());
    let marker = versions(&store, "s").await[0].0;
    assert_eq!(status("s").await, ResourceStatus::Deleted(marker));
    let again = store.put(&patient("s", 5), &audit).await.expect("put");
    assert!(again.version_id > marker);
    assert_eq!(status("s").await, ResourceStatus::Active(again.version_id));
    let unknown = store.status("Nope", "s").await;
    assert!(matches!(unknown, Err(StoreError::Unsupported(_))));
    store.drop_schema().await.expect("drop");
}

/// Another session has written the id and not yet committed, so there is no row
/// to find or lock, and the insert waits on the primary key. The loser is told
/// which version won, not that the database failed (`M14.42`).
#[tokio::test(flavor = "multi_thread")]
async fn a_create_that_loses_on_the_primary_key_is_a_version_conflict() {
    let Some(store) = fresh().await else { return };
    let setting = |name: &str| std::env::var(name).expect("set, or fresh() returned nothing");
    let user = setting("FHIR_ORACLE_TEST_USER");
    let password = setting("FHIR_ORACLE_TEST_PASSWORD");
    let connect = common::dsn().expect("dsn");
    let other = oracle::Connection::connect(user, password, connect).expect("second session");
    other
        .execute(
            "INSERT INTO \"R5\".\"patient\" (\"id\", \"version_id\", \"last_updated\") \
             VALUES ('raced', 1, SYSTIMESTAMP)",
            &[],
        )
        .expect("insert");

    let racing = store.clone();
    let write = tokio::spawn(async move {
        let ops = [put(patient("raced", 2), Some(0))];
        racing.transact_audited(&ops, &Audit::cli()).await
    });
    // Until the other session ends, the write can neither succeed nor fail.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(!write.is_finished());
    other.commit().expect("commit");
    let lost = write.await.expect("join");
    assert!(
        matches!(
            lost,
            Err(StoreError::Conflict {
                expected: 0,
                found: 1
            })
        ),
        "{lost:?}"
    );
    store.drop_schema().await.expect("drop");
}

/// A stored time as a client would write it in `_since`.
fn instant(stored: &str) -> String {
    format!("{}Z", stored.replace(' ', "T"))
}

#[tokio::test]
async fn a_history_page_holds_the_newest_versions_of_every_type() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let page = async |rtype, count, since: Option<&str>| {
        let entries = store.history_page(rtype, count, since).await?;
        let name = |(rtype, id, h): (String, String, HistEntry)| {
            format!("{rtype}/{id}/{}{}", h.version_id, h.op)
        };
        Ok::<_, StoreError>(entries.into_iter().map(name).collect::<Vec<_>>())
    };
    assert!(page(None, 10, None).await.expect("empty").is_empty());

    store.put(&patient("a", 1), &audit).await.expect("put");
    store.put(&organization("o", 1), &audit).await.expect("put");
    store.put(&patient("b", 1), &audit).await.expect("put");
    store.put(&patient("a", 2), &audit).await.expect("put");
    store.delete("Patient", "b", &audit).await.expect("delete");
    store.put(&organization("o", 2), &audit).await.expect("put");
    let all = [
        "Organization/o/2U",
        "Patient/b/2D",
        "Patient/a/2U",
        "Patient/b/1C",
        "Organization/o/1C",
        "Patient/a/1C",
    ];
    for count in 1..=7 {
        let got = page(None, count, None).await.expect("page");
        let want = all.len().min(usize::try_from(count).expect("small"));
        assert_eq!(got, all[..want], "count {count}");
    }
    let organizations = page(Some("Organization"), 10, None).await;
    assert_eq!(organizations.expect("page"), [all[0], all[4]]);

    // The bodies belong to their versions.
    let entries = store.history_page(None, 1000, None).await.expect("page");
    assert_eq!(entries[1].2.resource, None);
    assert_eq!(entries[2].2.resource, Some(patient("a", 2)));
    assert_eq!(entries[5].2.resource, Some(patient("a", 1)));

    // From an instant on, that instant included, but nothing from before it.
    let since = instant(&entries[2].2.last_updated);
    assert_eq!(page(None, 10, Some(&since)).await.expect("since"), all[..3]);
    assert_eq!(
        page(Some("Patient"), 10, Some(&since))
            .await
            .expect("since"),
        all[1..3]
    );
    let after = since.replace('Z', "1Z");
    assert_eq!(page(None, 10, Some(&after)).await.expect("since"), all[..2]);
    let late = page(None, 10, Some("2999-01-01T00:00:00+02:00")).await;
    assert!(late.expect("late").is_empty());

    for count in [i64::MIN, 0, 1001] {
        let refused = page(None, count, None).await;
        assert!(
            matches!(refused, Err(StoreError::Unsupported(_))),
            "{count}"
        );
    }
    for since in ["2026-12-25T07:00:00", "2026-12-25", "now"] {
        let refused = page(None, 10, Some(since)).await;
        assert!(
            matches!(refused, Err(StoreError::Unsupported(_))),
            "{since}"
        );
    }
    let unknown = page(Some("Nope"), 10, None).await;
    assert!(matches!(unknown, Err(StoreError::Unsupported(_))));
    store.drop_schema().await.expect("drop");
}
