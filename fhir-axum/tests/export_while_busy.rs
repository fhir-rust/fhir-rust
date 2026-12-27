//! `SV2.15`: an export of a server in use. A resource deleted while the export
//! runs is left out and fails nothing, and a cancelled export stops. One test,
//! because the mounted stores are process-wide.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::boot;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::Audit;
use pasetors::claims::Claims;
use pasetors::keys::Generate as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;

/// Fewer than one page of the export's listing (500), so all are listed at once.
const PATIENTS: usize = 400;
const DELETED: usize = 5;

fn id(n: usize) -> String {
    format!("p-{n:04}")
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
) -> (StatusCode, HeaderMap, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", token)
        .header("prefer", "respond-async")
        .body(Body::empty())
        .expect("request");
    let answer = app.clone().oneshot(request).await.expect("answer");
    let (status, headers) = (answer.status(), answer.headers().clone());
    let bytes = to_bytes(answer.into_body(), 1 << 24).await.expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    (status, headers, text)
}

/// Starts an export of every patient; the address of its status.
async fn kick_off(app: &Router, token: &str) -> String {
    let (status, headers, text) = call(app, Method::GET, "/r5/$export?_type=Patient", token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{text}");
    let at = headers["content-location"].to_str().expect("text");
    at.to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_export_outlives_a_deletion_and_stops_when_cancelled() {
    let root = std::env::temp_dir().join(format!("fhir-axum-busy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("assets dir");
    let db = root.join("fhir.sqlite");
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
    let store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open");
    store.init("busy-test").await.expect("install");
    let audit = Audit {
        actor: "busy-test".into(),
        ..Audit::default()
    };
    for n in 0..PATIENTS {
        let patient = json!({"resourceType": "Patient", "id": id(n), "active": true});
        store.put(&patient, &audit).await.expect("put");
    }
    drop(store);
    let asset = map.to_gz_bytes().expect("encode");
    std::fs::write(assets.join("fhir-sqlite-relmap-r5.json.gz"), asset).expect("asset");

    let key = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut claims = Claims::new().expect("claims");
    claims.subject("dr-busy").expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &key.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");
    let token = format!("Bearer {token}");
    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(key.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_DB", &db);
    std::env::set_var("FHIR_AXUM_EXPORT_MAX_JOBS", "1");
    std::env::set_var("FHIR_AXUM_ASSETS", &assets);
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", root.join("exports"));
    let (_ctx, app) = boot(Environment::Test).await.expect("boot");

    // The last to be read are deleted, the very last first, while the export reads.
    let status_at = kick_off(&app, &token).await;
    for n in (PATIENTS - DELETED..PATIENTS).rev() {
        let (status, _, text) = call(
            &app,
            Method::DELETE,
            &format!("/r5/Patient/{}", id(n)),
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    }
    let begun = Instant::now();
    let manifest = loop {
        let (status, _, text) = call(&app, Method::GET, &status_at, &token).await;
        if status == StatusCode::OK {
            break serde_json::from_str::<Value>(&text).expect("json");
        }
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert!(begun.elapsed().as_secs() < 60, "not done");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let output = &manifest["output"][0];
    let url = output["url"].as_str().expect("url");
    let path = &url[url.find("/r5/").expect("path")..];
    let (status, _, lines) = call(&app, Method::GET, path, &token).await;
    assert_eq!(status, StatusCode::OK, "{lines}");
    let ids: Vec<String> = lines
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).expect("json")["id"]
                .as_str()
                .expect("id")
                .to_string()
        })
        .collect();
    assert_eq!(output["count"], ids.len());
    // The worker reads ascending IDs and the client deletes descending IDs.
    // Every schedule yields a prefix, including the one where all reads win.
    // The write_page unit test forces deletion between listing and reading.
    assert!((PATIENTS - DELETED..=PATIENTS).contains(&ids.len()));
    assert_eq!(ids, (0..ids.len()).map(id).collect::<Vec<_>>());

    // Cancelled as it runs: its files go, and so does its worker.
    let status_at = kick_off(&app, &token).await;
    let (status, _, text) = call(&app, Method::DELETE, &status_at, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{text}");
    let (status, _, _) = call(&app, Method::GET, &status_at, &token).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let of_job = |at: &str| {
        root.join("exports")
            .join(at.rsplit('/').next().expect("id"))
    };
    assert!(!of_job(&status_at).exists());
    // SV2.15c: its place under the limit of one is free once the worker stops.
    let begun = Instant::now();
    loop {
        let uri = "/r5/$export?_type=Patient";
        let (status, _, text) = call(&app, Method::GET, uri, &token).await;
        if status == StatusCode::ACCEPTED {
            break;
        }
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert!(begun.elapsed().as_secs() < 60, "the worker did not stop");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let _ = std::fs::remove_dir_all(&root);
}
