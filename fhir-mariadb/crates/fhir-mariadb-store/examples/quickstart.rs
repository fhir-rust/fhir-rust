//! Runnable MariaDB quickstart: store a FHIR® resource, read it back, search
//! for it, update it, and check the history that was kept.
//!
//! Skips cleanly when `FHIR_MARIADB_TEST_DSN` is unset. Run against a live
//! server (`./scripts/db.sh up`):
//!
//! ```sh
//! eval "$(./scripts/db.sh dsn)"
//! cargo run -p fhir-mariadb-store --example quickstart
//! ```
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.

#![forbid(unsafe_code)]

use std::sync::Arc;

use fhir_mariadb_map::model::RelMap;
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::{AccessRecord, Audit};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(dsn) = std::env::var("FHIR_MARIADB_TEST_DSN") else {
        eprintln!(
            "skipping quickstart: set FHIR_MARIADB_TEST_DSN \
             (or run ./scripts/db.sh up) to run against a live MariaDB server"
        );
        return Ok(());
    };
    if dsn.trim().is_empty() {
        eprintln!("skipping quickstart: FHIR_MARIADB_TEST_DSN is empty");
        return Ok(());
    }

    let mut map = RelMap::bundled("r5")?;
    map.resources.retain(|k, _| k == "Patient");
    map.schema = format!("fhir_quickstart_{}", std::process::id());
    let store = MariaDbStore::connect(&dsn, Arc::new(map)).await?;
    let outcome = run(&store).await;
    let _ = store.drop_schema().await;
    outcome
}

async fn run(store: &MariaDbStore) -> Result<(), Box<dyn std::error::Error>> {
    let statements = store.init("r5-quickstart").await?;
    println!("installed {statements} statements");
    assert_eq!(store.init("r5-quickstart").await?, 0);

    let who = Audit::principal("dr.jones@clinic.example", "example:quickstart");
    let patient = json!({
        "resourceType": "Patient",
        "id": "example",
        "name": [{ "family": "Ærø", "given": ["Anna", "Marie"] }],
        "birthDate": "1974-12",
        "active": true
    });
    let put = store.put(&patient, &who).await?;
    println!("stored Patient/example, version {}", put.version_id);

    let back = store.get("Patient", "example").await?.expect("just stored");
    assert_eq!(back, patient);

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
        .put(&wrong, &who)
        .await
        .expect_err("an invalid date is not stored");
    println!("refused: {refused}");

    let mut updated = patient.clone();
    updated["active"] = json!(false);
    store
        .put(
            &updated,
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
