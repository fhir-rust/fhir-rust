//! The Oracle store, exercised against a real server (`T11.2`).
//!
//! Needs `FHIR_ORACLE_TEST_USER`/`_PASSWORD`/`_CONNECT`; `scripts/db.sh up`
//! prints them, alongside `FHIR_ORACLE_TEST_DSN` (kept as the "is live
//! testing configured" signal every port's tests check the same way).
//! Skips silently without them.
//!
//! Also needs Oracle Instant Client on the host — see `scripts/db.sh`'s
//! header comment. Without it every test here fails with `DPI-1047`, not a
//! skip, the same way a missing `FHIR_ORACLE_TEST_DSN` would not be conflated
//! with "the server rejected the connection".
//!
//! This is the file that closes **F-68**: `fhir-oracle-store` was written
//! entirely without a database to run against (F-66) and is exercised here
//! for the first time. Every operation below was hand-verified once against
//! a live `gvenzl/oracle-free:23-slim-faststart` before being written down
//! as a test, and five real defects were found and fixed doing it — four
//! before this file existed (uppercase schema case-folding, `R4.5`'s `SET
//! TRANSACTION READ ONLY` failing with `ORA-01466`, a double
//! schema-qualification bug, and a timestamp-binding bug) and a fifth
//! (`ORA-01722` binding a boolean token as text) found by this suite itself
//! on its first run — see `oracle.rs`'s module doc and `audit.md` **F-68**
//! for the account.

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::oracle::OracleStore;

use crate::common;

fn creds() -> Option<(String, String, String)> {
    let connect = common::dsn()?.to_string();
    let user = std::env::var("FHIR_ORACLE_TEST_USER").ok()?;
    let password = std::env::var("FHIR_ORACLE_TEST_PASSWORD").ok()?;
    Some((user, password, connect))
}

/// A map trimmed to the resource types a test actually uses, and to the
/// uppercase schema this engine requires (`M14.5`; found live — Oracle folds
/// unquoted usernames to uppercase for authentication regardless of how
/// `CREATE USER` quoted them, so the schema every generated identifier
/// qualifies with must be uppercase too, or every table lookup fails
/// `ORA-01031`).
fn sampled(want: &[&str]) -> Option<Arc<RelMap>> {
    let mut m = RelMap::bundled("r5").ok()?;
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert!(
        !m.resources.is_empty(),
        "none of {want:?} are in the r5 map"
    );
    m.schema = "R5".to_string();
    Some(Arc::new(m))
}

async fn fresh(want: &[&str]) -> Option<OracleStore> {
    let (user, password, connect) = creds()?;
    let map = sampled(want)?;
    let store = OracleStore::connect(&user, &password, &connect, map)
        .await
        .expect("connect");
    store.drop_schema().await.ok();
    Some(store)
}

/// Parsed from text, not built with `serde_json::json!`: the macro turns
/// `9.60` into an `f64` literal at compile time, so the trailing zero would
/// be gone before any store saw it — found live, the hard way, the first
/// time this test ran and blamed the store for what was actually its own
/// fixture (`M3.6` is about preserving what was *parsed*).
fn observation(id: &str, status: &str) -> serde_json::Value {
    serde_json::from_str(&format!(
        r#"{{
            "resourceType": "Observation",
            "id": "{id}",
            "status": "{status}",
            "code": {{ "coding": [
                {{ "system": "http://loinc.org", "code": "2339-0" }},
                {{ "system": "http://example.org", "code": "gluc" }}
            ] }},
            "valueQuantity": {{ "value": 9.60, "unit": "mg/dL" }},
            "note": [ {{ "text": "first" }}, {{ "text": "second" }} ]
        }}"#
    ))
    .expect("fixture parses")
}

