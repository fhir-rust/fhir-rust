//! Adversarial concurrency (spec T11.6). Gated on FHIR_POSTGRESQL_TEST_DB.
//!
//! Each test here corresponds to a defect that a single-threaded test suite
//! cannot see:
//!
//! - **Torn reads (R4.5).** A read spans a base table and many child tables.
//!   Issued as separate statements, a concurrent write between them
//!   reconstructs a resource that never existed. The reader loop below fails
//!   if it ever observes one.
//! - **Conditional-create races (A7.10).** Search-then-write lets two
//!   identical conditional creates both find nothing and both create — a
//!   patient entered twice.
//! - **Optimistic concurrency (D11).** N writers presenting the same
//!   `If-Match` must produce exactly one winner.

use std::path::PathBuf;
use std::sync::Arc;

use fhir_postgresql_store::{CondCreate, Store, StoreError};
use serde_json::{Value, json};

use crate::common;

fn spec_defs() -> Option<PathBuf> {
    let root = std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../fhir/doc/fhir-specifications"
            ))
        });
    let defs = root.join("r5").join("fhir-definitions-json");
    defs.exists().then_some(defs)
}

/// A store on its own schema. The tests in this binary run concurrently by
/// design, so they must not share one — installing and dropping the same
/// schema from three threads collides in `pg_namespace`, which says nothing
/// about the code under test.
async fn test_store(schema: &str) -> Option<Arc<Store>> {
    let _db = common::test_db()?;
    let defs = spec_defs()?;
    let map = Arc::new(fhir_postgresql_gen::generate(&defs, schema).expect("generate"));
    let cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    let store = Store::connect(cfg, map).await.expect("connect");
    store.drop_schema().await.expect("drop");
    assert!(store.init("conc-checksum").await.expect("init"));
    Some(Arc::new(store))
}

/// A patient whose data spans the base table and several child tables, so a
/// torn read has somewhere to show up: `name` (child), `name.given`
/// (grandchild), `telecom` (child), and `active` (base column).
fn patient(id: &str, n: usize) -> Value {
    json!({
        "resourceType": "Patient",
        "id": id,
        "active": n.is_multiple_of(2),
        "name": [{
            "family": format!("Family{n}"),
            "given": [format!("Given{n}"), format!("Middle{n}")]
        }],
        "telecom": [{"system": "phone", "value": format!("{n:06}")}]
    })
}

/// Every field of a resource must come from the same generation.
fn generation(p: &Value) -> Option<String> {
    let family = p.pointer("/name/0/family")?.as_str()?;
    Some(family.trim_start_matches("Family").to_string())
}

fn assert_coherent(p: &Value) -> usize {
    let n: usize = generation(p)
        .expect("family present")
        .parse()
        .expect("generation");
    let given = p.pointer("/name/0/given/0").and_then(Value::as_str);
    let middle = p.pointer("/name/0/given/1").and_then(Value::as_str);
    let phone = p.pointer("/telecom/0/value").and_then(Value::as_str);
    let active = p.get("active").and_then(Value::as_bool);
    assert_eq!(given, Some(format!("Given{n}").as_str()), "torn: {p}");
    assert_eq!(middle, Some(format!("Middle{n}").as_str()), "torn: {p}");
    assert_eq!(phone, Some(format!("{n:06}").as_str()), "torn: {p}");
    assert_eq!(active, Some(n.is_multiple_of(2)), "torn: {p}");
    n
}

#[tokio::test]
async fn reads_never_tear_under_concurrent_writes() {
    let Some(store) = test_store("conc_torn").await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };
    store.put(&patient("torn", 0)).await.expect("seed");

    let writer_store = store.clone();
    let writer = tokio::spawn(async move {
        for n in 1..=200 {
            writer_store.put(&patient("torn", n)).await.expect("write");
        }
    });

    let reader_store = store.clone();
    let reader = tokio::spawn(async move {
        let mut seen = 0usize;
        for _ in 0..600 {
            if let Some(got) = reader_store.get("Patient", "torn").await.expect("read") {
                let n = assert_coherent(&got.resource);
                let expected_version = i64::try_from(n)
                    .expect("generation fits i64")
                    .checked_add(1)
                    .expect("version fits i64");
                assert_eq!(
                    got.version_id, expected_version,
                    "generation {n} paired with version {} (db:R4.5, F-106)",
                    got.version_id
                );
                seen += 1;
            }
        }
        seen
    });

    writer.await.expect("writer");
    let seen = reader.await.expect("reader");
    assert!(seen > 0, "the reader never saw the resource at all");
}

