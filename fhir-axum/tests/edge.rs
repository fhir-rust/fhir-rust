//! What the edge says about the store behind it: whose times and versions a
//! response carries, what a busy store and a slow request are answered with, and
//! what startup logs. One test, because the mounted stores are process-wide.

use std::sync::{Arc, Mutex};

use axa::{AppContext, Environment};
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::{boot, config, router};
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::keys::Generate;
use serde_json::{json, Value};
use tower::ServiceExt;

const FHIR_JSON: &str = "application/fhir+json";
const BASE: &str = "https://fhir.example.org/api";

fn mint_token(
    kp: &pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4>,
    subject: &str,
) -> String {
    use pasetors::claims::Claims;
    let mut claims = Claims::new().expect("claims");
    claims.subject(subject).expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &kp.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");
    format!("Bearer {token}")
}

async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let body = match body {
        Some(s) => Body::from(s),
        None => Body::empty(),
    };
    let resp = router
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("oneshot");
    let status = resp.status();
    let hdrs = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (
        status,
        hdrs,
        String::from_utf8(bytes.to_vec()).expect("utf8"),
    )
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn requests_in_class(class: &str) -> u64 {
    let res = fhir_axum::admin::router()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("metrics");
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    let label = format!("class=\"{class}\"");
    text.lines()
        .find(|l| l.contains(&label))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no {class} count in {text}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn responses_carry_the_servers_facts_and_a_busy_store_says_so() {
    let log = Captured::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish(),
    )
    .expect("the only subscriber");

    let root = std::env::temp_dir().join(format!("fhir-axum-edge-{}", std::process::id()));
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
    store.init("edge-test").await.expect("init");
    drop(store);
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("write asset");

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let token = mint_token(&kp, "dr-edge");
    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", db.to_str().expect("utf8"));
    std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().expect("utf8"));
    std::env::set_var(
        "FHIR_AXUM_EXPORT_DIR",
        root.join("exports").to_str().expect("utf8"),
    );
    std::env::set_var("FHIR_AXUM_BASE_URL", format!("{BASE}/"));
    std::env::remove_var("FHIR_AXUM_ADMIN_BIND");
    std::env::remove_var(fhir_axum::terminology::ENV_RF2);

    let (_ctx, app) = boot(Environment::Test).await.expect("boot");
    let logged = String::from_utf8(log.0.lock().expect("lock").clone()).expect("utf8");
    // M3.16c: a witness before the first write.
    assert!(
        logged.lines().any(|l| l.contains("audit_checkpoint")
            && l.contains("startup")
            && l.contains("witness=")),
        "{logged}"
    );
    assert!(logged.contains("no chain key is set"), "{logged}");

    let auth = [
        ("authorization", token.as_str()),
        ("content-type", FHIR_JSON),
    ];
    let json_of = |text: &str| serde_json::from_str::<Value>(text).expect("json");

    // SV2.21a: the client's time is not the server's.
    let sent = json!({"resourceType": "Patient", "id": "p-1", "name": [{"family": "Edge"}],
                      "meta": {"lastUpdated": "1999-01-01T00:00:00Z"}})
    .to_string();
    let (st, headers, text) = call(&app, Method::PUT, "/r5/Patient/p-1", &auth, Some(sent)).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    assert_eq!(
        headers[header::LOCATION],
        format!("{BASE}/r5/Patient/p-1/_history/1")
    );
    let time = json_of(&text)["meta"]["lastUpdated"].clone();
    let written: jiff::Timestamp = time.as_str().expect("a time").parse().expect("an instant");
    let age = jiff::Timestamp::now().duration_since(written);
    assert!(age.as_secs().abs() < 120, "{time}");

    let (_, _, read) = call(&app, Method::GET, "/r5/Patient/p-1", &auth, None).await;
    assert_eq!(json_of(&read)["meta"]["lastUpdated"], time, "read");
    let (_, _, vread) = call(&app, Method::GET, "/r5/Patient/p-1/_history/1", &auth, None).await;
    assert_eq!(json_of(&vread)["meta"]["lastUpdated"], time, "vread");
    for (path, what) in [
        ("/r5/Patient?family=Edge", "search"),
        ("/r5/Patient/p-1/_history", "history"),
    ] {
        let (_, _, text) = call(&app, Method::GET, path, &auth, None).await;
        let entry = json_of(&text)["entry"][0].clone();
        assert_eq!(entry["fullUrl"], format!("{BASE}/r5/Patient/p-1"), "{what}");
        assert_eq!(entry["resource"]["meta"]["lastUpdated"], time, "{what}");
    }

    // SV2.14: two preconditions, of which only one could be checked.
    let (st, _, text) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            auth[0],
            auth[1],
            ("if-none-exist", "_id=none"),
            ("if-none-exist", "_id=p-1"),
        ],
        Some(r#"{"resourceType":"Patient"}"#.to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");

    // SV2.16: more matches than one `_revinclude` search asks about, and what
    // points at the first and at the last of them.
    for n in 0..101 {
        let id = format!("many-{n:03}");
        let body = json!({"resourceType": "Patient", "id": id, "name": [{"family": "Many"}]});
        let uri = format!("/r5/Patient/{id}");
        let (st, _, text) = call(&app, Method::PUT, &uri, &auth, Some(body.to_string())).await;
        assert_eq!(st, StatusCode::CREATED, "{text}");
    }
    for (id, of) in [("obs-first", "many-000"), ("obs-last", "many-100")] {
        let body = json!({"resourceType": "Observation", "id": id, "status": "final",
                          "code": {"text": "x"}, "subject": {"reference": format!("Patient/{of}")}});
        let uri = format!("/r5/Observation/{id}");
        let (st, _, text) = call(&app, Method::PUT, &uri, &auth, Some(body.to_string())).await;
        assert_eq!(st, StatusCode::CREATED, "{text}");
    }
    let uri = "/r5/Patient?family=Many&_count=200&_revinclude=Observation:subject";
    let (st, _, text) = call(&app, Method::GET, uri, &auth, None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let bundle = json_of(&text);
    let ids: Vec<&str> = bundle["entry"]
        .as_array()
        .expect("entries")
        .iter()
        .filter_map(|e| e["resource"]["id"].as_str())
        .collect();
    assert_eq!(ids.len(), 103, "{ids:?}");
    assert_eq!((ids[0], ids[100]), ("many-000", "many-100"));
    assert!(
        ids.contains(&"obs-first") && ids.contains(&"obs-last"),
        "{ids:?}"
    );

    check_include_limits(&app, &auth).await;

    // Another process holds the write lock for longer than a request may take.
    let holder = rusqlite::Connection::open(root.join("fhir-r5.sqlite")).expect("open");
    holder.execute_batch("BEGIN IMMEDIATE").expect("hold");
    let body = json!({"resourceType": "Patient", "id": "p-2"}).to_string();
    let (st, headers, text) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-2",
        &auth,
        Some(body.clone()),
    )
    .await;
    // SV2.4: worth trying again, so not a `500`.
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert_eq!(headers[header::RETRY_AFTER], "2");
    assert_eq!(json_of(&text)["issue"][0]["code"], "transient");

    // SV4.3: a request the timeout ended is counted.
    let mut hasty = config(&Environment::Test).expect("config");
    hasty.http.timeout_seconds = 1;
    let hasty = router(&AppContext::new(Environment::Test, (), hasty)).expect("router");
    let before = requests_in_class("5xx").await;
    let (st, _, text) = call(
        &hasty,
        Method::PUT,
        "/r5/Patient/p-2",
        &auth,
        Some(body.clone()),
    )
    .await;
    // SV2.4a: axa 0.31 answers 504 on a timed-out write so browsers never auto-retry it.
    assert_eq!(st, StatusCode::GATEWAY_TIMEOUT, "{text}");
    assert_eq!(json_of(&text)["issue"][0]["code"], "timeout");
    assert_eq!(requests_in_class("5xx").await, before + 1);

    // And once the lock is gone the same write works.
    holder.execute_batch("ROLLBACK").expect("release");
    let (st, _, text) = call(&app, Method::PUT, "/r5/Patient/p-2", &auth, Some(body)).await;
    assert!(st.is_success(), "{text}");
    let _ = std::fs::remove_dir_all(&root);
}

