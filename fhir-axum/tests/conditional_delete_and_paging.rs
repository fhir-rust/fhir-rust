//! `If-Match` on delete and other writes (`SV2.5a`, `SV2.5b`) and search paging links
//! (`SV2.12a`), over the real router and a real SQLite store.
//!
//! A separate test binary: the store is a process-global `OnceLock`.

use std::path::PathBuf;
use std::sync::Arc;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if body.is_some() && !has_ct {
        req = req.header(axum::http::header::CONTENT_TYPE, "application/fhir+json");
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let resp = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("json")
    };
    (status, json)
}

fn link<'a>(bundle: &'a Value, relation: &str) -> Option<&'a str> {
    bundle["link"]
        .as_array()?
        .iter()
        .find(|l| l["relation"] == relation)?["url"]
        .as_str()
}

fn match_ids(bundle: &Value) -> Vec<String> {
    bundle["entry"]
        .as_array()
        .expect("entry")
        .iter()
        .filter(|e| e["search"]["mode"] == "match")
        .map(|e| e["resource"]["id"].as_str().expect("id").to_string())
        .collect()
}

async fn boot() -> (Router, String) {
    use pasetors::claims::Claims;
    use pasetors::keys::Generate;

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut claims = Claims::new().expect("claims");
    claims.subject("dr-house").expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &kp.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");

    let scratch = std::env::temp_dir().join(format!("fhir-axum-cond-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).expect("scratch");
    let db = scratch.join("fhir.sqlite");
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
    let bytes = std::fs::read(assets.join("fhir-sqlite-relmap-r5.json.gz")).expect("r5 asset");
    let map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("decode r5");
    let store = fhir_sqlite_store::sqlite::SqliteStore::open(&db, Arc::new(map))
        .await
        .expect("open");
    store.init("cond-test").await.expect("init");
    drop(store);

    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", &db);
    std::env::set_var("FHIR_AXUM_ASSETS", &assets);
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", scratch.join("exports"));

    let (_, router) = app::boot(Environment::Test).await.expect("boot");
    (router, format!("Bearer {token}"))
}

#[tokio::test]
async fn delete_honours_if_match_and_search_pages_with_links() {
    let (app, bearer) = boot().await;
    if_match_on_delete(&app, &bearer).await;
    paging_links(&app, &bearer).await;
}

async fn if_match_on_delete(app: &Router, bearer: &str) {
    let auth = [("authorization", bearer)];
    let with = |tag: &'static str| [("authorization", bearer), ("if-match", tag)];
    let patient = |active: bool| json!({"resourceType": "Patient", "id": "g", "active": active});

    for active in [true, false] {
        call(
            app,
            Method::PUT,
            "/r5/Patient/g",
            &auth,
            Some(patient(active)),
        )
        .await;
    }

    // Unparseable is an error, as on PUT, and deletes nothing.
    for bad in [
        "nonsense", "W/1", "\"2\"", "2", "W/\"2", "W/2\"", "W/\"+2\"",
    ] {
        let (st, body) = call(app, Method::DELETE, "/r5/Patient/g", &with(bad), None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "unparseable If-Match {bad:?}");
        assert_eq!(body["resourceType"], "OperationOutcome");
    }
    let (st, body) = call(
        app,
        Method::DELETE,
        "/r5/Patient/g",
        &[
            ("authorization", bearer),
            ("if-match", "W/\"2\""),
            ("if-match", "W/\"2\""),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "duplicate If-Match");
    assert_eq!(body["resourceType"], "OperationOutcome");

    // Stale: 412, still readable, no deletion in history.
    let (st, body) = call(app, Method::DELETE, "/r5/Patient/g", &with("W/\"1\""), None).await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "stale If-Match: {body}"
    );
    assert_eq!(body["resourceType"], "OperationOutcome");
    let (st, body) = call(app, Method::GET, "/r5/Patient/g", &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["meta"]["versionId"], "2");
    let (_, history) = call(app, Method::GET, "/r5/Patient/g/_history", &auth, None).await;
    assert_eq!(history["entry"].as_array().expect("entry").len(), 2);

    // A precondition this server cannot check is refused, not dropped: on
    // conditional delete and on create.
    let (st, _) = call(
        app,
        Method::DELETE,
        "/r5/Patient?_id=g",
        &with("W/\"1\""),
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "conditional delete with If-Match"
    );
    let (st, _) = call(
        app,
        Method::POST,
        "/r5/Patient",
        &with("W/\"1\""),
        Some(json!({"resourceType": "Patient"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "create with If-Match");
    let (_, all) = call(app, Method::GET, "/r5/Patient?_total=accurate", &auth, None).await;
    assert_eq!(all["total"], 1, "nothing was deleted or created");

    // Current version: deleted.
    let (st, _) = call(app, Method::DELETE, "/r5/Patient/g", &with("W/\"2\""), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = call(app, Method::GET, "/r5/Patient/g", &auth, None).await;
    assert_eq!(st, StatusCode::GONE);

    // What an already-deleted or never-existing id answers under unified H5.4e/SV2.5a.
    for tag in ["W/\"2\"", "W/\"3\""] {
        let (st, _) = call(app, Method::DELETE, "/r5/Patient/g", &with(tag), None).await;
        assert_eq!(st, StatusCode::PRECONDITION_FAILED, "deleted, {tag}");
    }
    let (st, _) = call(app, Method::DELETE, "/r5/Patient/g", &with("W/\"0\""), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "deleted, W/\"0\"");
    let (st, _) = call(
        app,
        Method::DELETE,
        "/r5/Patient/never",
        &with("W/\"1\""),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    let (st, _) = call(
        app,
        Method::DELETE,
        "/r5/Patient/never",
        &with("W/\"0\""),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // Unguarded delete stays idempotent.
    let (st, _) = call(app, Method::DELETE, "/r5/Patient/g", &auth, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

async fn paging_links(app: &Router, bearer: &str) {
    let auth = [("authorization", bearer)];
    let put = |uri: String, body: Value| async move {
        let (st, out) = call(
            app,
            Method::PUT,
            &uri,
            &[("authorization", bearer)],
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{out}");
    };
    put(
        "/r5/Practitioner/doc".into(),
        json!({"resourceType": "Practitioner", "id": "doc"}),
    )
    .await;
    // A family name needing percent-encoding.
    for id in ["p1", "p2"] {
        put(
            format!("/r5/Patient/{id}"),
            json!({"resourceType": "Patient", "id": id,
                   "name": [{"family": "A&B +C", "given": ["Zed"]}],
                   "generalPractitioner": [{"reference": "Practitioner/doc"}]}),
        )
        .await;
    }

    // No _total: the next link must not depend on it. Repeated parameters,
    // an include and a value full of delimiters.
    let query =
        "family=A%26B+%2BC&given=Zed&given=Z&_include=Patient%3Ageneral-practitioner&_count=1";
    let (st, first) = call(
        app,
        Method::GET,
        &format!("/r5/Patient?{query}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{first}");
    assert!(first.get("total").is_none(), "{first}");
    assert_eq!(match_ids(&first), ["p1"]);
    // Relative to the service base, so it survives a TLS-terminating proxy
    // and a path prefix.
    assert_eq!(link(&first, "self"), Some(&*format!("Patient?{query}")));
    let next = link(&first, "next").expect("a next link").to_string();
    assert_eq!(next, format!("Patient?{query}&_offset=1"));

    let (st, second) = call(app, Method::GET, &format!("/r5/{next}"), &auth, None).await;
    assert_eq!(st, StatusCode::OK, "{second}");
    assert_eq!(match_ids(&second), ["p2"]);
    assert_eq!(
        second["entry"].as_array().expect("entry").len(),
        2,
        "include kept"
    );
    assert_eq!(link(&second, "self"), Some(next.as_str()));
    assert_eq!(link(&second, "next"), None, "the last page has no next");

    // A page that exactly holds the matches has no next; _total is kept.
    let (_, exact) = call(
        app,
        Method::GET,
        "/r5/Patient?_count=2&_total=accurate",
        &auth,
        None,
    )
    .await;
    assert_eq!(match_ids(&exact).len(), 2);
    assert_eq!(link(&exact, "next"), None);
    let (_, one) = call(
        app,
        Method::GET,
        "/r5/Patient?_total=accurate&_count=1",
        &auth,
        None,
    )
    .await;
    assert_eq!(one["total"], 2);
    assert_eq!(
        link(&one, "next"),
        Some("Patient?_total=accurate&_count=1&_offset=1")
    );
    // `_sort` is refused, so no `next` link ever has to carry an order.
    let (st, _) = call(app, Method::GET, "/r5/Patient?_sort=family", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // No parameters at all.
    let (_, bare) = call(app, Method::GET, "/r5/Patient", &auth, None).await;
    assert_eq!(link(&bare, "self"), Some("Patient"));
    assert_eq!(link(&bare, "next"), None);
}
