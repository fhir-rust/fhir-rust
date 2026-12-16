//! Runnable PostgreSQL quickstart: store a FHIR® resource, read it back,
//! search for it, update it, and check the history that was kept.
//!
//! Skips cleanly when `FHIR_POSTGRESQL_TEST_DSN` and `FHIR_POSTGRESQL_TEST_DB`
//! are both unset. Run against a live server (`./scripts/db.sh up`):
//!
//! ```sh
//! eval "$(./scripts/db.sh dsn)"
//! cargo run -p fhir-postgresql-store --example quickstart
//! ```
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.

#![forbid(unsafe_code)]

use std::sync::Arc;

use fhir_postgresql_map::model::RelMap;
use fhir_postgresql_store::{AccessRecord, Audit, Store, pg_config};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let explicit_dsn = std::env::var("FHIR_POSTGRESQL_TEST_DSN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let has_test_db = std::env::var("FHIR_POSTGRESQL_TEST_DB")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    if explicit_dsn.is_none() && !has_test_db {
        eprintln!(
            "skipping quickstart: set FHIR_POSTGRESQL_TEST_DSN or FHIR_POSTGRESQL_TEST_DB \
             (or run ./scripts/db.sh up) to run against a live PostgreSQL server"
        );
        return Ok(());
    }

    let mut map = RelMap::bundled("r5")?;
    map.resources.retain(|k, _| k == "Patient");
    map.schema = format!("fhir_quickstart_{}", std::process::id());
    let store = Store::connect(pg_config(explicit_dsn.as_deref())?, Arc::new(map)).await?;
    let outcome = run(&store).await;
    let _ = store.drop_schema().await;
    outcome
}

async fn run(store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    assert!(store.init("r5-quickstart").await?);
    assert!(!store.init("r5-quickstart").await?);

    let who = Audit::principal("dr.jones@clinic.example", "example:quickstart");
    let patient = json!({
        "resourceType": "Patient",
        "id": "example",
        "name": [{ "family": "Ærø", "given": ["Anna", "Marie"] }],
        "birthDate": "1974-12",
        "active": true
    });
    let put = store.put_audited(&patient, None, &who).await?;
    println!("stored Patient/example, version {}", put.version_id);

    let back = store.get("Patient", "example").await?.expect("just stored");
    assert_eq!(back.resource, patient);

    store
        .log_access(&AccessRecord {
            audit: who.clone(),
            interaction: "read".into(),
            rtype: Some("Patient".into()),
            id: Some("example".into()),
            version_id: Some(put.version_id),
            outcome: "ok".into(),
            result_count: None,
        })
        .await?;

    let hits = store
        .search("Patient", &[("name".into(), "aero".into())], 50, 0)
        .await?;
    assert_eq!(hits, vec!["example".to_string()]);
    println!("search name=aero found {hits:?}");

    let wrong = json!({ "resourceType": "Patient", "id": "bad", "birthDate": "25/12/1974" });
    let refused = store
        .put_audited(&wrong, None, &who)
        .await
        .expect_err("an invalid date is not stored");
    println!("refused: {refused}");

    let mut updated = patient.clone();
    updated["active"] = json!(false);
    store
        .put_audited(
            &updated,
            None,
            &who.clone().with_reason(Some("moved away".into())),
        )
        .await?;

    let history = store.history("Patient", "example").await?;
    assert_eq!(history.len(), 2);
    let first = store
        .vread("Patient", "example", 1)
        .await?
        .expect("version 1 is kept");
    assert_eq!(first.resource, Some(patient));

    let breaks = store.verify_audit().await?;
    assert!(breaks.is_empty());
    println!("history chain verified, {} breaks", breaks.len());
    Ok(())
}