#[tokio::test]
async fn init_installs_tables_and_triggers() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    let n = store.init("test-checksum").await.expect("init");
    assert!(n > 50, "only {n} statements applied");
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("test-checksum".to_string()),
        "init must record the map checksum it installed from"
    );
    store.ping().await.expect("ping");
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn put_then_get_round_trips_a_resource() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("rt").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();

    let src = observation("obs-1", "final");
    let put = store.put(&src, &audit).await.expect("put");
    assert_eq!(put.id, "obs-1");
    assert_eq!(put.version_id, 1);
    assert!(put.created);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(got, src, "round trip lost or altered data");
    assert_eq!(
        got["valueQuantity"]["value"].to_string(),
        "9.60",
        "decimal precision lost (M3.6)"
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn reads_never_tear_under_concurrent_writes() {
    let Some((user, password, connect)) = creds() else {
        assert!(
            !common::require_db(),
            "Oracle test credentials are required"
        );
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    let map = sampled(&["Observation"]).expect("bundled R5 Observation map");
    let reader = OracleStore::connect(&user, &password, &connect, map.clone())
        .await
        .expect("reader connects");
    reader.drop_schema().await.expect("drop");
    reader.init("snapshot").await.expect("init");

    // A single idle connection in the reader pool has just run DDL.
    let id = "snapshot";
    assert_eq!(
        reader
            .get("Observation", id)
            .await
            .expect("read after init"),
        None
    );

    let writer = OracleStore::connect(&user, &password, &connect, map)
        .await
        .expect("writer connects");
    let audit = fhir_oracle_store::Audit::default();
    let mut previous = observation(id, "final");
    writer.put(&previous, &audit).await.expect("seed");
    for n in 1..=80 {
        let mut next = observation(id, if n % 2 == 0 { "final" } else { "amended" });
        next["note"] = serde_json::json!([{"text": format!("version {n}")}]);
        let (read, written) =
            tokio::join!(reader.get("Observation", id), writer.put(&next, &audit));
        written.expect("write");
        let got = read.expect("read").expect("resource exists");
        assert!(
            got == previous || got == next,
            "torn read during write {n}: {got}"
        );
        previous = next;
    }
    assert_eq!(
        reader.get("Observation", id).await.expect("final read"),
        Some(previous)
    );
    reader.drop_schema().await.expect("drop");
    assert!(
        reader.get("Observation", id).await.is_err(),
        "a missing table is a database error"
    );
}

/// H5.4 — racing writers serialize via `SELECT ... FOR UPDATE` and produce
/// distinct consecutive versions with an intact history chain.
#[tokio::test]
async fn racing_writers_get_distinct_versions_and_a_verifiable_chain() {
    let Some((user, password, connect)) = creds() else {
        assert!(
            !common::require_db(),
            "Oracle test credentials are required"
        );
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    let map = sampled(&["Observation"]).expect("bundled R5 Observation map");
    let store = Arc::new(
        OracleStore::connect(&user, &password, &connect, map)
            .await
            .expect("connect"),
    );
    store.drop_schema().await.expect("drop");
    store.init("conc-ver").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();
    let id = "ver";
    store
        .put(&observation(id, "final"), &audit)
        .await
        .expect("seed");

    const WRITERS: usize = 8;
    let racers: Vec<_> = (1..=WRITERS)
        .map(|n| {
            let store = store.clone();
            let audit = audit.clone();
            tokio::spawn(async move {
                let mut next = observation(id, if n % 2 == 0 { "final" } else { "amended" });
                next["note"] = serde_json::json!([{"text": format!("writer {n}")}]);
                store.put(&next, &audit).await
            })
        })
        .collect();

    let mut versions = Vec::new();
    let mut refused = 0usize;
    for r in racers {
        match r.await.expect("join") {
            Ok(p) => versions.push(p.version_id),
            Err(_) => {
                refused = refused.checked_add(1).expect("refused count");
            }
        }
    }
    versions.sort_unstable();

    let distinct: std::collections::HashSet<_> = versions.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        versions.len(),
        "two writers were handed the same version_id: {versions:?}"
    );
    assert_eq!(
        versions.len().checked_add(refused),
        Some(WRITERS),
        "a write neither succeeded nor was refused"
    );
    assert!(
        versions.len() > WRITERS / 2,
        "only {} of {WRITERS} writers made progress ({refused} refused)",
        versions.len()
    );
    let upper = i64::try_from(versions.len())
        .expect("writer count fits i64")
        .checked_add(1)
        .expect("version upper fits i64");
    assert_eq!(
        versions,
        (2..=upper).collect::<Vec<_>>(),
        "successful versions must be consecutive from the seed: {versions:?}"
    );

    let history = store.history("Observation", id).await.expect("history");
    assert_eq!(
        history.len(),
        versions.len().checked_add(1).expect("history len"),
        "history rows must match the writes that succeeded"
    );
    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "the chain does not verify after concurrent appends: {breaks:?}"
    );
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn rewrite_replaces_children_and_bumps_the_version() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("rw").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");

    let mut v2 = observation("obs-1", "amended");
    v2["note"] = serde_json::from_str(r#"[{"text":"only"}]"#).expect("json");
    let put = store.put(&v2, &audit).await.expect("v2");
    assert_eq!(put.version_id, 2);
    assert!(!put.created);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        got["note"].as_array().map(Vec::len),
        Some(1),
        "stale child rows survived the rewrite"
    );
    assert_eq!(got["status"], "amended");

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn history_vread_delete_and_verify_audit() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("hist").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    let tomb = store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete")
        .expect("something was deleted");
    assert_eq!(tomb, 3);

    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 3, "expected create, update, delete");
    assert_eq!(h[0].version_id, 3);
    assert_eq!(h[0].op, 'D');
    assert!(h[0].resource.is_none(), "a tombstone carries no content");
    assert_eq!(h[2].op, 'C');
    assert_eq!(h[1].op, 'U');

    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none()
    );
    let v1 = store
        .vread("Observation", "obs-1", 1)
        .await
        .expect("vread")
        .expect("v1");
    assert_eq!(v1.resource.as_ref().unwrap()["status"], "final");
    let v3 = store
        .vread("Observation", "obs-1", 3)
        .await
        .expect("vread")
        .expect("v3 is the deletion");
    assert_eq!(v3.op, 'D');
    assert!(v3.resource.is_none());

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "a chain nobody touched reported breaks: {breaks:?}"
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn purge_erases_history_and_leaves_a_verifiable_hole() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    assert_eq!(
        store
            .history("Observation", "obs-1")
            .await
            .expect("h")
            .len(),
        2
    );

    let report = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 2);

    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none()
    );
    assert!(
        store
            .vread("Observation", "obs-1", 1)
            .await
            .expect("vread")
            .is_none(),
        "an erased version must not still be readable"
    );

    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 1, "expected exactly the tombstone");
    assert_eq!(h[0].op, 'P');
    assert!(h[0].resource.is_none());

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "a lawful erasure was reported as tampering: {breaks:?}"
    );

    let again = store
        .purge("Observation", "nobody", &audit)
        .await
        .expect("purge missing");
    assert!(!again.existed);

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn search_by_token_and_family_name() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("search").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();

    let patient = serde_json::json!({
        "resourceType": "Patient",
        "id": "example",
        "name": [{ "family": "Ærø", "given": ["Anna", "Marie"] }],
        "birthDate": "1974-12",
        "active": true
    });
    store.put(&patient, &audit).await.expect("put patient");

    let by_family = store
        .search(
            "Patient",
            &[("family".to_string(), "Aero".to_string())],
            10,
            0,
        )
        .await
        .expect("family search");
    assert_eq!(
        by_family,
        vec!["example".to_string()],
        "fold-insensitive family search"
    );

    let by_active = store
        .search(
            "Patient",
            &[("active".to_string(), "true".to_string())],
            10,
            0,
        )
        .await
        .expect("token search");
    assert_eq!(by_active, vec!["example".to_string()]);

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn disclosures_are_recorded() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    store.init("log").await.expect("init");
    assert_eq!(store.access_log_len().await.expect("len"), 0);

    let rec = fhir_oracle_store::AccessRecord {
        audit: fhir_oracle_store::Audit {
            actor: "dr-who".into(),
            actor_source: Some("header:X-Fhir-Oracle-Principal".into()),
            client: Some("10.0.0.1".into()),
            request_id: Some("req-1".into()),
            reason: Some("treatment".into()),
        },
        interaction: "read".into(),
        rtype: Some("Observation".into()),
        id: Some("obs-1".into()),
        version_id: Some(1),
        outcome: "ok".into(),
        result_count: Some(1),
    };
    store.log_access(&rec).await.expect("log");
    assert_eq!(store.access_log_len().await.expect("len"), 1);

    store.drop_schema().await.expect("drop");
}

