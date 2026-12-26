//! `SV2.4`: when the database itself is damaged, a request fails. It is never
//! answered as if nothing were stored. One test, because the mounted stores are
//! process-wide.

use std::sync::Arc;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::boot;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::claims::Claims;
use pasetors::keys::Generate as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;

async fn call(
    app: &Router,
    method: &Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let res = app
        .clone()
        .oneshot(request.body(body).expect("request"))
        .await
        .expect("answer");
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 22).await.expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf8"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_database_is_an_error_and_not_an_empty_one() {
    let root = std::env::temp_dir().join(format!("fhir-axum-broken-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("assets dir");
    let db = root.join("fhir.sqlite");
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources
        .retain(|name, _| name == "Patient" || name == "Observation");
    let store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open");
    store.init("broken-test").await.expect("install");
    drop(store);
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("asset");

    let key = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut claims = Claims::new().expect("claims");
    claims.subject("dr-broken").expect("subject");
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
    std::env::set_var("FHIR_AXUM_ASSETS", &assets);
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", root.join("exports"));
    let (_ctx, app) = boot(Environment::Test).await.expect("boot");

    let headers = [
        ("authorization", token.as_str()),
        ("content-type", "application/fhir+json"),
    ];
    let patient = json!({"resourceType": "Patient", "id": "p-1", "name": [{"family": "Kept"}]});
    let observation = json!({"resourceType": "Observation", "id": "o-1", "status": "final",
                             "code": {"text": "x"}, "subject": {"reference": "Patient/p-1"}});
    for (uri, body) in [
        ("/r5/Patient/p-1", &patient),
        ("/r5/Observation/o-1", &observation),
    ] {
        let (status, text) = call(&app, &Method::PUT, uri, &headers, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
    }

    let reads = [
        "/r5/Patient/p-1",
        "/r5/Patient/p-1/_history/1",
        "/r5/Patient/p-1/_history",
        "/r5/Patient/_history",
        "/r5/_history",
        "/r5/Patient?family=Kept",
        "/r5/Observation?_id=o-1&_include=Observation:subject",
    ];
    let disk = rusqlite::Connection::open(root.join("fhir-r5.sqlite")).expect("open");
    let tables = ["patient", "patient_history"];
    let rename = |from: &str, to: &str| {
        for table in tables {
            let sql = format!("ALTER TABLE \"{table}{from}\" RENAME TO \"{table}{to}\"");
            disk.execute_batch(&sql).expect(&sql);
        }
    };
    // Only the history is lost: whether an id was deleted cannot be told, so the
    // answer is not "never existed".
    disk.execute_batch("ALTER TABLE \"patient_history\" RENAME TO \"hidden\"")
        .expect("hide");
    let (status, text) = call(&app, &Method::GET, "/r5/Patient/other", &headers, None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    disk.execute_batch("ALTER TABLE \"hidden\" RENAME TO \"patient_history\"")
        .expect("show");
    let (status, _) = call(&app, &Method::GET, "/r5/Patient/other", &headers, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // SV2.15: an export that fails part way says so, without the reason, and
    // keeps nothing of what it had written: Observation comes before Patient.
    for table in ["patient_name", "patient"] {
        let hide = format!("ALTER TABLE \"{table}\" RENAME TO \"hidden\"");
        disk.execute_batch(&hide).expect("hide");
        let export = "/r5/$export?_type=Observation,Patient";
        let respond_async = [headers[0], ("prefer", "respond-async")];
        let (status, text) = call(&app, &Method::GET, export, &respond_async, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        let jobs = || std::fs::read_dir(root.join("exports")).expect("exports");
        let begun = std::time::Instant::now();
        while jobs().count() > 0 {
            assert!(begun.elapsed().as_secs() < 60, "{table}: files are kept");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let show = format!("ALTER TABLE \"hidden\" RENAME TO \"{table}\"");
        disk.execute_batch(&show).expect("show");
    }

    rename("", "_lost");
    let changed = json!({"resourceType": "Patient", "id": "p-1", "name": [{"family": "Changed"}]});
    let new = json!({"resourceType": "Patient", "name": [{"family": "New"}]});
    let once = [headers[0], headers[1], ("if-none-exist", "family=Kept")];
    let mut requests: Vec<_> = reads
        .iter()
        .map(|uri| (Method::GET, *uri, &headers[..], None))
        .collect();
    requests.push((Method::PUT, "/r5/Patient/p-1", &headers, Some(&changed)));
    requests.push((Method::POST, "/r5/Patient", &headers, Some(&new)));
    requests.push((Method::POST, "/r5/Patient", &once, Some(&new)));
    requests.push((Method::DELETE, "/r5/Patient/p-1", &headers, None));
    requests.push((Method::DELETE, "/r5/Patient?family=Kept", &headers, None));
    for (method, uri, headers, body) in requests {
        let (status, text) = call(&app, &method, uri, headers, body).await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{method} {uri}: {text}"
        );
        let outcome: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(outcome["issue"][0]["code"], "exception", "{method} {uri}");
        // SV2.7: neither the database's words nor the client's.
        for leak in ["no such table", "patient_lost", "Kept", "Changed"] {
            assert!(!text.contains(leak), "{method} {uri}: {text}");
        }
    }

    // Nothing was half done: once the tables are back, so is every answer.
    rename("_lost", "");
    for uri in reads {
        let (status, text) = call(&app, &Method::GET, uri, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {text}");
        assert!(text.contains("Kept") && !text.contains("Changed"), "{uri}");
    }
    let (_, text) = call(
        &app,
        &Method::GET,
        "/r5/Patient/p-1/_history",
        &headers,
        None,
    )
    .await;
    let history: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(history["entry"].as_array().map(Vec::len), Some(1));
    let _ = std::fs::remove_dir_all(&root);
}
