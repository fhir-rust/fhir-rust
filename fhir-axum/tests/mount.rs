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
    assert_eq!(mount(&db, &matching).await.expect("mounts"), ["r5"]);
    let _ = std::fs::remove_dir_all(&root);
}
