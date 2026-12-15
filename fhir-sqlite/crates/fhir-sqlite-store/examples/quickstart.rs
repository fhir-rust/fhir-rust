//! The shortest complete program: store a FHIR® resource, read it back, search
//! for it, update it, and check the history that was kept.
//!
//! It needs nothing installed besides Rust: SQLite is compiled in, and the
//! database is two files in a scratch directory that is removed at the end.
//!
//! ```sh
//! cargo run -p fhir-sqlite-store --example quickstart
//! ```
//!
//! Every step asserts what it claims, so the program fails rather than prints
//! something untrue. [Tutorial 1](https://fhir-rust.github.io/docs/tutorial-01-getting-started)
//! walks through the same steps.

use std::sync::Arc;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::{AccessRecord, Audit};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fhir-quickstart-{}", std::process::id()));
    // A reused process id can name an earlier run's directory. Only clean
    // up a directory we created ourselves.
    std::fs::create_dir(&dir)?;
    let outcome = run(&dir).await;
    std::fs::remove_dir_all(&dir)?;
    outcome
}

async fn run(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    // 1. The relational map for FHIR R5 is compiled into the crate.
    let map = Arc::new(RelMap::bundled("r5")?);

    // 2. Open a store and install the schema. A second `init` installs nothing.
    let store = SqliteStore::open(dir.join("clinic.sqlite"), map).await?;
    let statements = store.init("r5-baseline").await?;
    println!("installed {statements} statements");
    assert_eq!(store.init("r5-baseline").await?, 0);

    // 3. Every write names who made it. Here: a clinician, as asserted by
    //    whatever authenticated them. The library records it; it does not
    //    authenticate.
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

    // 4. What comes back is what went in: partial date, name order and all.
    let back = store.get("Patient", "example").await?.expect("just stored");
    assert_eq!(back, patient);

    // 5. A read is a disclosure. The library does not log one by itself, so a
    //    program that reads on someone's behalf says so.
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

    // 6. Search folds case and accents: "aero" finds "Ærø".
    let hits = store
        .search("Patient", &[("name".into(), "aero".into())], 50, 0)
        .await?;
    assert_eq!(hits, vec!["example".to_string()]);
    println!("search name=aero found {hits:?}");

    // 7. Something FHIR® forbids is refused, with the path.
    let wrong = json!({ "resourceType": "Patient", "id": "bad", "birthDate": "25/12/1974" });
    let refused = store
        .put(&wrong, &who)
        .await
        .expect_err("an invalid date is not stored");
    println!("refused: {refused}");

    // 8. An update keeps the old version. History is newest first.
    let mut updated = patient.clone();
    updated["active"] = json!(false);
    store
        .put(
            &updated,
            &who.clone().with_reason(Some("moved away".into())),
        )
        .await?;

    let history = store.history("Patient", "example").await?;
    for entry in &history {
        println!(
            "v{} {} at {}",
            entry.version_id, entry.op, entry.last_updated
        );
    }
    assert_eq!(history.len(), 2);
    let first = store
        .vread("Patient", "example", 1)
        .await?
        .expect("version 1 is kept");
    assert_eq!(first.resource, Some(patient));

    // 9. Each history row is chained to the one before it. An empty list
    //    means every row still matches its digest.
    let breaks = store.verify_audit().await?;
    assert!(breaks.is_empty());
    println!("history chain verified, {} breaks", breaks.len());

    Ok(())
}
