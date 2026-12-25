//! `SV1.2a`: a map that does not fit its name or the installed schema stops the
//! start. One test, because the mounted stores are process-wide.

use std::{path::Path, sync::Arc};

use fhir_axum::store::{init, BackendConfig};
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;

fn sampled(types: &[&str]) -> RelMap {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources
        .retain(|name, _| types.contains(&name.as_str()));
    map
}

fn write_asset(dir: &Path, version: &str, map: &RelMap) {
    std::fs::create_dir_all(dir).expect("assets dir");
    std::fs::write(
        dir.join(format!("fhir-sqlite-relmap-{version}.json.gz")),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("write asset");
}

async fn mount(db: &Path, assets: &Path) -> Result<Vec<String>, String> {
    init(BackendConfig::Sqlite {
        db_path: db.to_str().expect("utf-8"),
        assets_dir: assets.to_str().expect("utf-8"),
    })
    .await
    .map(|v| v.mounted().into_iter().map(String::from).collect())
}

#[tokio::test]
async fn a_map_that_does_not_fit_stops_the_start() {
    let root = std::env::temp_dir().join(format!("fhir-axum-mount-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch");
    let db = root.join("fhir.sqlite");
    let installed = sampled(&["Patient"]);
    let store = SqliteStore::open(&db, Arc::new(installed.clone()))
        .await
        .expect("open");
    store.init("mount-test").await.expect("install");
    drop(store);

    let mislabelled = root.join("mislabelled");
    write_asset(&mislabelled, "r4", &installed);
    let err = mount(&db, &mislabelled).await.expect_err("an r5 map as r4");
    assert!(err.contains("the file name says r4"), "{err}");

    let other = root.join("other");
    write_asset(&other, "r5", &sampled(&["Patient", "Observation"]));
    let err = mount(&db, &other).await.expect_err("a map not installed");
    assert!(err.contains("different map"), "{err}");

    let matching = root.join("matching");
    write_asset(&matching, "r5", &installed);

    // L13: an upgrade that stopped half way hides resources from search.
    let schema = rusqlite::Connection::open(root.join("fhir-r5.sqlite")).expect("schema file");
    schema
        .execute(
            "INSERT INTO fhir_sqlite_meta (key, value) VALUES ('backfill_pending', '1')",
            [],
        )
        .expect("pending");
    let err = mount(&db, &matching).await.expect_err("unfinished upgrade");
    assert!(err.contains("run `upgrade`"), "{err}");
    schema
        .execute(
            "DELETE FROM fhir_sqlite_meta WHERE key = 'backfill_pending'",
            [],
        )
        .expect("finished");

    // M3.16b: an unusable key is refused, not ignored, and not shown.
    std::env::set_var("FHIR_SQLITE_CHAIN_KEY", "not-a-usable-key");
    let err = mount(&db, &matching).await.expect_err("unusable key");
    assert!(!err.contains("not-a-usable-key"), "{err}");
    std::env::set_var("FHIR_SQLITE_CHAIN_KEY", "11".repeat(32));
    std::env::set_var("FHIR_SQLITE_CHAIN_KEY_ID", "mounted");

    // An install from before maps were recorded cannot be compared; it mounts.
    let forgotten = schema
        .execute("DELETE FROM fhir_sqlite_meta WHERE key = 'map_asset'", [])
        .expect("forget");
    assert_eq!(forgotten, 1);
    assert_eq!(mount(&db, &matching).await.expect("mounts"), ["r5"]);

    // The key in the environment signs what the server writes.
    let store = fhir_axum::store::versions()
        .and_then(|v| v.get("r5"))
        .expect("mounted");
    assert_eq!(store.chain_key_id().as_deref(), Some("mounted"));
    store
        .put_audited(
            &serde_json::json!({"resourceType": "Patient", "id": "signed"}),
            None,
            &fhir_sqlite_store::Audit::default(),
        )
        .await
        .expect("put");
    let tag: String = schema
        .query_row(
            "SELECT row_mac FROM patient_history WHERE id = 'signed'",
            [],
            |r| r.get(0),
        )
        .expect("a signed row");
    assert!(tag.starts_with("mounted:"), "{tag}");
    drop(schema);
    let _ = std::fs::remove_dir_all(&root);
}
