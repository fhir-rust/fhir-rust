//! Conditional create and delete (`H5.4b`, `H5.4d`, `H5.4e`, `T11.6`).

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::{Audit, CondCreate, CondDelete, StoreError, oracle::OracleStore as Store};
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
    store.init("conditional").await.expect("init");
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

fn criteria(family: &str) -> Vec<(String, String)> {
    vec![("family".to_string(), family.to_string())]
}

#[tokio::test]
async fn a_conditional_create_writes_only_when_nothing_matches() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let create = async |family: &str, body: &Value| {
        store
            .conditional_create_audited("Patient", &criteria(family), body, &audit)
            .await
    };

    match create("F1", &patient("a", 1)).await.expect("create") {
        CondCreate::Created(put) => {
            assert_eq!(
                (put.id.as_str(), put.version_id, put.created),
                ("a", 1, true)
            );
            let history = store.history("Patient", "a").await.expect("history");
            assert_eq!(put.last_updated, history[0].last_updated);
        }
        other => panic!("expected a create, got {other:?}"),
    }
    // One match is returned as it is, whatever the body says.
    for body in [patient("b", 1), json!({"resourceType": "Patient"})] {
        match create("F1", &body).await.expect("existing") {
            CondCreate::Existing(id) => assert_eq!(id, "a"),
            other => panic!("expected the existing one, got {other:?}"),
        }
    }
    assert_eq!(versions(&store, "a").await, [(1, 'C')]);
    assert!(versions(&store, "b").await.is_empty());

    // No match, but the id is taken: never a replacement (H5.4e).
    assert_eq!(conflict(create("F9", &patient("a", 9)).await), (0, 1));
    assert_eq!(versions(&store, "a").await, [(1, 'C')]);
    // Several matches: the caller has to be more precise.
    store.put(&patient("b", 1), &audit).await.expect("put");
    let several = create("F1", &patient("c", 1)).await.expect("several");
    assert!(matches!(several, CondCreate::Multiple), "{several:?}");
    assert!(versions(&store, "c").await.is_empty());

    // A deleted id is free again, and its versions go on.
    store.delete("Patient", "a", &audit).await.expect("delete");
    let again = store
        .conditional_create("Patient", &criteria("F9"), &patient("a", 9))
        .await
        .expect("recreate");
    match again {
        CondCreate::Created(put) => assert_eq!((put.version_id, put.created), (3, true)),
        other => panic!("expected a create, got {other:?}"),
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// The criteria are for one type and the body is of another: the criteria would go
/// on matching nothing, and every repetition would create one more (`H5.4g`).
#[tokio::test]
async fn a_conditional_create_refuses_a_resource_of_another_type() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let body = json!({"resourceType": "Organization", "id": "o", "name": "F1"});
    let create = async || {
        store
            .conditional_create_audited("Patient", &criteria("F1"), &body, &audit)
            .await
    };
    let refused = create().await;
    assert!(
        matches!(refused, Err(StoreError::Unsupported(_))),
        "{refused:?}"
    );
    let history = store.history("Organization", "o").await.expect("history");
    assert!(history.is_empty());
    // With a match nothing is written, so the body does not matter.
    store.put(&patient("a", 1), &audit).await.expect("put");
    let existing = create().await.expect("existing");
    assert!(matches!(existing, CondCreate::Existing(id) if id == "a"));
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_conditional_delete_removes_only_a_single_match() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let delete = async |family: &str| {
        store
            .conditional_delete_audited("Patient", &criteria(family), &audit)
            .await
            .expect("conditional delete")
    };
    for (id, n) in [("a", 1), ("b", 1), ("c", 2)] {
        store.put(&patient(id, n), &audit).await.expect("put");
    }
    assert_eq!(delete("F9").await, CondDelete::NoMatch);
    assert_eq!(delete("F1").await, CondDelete::Multiple);
    assert_eq!(delete("F2").await, CondDelete::Deleted);
    assert_eq!(delete("F2").await, CondDelete::NoMatch);
    assert_eq!(versions(&store, "c").await, [(2, 'D'), (1, 'C')]);
    for id in ["a", "b"] {
        assert_eq!(versions(&store, id).await, [(1, 'C')]);
    }
    let by_id = [("_id".to_string(), "a".to_string())];
    let out = store.conditional_delete("Patient", &by_id).await;
    assert_eq!(out.expect("by id"), CondDelete::Deleted);
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// Criteria that narrow nothing, or that the store cannot apply, are refused:
/// acting on "the one match" of those would hit whatever is alone (H5.4d).
#[tokio::test]
async fn criteria_that_narrow_nothing_are_refused() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    store.put(&patient("a", 1), &audit).await.expect("put");
    let unknown = vec![("nope".to_string(), "x".to_string())];
    for bad in [
        vec![],
        criteria(""),
        criteria("F1,"),
        criteria("\u{301}"),
        unknown,
    ] {
        let deleted = store.conditional_delete("Patient", &bad).await;
        assert!(
            matches!(deleted, Err(StoreError::Unsupported(_))),
            "{bad:?}: {deleted:?}"
        );
        let created = store
            .conditional_create("Patient", &bad, &patient("b", 2))
            .await;
        assert!(
            matches!(created, Err(StoreError::Unsupported(_))),
            "{bad:?}: {created:?}"
        );
    }
    let deleted = store.conditional_delete("Nope", &criteria("F1")).await;
    assert!(matches!(deleted, Err(StoreError::Unsupported(_))));
    assert_eq!(versions(&store, "a").await, [(1, 'C')]);
    assert!(versions(&store, "b").await.is_empty());
    store.drop_schema().await.expect("drop");
}

