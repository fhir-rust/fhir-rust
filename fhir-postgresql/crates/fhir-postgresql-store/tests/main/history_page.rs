//! Type- and system-level history (`history_page`) and the mount probe
//! (`installed_checksum`) — the store half of `fhir-axum`'s `SV2.17` and
//! its multi-port wiring. Needs `FHIR_POSTGRESQL_TEST_DB` (live server);
//! `scripts/db.sh up` prints it.

use std::sync::Arc;

use fhir_postgresql_map::model::RelMap;
use fhir_postgresql_store::{Store, StoreError};
use serde_json::json;

use crate::common;

fn relmap() -> Option<RelMap> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-postgresql-map/assets/fhir-postgresql-relmap-r5.json.gz");
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok()
}

async fn seeded(schema: &str) -> Option<Store> {
    let _db = common::test_db()?;
    let mut m = relmap()?;
    m.resources
        .retain(|k, _| k == "Patient" || k == "Observation");
    m.schema = schema.to_string();
    let cfg = fhir_postgresql_store::pg_config(None).expect("pg config");
    let store = Store::connect(cfg, Arc::new(m)).await.expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("hp-sum").await.expect("init");
    store
        .put(&json!({"resourceType": "Patient", "id": "p1"}))
        .await
        .expect("p1 v1");
    store
        .put(&json!({"resourceType": "Patient", "id": "p1", "active": true}))
        .await
        .expect("p1 v2");
    store
        .put(
            &json!({"resourceType": "Observation", "id": "o1", "status": "final",
            "code": {"text": "Synthetic assay"}}),
        )
        .await
        .expect("o1 v1");
    store.delete("Observation", "o1").await.expect("o1 del");
    Some(store)
}

/// The full slice: type scope, system scope, count, since, deletions —
/// the same assertions `fhir-sqlite`'s suite makes, against live Postgres.
#[tokio::test]
async fn history_page_serves_both_scopes_newest_first() {
    let Some(store) = seeded("loco_hp_a").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    let obs = store
        .history_page(Some("Observation"), 100, None)
        .await
        .expect("type page");
    assert_eq!(obs.len(), 2);
    assert_eq!(obs[0].2.op, 'D', "newest first: the deletion leads");
    assert!(obs[0].2.resource.is_none());
    assert!(
        store.history_page(Some("Nope"), 10, None).await.is_err(),
        "an unknown type refuses rather than serving []"
    );

    let all = store.history_page(None, 100, None).await.expect("system");
    assert_eq!(all.len(), 4, "two patient versions, two observation");
    let stamps: Vec<&str> = all.iter().map(|r| r.2.last_updated.as_str()).collect();
    let mut sorted = stamps.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(stamps, sorted, "merged order must stay newest-first");
    assert_eq!(
        store.history_page(None, 2, None).await.expect("page").len(),
        2
    );

    let newest = all[0].2.last_updated.clone();
    let since = store
        .history_page(None, 100, Some(&newest))
        .await
        .expect("since");
    assert!(!since.is_empty(), "at-or-after includes the boundary");
    assert!(
        store
            .history_page(None, 100, Some("9999-01-01T00:00:00Z"))
            .await
            .expect("since")
            .is_empty()
    );
}

/// The mount probe: `Some(checksum)` on an installed schema, `None` on an
/// uninstalled one — never an error for mere absence.
#[tokio::test]
async fn installed_checksum_distinguishes_installed_from_absent() {
    let Some(store) = seeded("loco_hp_b").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("hp-sum")
    );
    store.drop_schema().await.expect("drop");
    assert_eq!(
        store.installed_checksum().await.expect("probe"),
        None,
        "absence is None, not an error"
    );
}

/// A page size outside 1..=1000 is refused, never altered (P6.3, RCA-IN-2).
#[tokio::test]
async fn history_page_refuses_a_count_outside_one_to_the_cap() {
    let Some(store) = seeded("count_bounds").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    for bad in [0_i64, -1, i64::MIN, 1001, i64::MAX] {
        let err = store
            .history_page(None, bad, None)
            .await
            .expect_err("refused");
        let msg = err.to_string();
        assert_eq!(msg, "history count must be between 1 and 1000");
        if bad != 0 && bad != 1 {
            assert!(!msg.contains(&bad.to_string()), "echoed count: {msg}");
        }
    }
    // The bounds themselves are accepted: there are four entries.
    for ok in [1_i64, 1000] {
        assert!(store.history_page(None, ok, None).await.is_ok(), "{ok}");
    }
}