#[tokio::test]
async fn racing_conditional_creates_produce_one_resource() {
    let Some(store) = test_store("conc_cond").await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };
    let criteria = vec![("identifier".to_string(), "urn:mrn|12345".to_string())];
    let resource = json!({
        "resourceType": "Patient",
        "identifier": [{"system": "urn:mrn", "value": "12345"}],
        "name": [{"family": "Race"}]
    });

    let racers: Vec<_> = (0..8)
        .map(|i| {
            let store = store.clone();
            let criteria = criteria.clone();
            let mut resource = resource.clone();
            // Each racer proposes its own id, exactly as the server does.
            resource["id"] = json!(format!("cond-{i}"));
            tokio::spawn(async move {
                store
                    .conditional_create("Patient", &criteria, &resource)
                    .await
            })
        })
        .collect();

    let mut created = 0;
    let mut existing = 0;
    for r in racers {
        match r.await.expect("join").expect("conditional create") {
            CondCreate::Created(_) => created += 1,
            CondCreate::Existing(_) => existing += 1,
            CondCreate::Multiple => panic!("criteria matched several resources"),
        }
    }
    assert_eq!(created, 1, "exactly one racer may create");
    assert_eq!(existing, 7, "the rest must find the winner");

    let all = store
        .search("Patient", &criteria, 100, 0)
        .await
        .expect("search");
    assert_eq!(
        all.len(),
        1,
        "the chart must hold one patient, not {}",
        all.len()
    );
}