/// The race `If-None-Exist` exists for: several callers submit the same
/// person at once, and one of them ends up in the chart (T11.6).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_conditional_creates_make_one_resource() {
    let Some(store) = fresh().await else { return };
    for round in 0..ROUNDS {
        let racers: Vec<_> = (0..RACERS)
            .map(|n| {
                let store = store.clone();
                tokio::spawn(async move {
                    let mut same = criteria(&format!("F{round}"));
                    same.push(("active".to_string(), "true".to_string()));
                    // The order of the criteria makes no difference.
                    if n % 2 == 0 {
                        same.reverse();
                    }
                    let mut body = patient(&format!("r{round}-{n}"), round);
                    body["active"] = json!(true);
                    store.conditional_create("Patient", &same, &body).await
                })
            })
            .collect();
        let (mut created, mut existing) = (Vec::new(), Vec::new());
        for racer in racers {
            match racer.await.expect("join").expect("conditional create") {
                CondCreate::Created(put) => created.push(put.id),
                CondCreate::Existing(id) => existing.push(id),
                CondCreate::Multiple => panic!("round {round}: several were created"),
            }
        }
        assert_eq!(created.len(), 1, "round {round}: {created:?}");
        assert!(existing.iter().all(|id| *id == created[0]), "round {round}");
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// What a conditional delete removes still matches when it is removed, though
/// it is being changed at the same time (H5.4b); and of several deletes, one
/// reports it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_racing_conditional_delete_removes_only_what_matches() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    for round in 0..ROUNDS {
        let id = format!("d{round}");
        // Only the first of these names meets the criteria.
        let (matching, other) = (2 * round, 2 * round + 1);
        store
            .put(&patient(&id, matching), &audit)
            .await
            .expect("seed");
        let racers: Vec<_> = (0..RACERS)
            .map(|n| {
                let (store, id) = (store.clone(), id.clone());
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        let family = criteria(&format!("F{matching}"));
                        let out = store.conditional_delete("Patient", &family).await;
                        usize::from(out.expect("conditional delete") == CondDelete::Deleted)
                    } else {
                        let body = patient(&id, other);
                        store.put(&body, &Audit::cli()).await.expect("put");
                        0
                    }
                })
            })
            .collect();
        let mut reported = 0;
        for racer in racers {
            reported += racer.await.expect("join");
        }
        let history = store.history("Patient", &id).await.expect("history");
        let deleted: Vec<_> = history.windows(2).filter(|w| w[0].op == 'D').collect();
        assert_eq!(deleted.len(), reported, "round {round}");
        for pair in deleted {
            assert_eq!(
                pair[1].resource.as_ref(),
                Some(&patient(&id, matching)),
                "round {round}: version {} did not match",
                pair[1].version_id
            );
        }
    }
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}