/// SV2.16 counts distinct resources after removing matches and dangling links.
async fn check_include_limits(app: &Router, auth: &[(&str, &str)]) {
    let link =
        |id: &str| json!({"other": {"reference": format!("Patient/{id}")}, "type": "seealso"});
    let put = async |id: &str, links: Vec<Value>| {
        let body = json!({"resourceType": "Patient", "id": id, "link": links});
        let uri = format!("/r5/Patient/{id}");
        let (st, _, text) = call(app, Method::PUT, &uri, auth, Some(body.to_string())).await;
        assert_eq!(st, StatusCode::CREATED, "{text}");
    };
    let ids: Vec<String> = (0..=1000).map(|n| format!("target-{n:04}")).collect();
    put("panel", ids.iter().map(|id| link(id)).collect()).await;
    let forward = "/r5/Patient?_id=panel&_include=Patient:link";
    let single = "/r5/Patient?_id=root-a&_revinclude=Patient:link";
    let batched = "/r5/Patient?_id=root-a,root-b&_revinclude=Patient:link";
    let combined =
        "/r5/Patient?_id=panel,root-a,root-b&_include=Patient:link&_revinclude=Patient:link";

    // Both matches sort before every target and consume raw reverse search slots.
    put("root-a", vec![link("root-a")]).await;
    put("root-b", vec![link("root-b"), link("panel")]).await;
    let check = async |uri: &str, expected: &[String]| {
        let (st, _, text) = call(app, Method::GET, uri, auth, None).await;
        assert_eq!(st, StatusCode::OK, "{uri}");
        let bundle: Value = serde_json::from_str(&text).expect("bundle");
        let entries = bundle["entry"].as_array().expect("entries");
        let mut actual: Vec<_> = entries
            .iter()
            .filter(|e| e["search"]["mode"] == "include")
            .map(|e| e["resource"]["id"].as_str().expect("id"))
            .collect();
        actual.sort_unstable();
        assert_eq!(actual.len(), expected.len(), "{uri}");
        assert_eq!(actual, expected, "{uri}");
    };
    let too_costly = async |uri: &str| {
        let (st, _, text) = call(app, Method::GET, uri, auth, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}");
        let error: Value = serde_json::from_str(&text).expect("outcome");
        assert_eq!(error["issue"][0]["code"], "too-costly", "{uri}");
        assert!(text.contains("more than 1000 resources"), "{uri}");
    };
    check(forward, &[]).await;
    for id in &ids[..1000] {
        put(id, vec![link("root-a"), link("root-b")]).await;
    }
    for uri in [batched, single, forward, combined] {
        check(uri, &ids[..1000]).await;
    }
    // The forward link to the panel adds one distinct resource to 1,000 reverse hits.
    too_costly(&format!("{batched}&_include=Patient:link")).await;
    put(&ids[1000], vec![link("root-a"), link("root-b")]).await;
    for uri in [batched, single, forward, combined] {
        too_costly(uri).await;
    }
}
