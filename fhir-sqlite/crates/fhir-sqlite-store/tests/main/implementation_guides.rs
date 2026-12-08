//! End-to-end execution of the Rust workflows documented in
//! `doc/implementation-guides.md` (`tasks.md`: each guide example must be
//! run, not merely compiled).

use std::sync::Arc;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::{AccessRecord, Audit, StoreError};

fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fhir-impl-guide-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[tokio::test]
async fn guide_1_store_and_search_a_patient() {
    let dir = scratch_dir("1");
    let map = Arc::new(RelMap::bundled("r5").expect("bundled r5"));
    let guide_store = SqliteStore::open(dir.join("clinic.sqlite"), map)
        .await
        .expect("open store");
    guide_store.init("r5-guide-v1").await.expect("init schema");

    let munoz = serde_json::json!({
        "resourceType": "Patient",
        "id": "pat-munoz",
        "name": [{ "family": "Muñoz", "given": ["Elena"] }],
        "birthDate": "1984-07-19",
        "identifier": [{ "system": "http://hospital.example/mrn", "value": "MRN-4410" }]
    });
    let put = guide_store
        .put(&munoz, &Audit::cli())
        .await
        .expect("put patient");
    assert_eq!(put.version_id, 1);

    let got = guide_store
        .get("Patient", "pat-munoz")
        .await
        .expect("get patient")
        .expect("stored patient");
    assert_eq!(got, munoz);

    let folded = vec![("family".to_string(), "munoz".to_string())];
    assert_eq!(
        guide_store
            .search("Patient", &folded, 10, 0)
            .await
            .expect("folded search"),
        vec!["pat-munoz"]
    );

    let exact_ok = vec![("family:exact".to_string(), "Muñoz".to_string())];
    let exact_miss = vec![("family:exact".to_string(), "munoz".to_string())];
    assert_eq!(
        guide_store
            .search("Patient", &exact_ok, 10, 0)
            .await
            .expect("exact search"),
        vec!["pat-munoz"]
    );
    assert!(
        guide_store
            .search("Patient", &exact_miss, 10, 0)
            .await
            .expect("case-mismatch exact search")
            .is_empty()
    );

    let by_mrn = vec![(
        "identifier".to_string(),
        "http://hospital.example/mrn|MRN-4410".to_string(),
    )];
    assert_eq!(
        guide_store
            .search("Patient", &by_mrn, 10, 0)
            .await
            .expect("identifier token search"),
        vec!["pat-munoz"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn guide_2_history_optimistic_concurrency_and_vread() {
    let dir = scratch_dir("2");
    let map = Arc::new(RelMap::bundled("r5").expect("bundled r5"));
    let guide_store = SqliteStore::open(dir.join("clinic.sqlite"), map)
        .await
        .expect("open store");
    guide_store.init("r5-guide-v1").await.expect("init schema");
    let audit = Audit::cli();

    let v1 = serde_json::json!({
        "resourceType": "Patient",
        "id": "pat-hist",
        "active": true,
        "name": [{ "family": "Vance", "given": ["Alice"] }]
    });
    guide_store
        .put_audited(&v1, None, &audit)
        .await
        .expect("put v1");

    let held = guide_store
        .get_versioned("Patient", "pat-hist")
        .await
        .expect("get_versioned")
        .expect("v1 present");
    assert_eq!(held.version_id, 1);

    let mut v2 = held.resource.clone();
    v2["active"] = serde_json::json!(false);
    let ok = guide_store
        .put_audited(&v2, Some(held.version_id), &audit)
        .await
        .expect("put v2 with matching expected version");
    assert_eq!(ok.version_id, 2);

    let err = guide_store
        .put_audited(&v2, Some(1), &audit)
        .await
        .expect_err("stale expected version must conflict");
    assert!(matches!(
        err,
        StoreError::Conflict {
            expected: 1,
            found: 2
        }
    ));

    assert!(
        guide_store
            .delete_audited("Patient", "pat-hist", &audit)
            .await
            .expect("soft delete")
    );
    assert!(
        guide_store
            .get_versioned("Patient", "pat-hist")
            .await
            .expect("get_versioned after delete")
            .is_none()
    );

    let entries = guide_store
        .history("Patient", "pat-hist")
        .await
        .expect("instance history");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].op, 'D');
    assert!(entries[0].resource.is_none());

    let old_v1 = guide_store
        .vread("Patient", "pat-hist", 1)
        .await
        .expect("vread 1")
        .expect("v1 stays in history");
    assert_eq!(old_v1.resource.expect("v1 body")["active"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn guide_3_and_4_audited_writes_disclosures_chain_and_purge() {
    let dir = scratch_dir("34");
    let map = Arc::new(RelMap::bundled("r5").expect("bundled r5"));
    let db_path = dir.join("clinic.sqlite");
    let guide_store = SqliteStore::open(&db_path, map.clone())
        .await
        .expect("open store");
    guide_store.init("r5-guide-v1").await.expect("init schema");

    let write_audit = Audit::principal("dr.chen@clinic.example", "paseto:sub")
        .with_request_id(Some("req-901".to_string()))
        .with_reason(Some("intake".to_string()));
    let record = serde_json::json!({
        "resourceType": "Patient",
        "id": "pat-audit",
        "name": [{ "family": "Ng", "given": ["Sam"] }]
    });
    guide_store
        .put_audited(&record, None, &write_audit)
        .await
        .expect("put_audited");

    let read_audit = Audit::principal("nurse.ortiz@clinic.example", "paseto:sub")
        .with_request_id(Some("req-902".to_string()))
        .with_reason(Some("care-review".to_string()));
    guide_store
        .log_access(&AccessRecord {
            audit: read_audit,
            interaction: "read".to_string(),
            rtype: Some("Patient".to_string()),
            id: Some("pat-audit".to_string()),
            version_id: Some(1),
            outcome: "ok".to_string(),
            result_count: Some(1),
        })
        .await
        .expect("log_access");

    let log = guide_store
        .access_log_for("Patient", "pat-audit")
        .await
        .expect("access_log_for");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].audit.actor, "nurse.ortiz@clinic.example");

    // Companion verifier handle (Guide 4): open the same database file and
    // verify the dual-algorithm chain + history before erasure.
    let verifier = SqliteStore::open(&db_path, map)
        .await
        .expect("open verifier handle");
    assert!(
        verifier
            .verify_audit()
            .await
            .expect("verify_audit")
            .is_empty()
    );
    assert_eq!(
        verifier
            .history("Patient", "pat-audit")
            .await
            .expect("verifier history")
            .len(),
        1
    );
    drop(verifier);

    let erase_audit = Audit::principal("privacy.officer@clinic.example", "cli");
    let report = guide_store
        .purge("Patient", "pat-audit", &erase_audit)
        .await
        .expect("purge");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 1);
    assert!(
        guide_store
            .get_versioned("Patient", "pat-audit")
            .await
            .expect("get after purge")
            .is_none()
    );
    assert!(
        guide_store
            .vread("Patient", "pat-audit", 1)
            .await
            .expect("vread after purge")
            .is_none()
    );
    assert_eq!(
        guide_store
            .access_log_for("Patient", "pat-audit")
            .await
            .expect("access log after purge")
            .len(),
        1
    );
    assert!(
        guide_store
            .verify_audit()
            .await
            .expect("verify_audit after purge")
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