/// A read that fails must not be reported as finding nothing: that turns a
/// fault into "not installed" or "nothing to delete".
#[tokio::test]
async fn a_failed_read_is_an_error_not_an_absence() {
    let Some(store) = fresh(&["Observation"]).await else {
        eprintln!("skipping: set FHIR_ORACLE_TEST_USER/_PASSWORD/_CONNECT to run");
        return;
    };
    assert_eq!(
        store.installed_checksum().await.expect("nothing installed"),
        None
    );
    store.init("failed-reads").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("put");
    assert_eq!(
        store
            .delete("Observation", "nobody", &audit)
            .await
            .expect("absent"),
        None
    );

    // Break the column each read depends on.
    store
        .exec_raw("ALTER TABLE \"R5\".\"observation\" RENAME COLUMN \"id\" TO \"moved\"")
        .await
        .expect("rename id");
    let put_locked = store.put(&observation("obs-1", "final"), &audit).await;
    assert!(put_locked.is_err(), "put FOR UPDATE: {put_locked:?}");
    let deleted = store.delete("Observation", "obs-1", &audit).await;
    assert!(deleted.is_err(), "delete: {deleted:?}");

    store
        .exec_raw("ALTER TABLE \"R5\".\"fhir_oracle_meta\" RENAME COLUMN \"value\" TO \"moved\"")
        .await
        .expect("rename value");
    let checksum = store.installed_checksum().await;
    assert!(checksum.is_err(), "installed_checksum: {checksum:?}");
    let upgrade_read = store.upgrade("failed-reads", false).await;
    assert!(upgrade_read.is_err(), "read_meta_chunked: {upgrade_read:?}");

    store.drop_schema().await.expect("drop");
}

/// M3.18a: a tombstone records who erased what and why, so a later purge of
/// the same id must not erase it.
#[tokio::test]
async fn a_second_purge_keeps_the_first_tombstone() {
    let Some(store) = fresh(&["Observation", "Patient"]).await else {
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();
    let read = || async {
        store
            .history("Observation", "obs-1")
            .await
            .expect("history")
            .into_iter()
            .map(|h| (h.version_id, h.op, h.last_updated))
            .collect::<Vec<_>>()
    };

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    let first = read().await;
    assert_eq!(first.len(), 1);

    // Nothing left to erase: nothing is written or removed.
    let again = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("again");
    assert!(!again.existed);
    assert_eq!(again.versions_erased, 0);
    assert_eq!(read().await, first);

    // The id used again, then erased again: both erasures stay on record.
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("reused");
    let third = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("third");
    assert!(third.existed);
    assert_eq!(third.versions_erased, 1);
    let after = read().await;
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(after.contains(&first[0]), "{after:?}");
    assert!(store.verify_audit().await.expect("verify").is_empty());
}
