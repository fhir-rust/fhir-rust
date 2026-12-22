# `sqlite_store` — Store a resource in SQLite with the `sqlite` feature

Run with:

```sh
cargo run --example sqlite_store --features sqlite
```

`fhir::sqlite` is the SQLite store: resources go into real relational tables
and come back unchanged. SQLite is compiled in, so nothing else needs
installing. The store takes and returns JSON (`serde_json::Value`); convert
to and from the typed model with `serde_json`.

The database features are outside this crate's semver promise (R12.20).

## The program

```rust
use std::sync::Arc;

use fhir::r5::resources::Patient;
use fhir::sqlite::map::model::RelMap;
use fhir::sqlite::{Audit, SqliteStore};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fhir-sqlite-example-{}", std::process::id()));
    // Fails rather than reuses: only remove a directory this run created.
    std::fs::create_dir(&dir)?;
    let outcome = run(&dir).await;
    std::fs::remove_dir_all(&dir)?;
    outcome
}

async fn run(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let map = Arc::new(RelMap::bundled("r5")?);
    let store = SqliteStore::open(dir.join("clinic.sqlite"), map).await?;
    store.init("example").await?;

    // Every write names who made it. The store records it; it does not
    // authenticate.
    let who = Audit::principal("dr.jones@clinic.example", "example:sqlite_store");

    let patient: Patient = serde_json::from_value(serde_json::json!({
        "resourceType": "Patient",
        "id": "example",
        "birthDate": "1974-12",
        "active": true
    }))?;
    let mut json = serde_json::to_value(&patient)?;
    json["resourceType"] = "Patient".into();

    let put = store.put(&json, &who).await?;
    println!("stored Patient/example, version {}", put.version_id);

    let back = store.get("Patient", "example").await?.ok_or("not stored")?;
    assert_eq!(back, json);
    println!("{}", serde_json::to_string_pretty(&back)?);
    Ok(())
}
```

*Source: [`fhir/examples/sqlite_store.rs`](../fhir/examples/sqlite_store.rs) in the repository.*