/// P6.2h: neither the merge order nor what `since` means depends on the
/// session's `TimeZone`. The merge compared the text of each stamp, which
/// runs backwards where a zone's offset changes.
#[tokio::test]
async fn history_page_does_not_depend_on_the_session_time_zone() {
    let Some(_) = seeded("hp_zones").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    let mut cfg = fhir_postgresql_store::pg_config(None).expect("pg config");
    cfg.options("-c timezone=America/New_York");
    // Either side of the end of daylight saving in 2018: 01:30 at -04, then
    // 01:10 at -05, forty minutes later.
    let (client, connection) = cfg.connect(tokio_postgres::NoTls).await.expect("raw");
    tokio::spawn(connection);
    client
        .batch_execute(
            "INSERT INTO \"hp_zones\".\"patient_history\" \
               (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\") \
               VALUES ('earlier', 1, '2018-11-04T05:30:00Z', 'D', NULL); \
             INSERT INTO \"hp_zones\".\"observation_history\" \
               (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\") \
               VALUES ('later', 1, '2018-11-04T06:10:00Z', 'D', NULL)",
        )
        .await
        .expect("seed stamps");
    let mut m = relmap().expect("relmap");
    m.resources
        .retain(|k, _| k == "Patient" || k == "Observation");
    m.schema = "hp_zones".to_string();
    let store = Store::connect(cfg, Arc::new(m)).await.expect("connect");

    let all = store.history_page(None, 100, None).await.expect("system");
    let ids: Vec<&str> = all.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(&ids[ids.len() - 2..], ["later", "earlier"], "newest first");

    // An instant names the same moment in every zone.
    let since = store
        .history_page(None, 100, Some("2018-11-04T06:00:00Z"))
        .await
        .expect("since");
    assert!(since.iter().all(|r| r.1 != "earlier"));
    assert!(since.iter().any(|r| r.1 == "later"));
    // Without an offset it names none, so it is refused, as `fhir-sqlite` does.
    for bad in ["2018-11-04T06:00:00", "2018-11-04", "yesterday"] {
        let err = store
            .history_page(None, 100, Some(bad))
            .await
            .expect_err("since without offset must be refused");
        assert!(matches!(err, StoreError::Unsupported(_)), "{bad:?}: {err}");
        assert!(!err.to_string().contains(bad), "echoed since: {err}");
    }
}

/// `R4.5`: the page is from one moment. Read table by table, each at its own
/// moment, it held half of a transaction that committed in between (**F-228**).
#[tokio::test]
async fn a_system_history_page_never_holds_half_a_transaction() {
    let Some(store) = seeded("hp_snapshot").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    let mut writer = crate::support::raw().await;
    let watch = crate::support::raw().await;
    let pid = writer.query_one("SELECT pg_backend_pid()", &[]).await;
    let pid: i32 = pid.expect("pid").get(0);
    // Observation is read before Patient, where the reader has to wait.
    let tx = writer.transaction().await.expect("begin");
    tx.batch_execute("LOCK TABLE hp_snapshot.patient_history IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("lock");
    let reader = tokio::spawn(async move { store.history_page(None, 1000, None).await });
    crate::support::wait_until_blocked(&watch, pid, 1).await;
    tx.batch_execute(
        "INSERT INTO hp_snapshot.observation_history (id, version_id, last_updated, op) \
           VALUES ('both', 1, now(), 'D'); \
         INSERT INTO hp_snapshot.patient_history (id, version_id, last_updated, op) \
           VALUES ('both', 1, now(), 'D')",
    )
    .await
    .expect("write both");
    tx.commit().await.expect("commit");
    let page = reader.await.expect("join").expect("page");
    let of: Vec<&str> = page
        .iter()
        .filter(|r| r.1 == "both")
        .map(|r| r.0.as_str())
        .collect();
    assert!(of.is_empty() || of.len() == 2, "half a transaction: {of:?}");
    assert_eq!(page.len(), 4 + of.len(), "the versions from before");
}

/// At or after means that: an instant between two microseconds leaves out the
/// earlier one (`SV2.17`). PostgreSQL rounds it to the nearest (**F-231**).
#[tokio::test]
async fn a_since_finer_than_a_stored_time_is_rounded_up() {
    let Some(store) = seeded("hp_finer").await else {
        eprintln!("skipping: set FHIR_POSTGRESQL_TEST_DB to run");
        return;
    };
    crate::support::raw()
        .await
        .batch_execute(
            "INSERT INTO hp_finer.patient_history (id, version_id, last_updated, op) VALUES \
               ('early', 1, '2018-11-04T06:10:00.123456Z', 'D'), \
               ('late', 1, '2018-11-04T06:10:01Z', 'D')",
        )
        .await
        .expect("seed");
    for (since, early, late) in [
        ("2018-11-04T06:10:00.123456Z", true, true),
        ("2018-11-04T06:10:00.1234560Z", true, true),
        ("2018-11-04T06:10:00.1234561Z", false, true),
        ("2018-11-04T07:10:00.1234569+01:00", false, true),
        ("2018-11-04T06:10:00.9999991Z", false, true),
        ("2018-11-04T06:10:01.0000001Z", false, false),
    ] {
        for rtype in [None, Some("Patient")] {
            let page = store.history_page(rtype, 100, Some(since)).await;
            let page = page.expect("page");
            let has = |id: &str| page.iter().any(|r| r.1 == id);
            assert_eq!(
                (has("early"), has("late")),
                (early, late),
                "{since} {rtype:?}"
            );
        }
    }
}