#[tokio::test]
async fn racing_if_match_updates_have_one_winner() {
    let Some(store) = test_store("conc_lock").await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };
    let seed = store.put(&patient("lock", 1)).await.expect("seed");

    let racers: Vec<_> = (0..8)
        .map(|n| {
            let store = store.clone();
            let body = patient("lock", 10 + n);
            let expected = seed.version_id;
            tokio::spawn(async move { store.put_if(&body, Some(expected)).await })
        })
        .collect();

    let mut winners = 0;
    let mut conflicts = 0;
    for r in racers {
        match r.await.expect("join") {
            Ok(_) => winners += 1,
            Err(StoreError::Conflict { .. }) => conflicts += 1,
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert_eq!(winners, 1, "exactly one If-Match writer may win");
    assert_eq!(conflicts, 7);
}

// Audit F-121 on this port. A writer's `SELECT … FOR UPDATE` on the base row is
// not enough by itself: a write replaces that row (delete and insert), so a
// writer waiting on it wakes to find no row, and an id with no row has nothing
// to lock at all.

use fhir_postgresql_store::{Audit, CondDelete};

use crate::support::{fresh, params};

const RACERS: usize = 8;
const ROUNDS: usize = 10;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_unguarded_updates_all_succeed_with_distinct_versions() {
    let Some(store) = fresh("conc_put", &["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    store.put(&patient("u", 0)).await.expect("seed");
    let racers: Vec<_> = (1..=RACERS)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move { store.put(&patient("u", n)).await })
        })
        .collect();
    let mut versions = Vec::new();
    for r in racers {
        let out = r.await.expect("join").expect("an unguarded write");
        assert!(!out.created, "the resource existed throughout");
        versions.push(out.version_id);
    }
    versions.sort_unstable();
    assert_eq!(versions, (2..=RACERS as i64 + 1).collect::<Vec<_>>());
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_creates_expecting_nothing_get_one_winner_and_conflicts() {
    let Some(store) = fresh("conc_create0", &["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    for round in 0..ROUNDS {
        let id = format!("n-{round}");
        let racers: Vec<_> = (0..RACERS)
            .map(|n| {
                let store = store.clone();
                let body = patient(&id, n);
                tokio::spawn(async move { store.put_if(&body, Some(0)).await })
            })
            .collect();
        let mut won = 0;
        for r in racers {
            match r.await.expect("join") {
                Ok(_) => won += 1,
                Err(StoreError::Conflict { expected, found }) => {
                    assert_eq!((expected, found), (0, 1));
                }
                Err(e) => panic!("losers must see Conflict: {e}"),
            }
        }
        assert_eq!(won, 1, "round {round}");
    }
}

/// The resource exists before, during and after the update, so a delete racing
/// it must always find something to delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_racing_an_update_is_not_silently_dropped() {
    let Some(store) = fresh("conc_delete", &["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    for round in 0..ROUNDS * 3 {
        let id = format!("d-{round}");
        store.put(&patient(&id, 0)).await.expect("seed");
        let writer = {
            let store = store.clone();
            let body = patient(&id, 1);
            tokio::spawn(async move { store.put(&body).await })
        };
        let deleter = {
            let store = store.clone();
            let id = id.clone();
            tokio::spawn(async move { store.delete("Patient", &id).await })
        };
        writer.await.expect("join").expect("update");
        assert!(
            deleter.await.expect("join").expect("delete"),
            "round {round}: the delete reported nothing to delete"
        );
    }
}

/// The match a conditional delete acts on must still hold when it deletes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conditional_delete_rechecks_the_match_under_the_row_lock() {
    let Some(store) = fresh("conc_conddel", &["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    store
        .put(&json!({"resourceType": "Patient", "id": "c", "active": true}))
        .await
        .expect("seed");

    // Another transaction changes the row so it no longer matches, and has not
    // committed when the conditional delete does its search.
    let cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    let (mut other, conn) = cfg.connect(tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(conn);
    let tx = other.transaction().await.expect("begin");
    tx.execute(
        "UPDATE \"conc_conddel\".\"patient\" SET \"active\" = false WHERE \"id\" = 'c'",
        &[],
    )
    .await
    .expect("update");

    let deleter = {
        let store = store.clone();
        tokio::spawn(async move {
            store
                .conditional_delete_audited(
                    "Patient",
                    &params(&[("active", "true")]),
                    &Audit::unattributed(),
                )
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    tx.commit().await.expect("commit");

    let out = deleter.await.expect("join").expect("conditional delete");
    assert!(matches!(out, CondDelete::NoMatch), "{out:?}");
    assert!(store.get("Patient", "c").await.expect("get").is_some());
}

/// H5.4c — a guarded delete removes only the version the caller read, and a
/// refused one leaves neither a change nor a history row.
#[tokio::test]
async fn guarded_delete_checks_the_version_inside_the_delete() {
    let Some(store) = fresh("conc_guarded", &["Patient"]).await else {
        return;
    };
    let audit = Audit::unattributed();
    let delete = async |id: &str, expected| {
        store
            .delete_expected_audited("Patient", id, expected, &audit)
            .await
    };
    let conflict = |r: Result<bool, StoreError>| match r {
        Err(StoreError::Conflict { expected, found }) => (expected, found),
        other => panic!("expected a version conflict, got {other:?}"),
    };

    assert!(!delete("gone", None).await.expect("unguarded"));
    assert!(!delete("gone", Some(0)).await.expect("must not exist"));
    assert_eq!(conflict(delete("gone", Some(1)).await), (1, 0));

    store.put(&patient("g", 0)).await.expect("v1");
    store.put(&patient("g", 1)).await.expect("v2");
    assert_eq!(conflict(delete("g", Some(1)).await), (1, 2));
    assert_eq!(conflict(delete("g", Some(0)).await), (0, 2));
    assert!(store.get("Patient", "g").await.expect("get").is_some());
    assert_eq!(store.history("Patient", "g").await.expect("h").len(), 2);

    assert!(delete("g", Some(2)).await.expect("current version"));
    assert!(store.get("Patient", "g").await.expect("get").is_none());
    assert_eq!(conflict(delete("g", Some(2)).await), (2, 0));
    assert!(!delete("g", Some(0)).await.expect("must not exist"));
    assert_eq!(store.history("Patient", "g").await.expect("h").len(), 3);
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_guarded_delete_and_update_have_one_winner() {
    let Some(store) = fresh("conc_du", &["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    for round in 0..ROUNDS {
        let id = format!("du-{round}");
        store.put(&patient(&id, 0)).await.expect("seed");
        let racers: Vec<_> = (0..RACERS)
            .map(|n| {
                let store = store.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        store
                            .delete_expected_audited(
                                "Patient",
                                &id,
                                Some(1),
                                &Audit::unattributed(),
                            )
                            .await
                            .map(|deleted| assert!(deleted))
                    } else {
                        store.put_if(&patient(&id, n), Some(1)).await.map(drop)
                    }
                })
            })
            .collect();
        let mut won = 0;
        for r in racers {
            match r.await.expect("join") {
                Ok(()) => won += 1,
                Err(StoreError::Conflict { .. }) => {}
                Err(e) => panic!("losers must see Conflict: {e}"),
            }
        }
        assert_eq!(won, 1, "round {round}");
        assert_eq!(store.history("Patient", &id).await.expect("h").len(), 2);
    }
}
