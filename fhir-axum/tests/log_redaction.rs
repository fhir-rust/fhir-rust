//! `T11.7`: nothing a client stored or searched for reaches the log, at any level
//! (`O10.2`). One test, because the logger and the mounted stores are process-wide.

use std::sync::{Arc, Mutex, PoisonError};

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

/// What the log must never hold. A number stands for an identifier.
const MARKERS: [&str; 2] = ["Zzmarkername", "7770001234"];

static LOG: Log = Log(Mutex::new(String::new()));

struct Log(Mutex<String>);

impl Log {
    fn push(&self, text: &str) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.push_str(text);
        all.push('\n');
    }

    fn take(&self) -> String {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        self.push(&format!(
            "{} {} {}",
            record.level(),
            record.target(),
            record.args()
        ));
    }
    fn flush(&self) {}
}

struct Writer;

impl std::io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LOG.push(&String::from_utf8_lossy(bytes));
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<&Value>,
) -> StatusCode {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in [
        ("authorization", token),
        ("content-type", "application/fhir+json"),
        ("prefer", "respond-async"),
    ] {
        request = request.header(name, value);
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let answer = app.clone().oneshot(request.body(body).expect("request"));
    let answer = answer.await.expect("answer");
    let status = answer.status();
    to_bytes(answer.into_body(), 1 << 22).await.expect("body");
    status
}

/// Writes, reads and searches, some refused and some failing, all with the markers.
async fn use_everything(app: &Router, token: &str, disk: &rusqlite::Connection, id: &str) {
    let [name, number] = MARKERS;
    let patient = |extra: Value| {
        let mut p = json!({"resourceType": "Patient", "id": id, "name": [{"family": name}],
                           "identifier": [{"system": "urn:x", "value": number}]});
        p.as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        p
    };
    let good = patient(json!({}));
    let changed = patient(json!({"active": true}));
    let one = format!("/r5/Patient/{id}");
    let by_name = format!("/r5/Patient?family={name}");
    let put = async |body: &Value| call(app, Method::PUT, &one, token, Some(body)).await;
    let get = async |uri: &str| call(app, Method::GET, uri, token, None).await;

    assert_eq!(put(&good).await, StatusCode::CREATED);
    // Refused, each with the marker in what is wrong.
    for wrong in [
        json!({"gender": name}),
        json!({"birthDate": name}),
        json!({ name: name }),
        json!({"active": number}),
    ] {
        let status = put(&patient(wrong.clone())).await;
        assert!(status.is_client_error(), "{wrong}: {status}");
    }
    for uri in [
        one.clone(),
        format!("{one}/_history"),
        "/r5/_history".to_string(),
        by_name.clone(),
        format!("/r5/Patient?identifier=urn:x|{number}&_total=accurate"),
        "/r5/$export?_type=Patient".to_string(),
    ] {
        assert!(get(&uri).await.is_success(), "{uri}");
    }
    for uri in [
        format!("/r5/Patient?{name}={number}"),
        format!("/r5/Patient?birthdate={name}"),
        format!("/r5/Patient/{name}"),
        format!("/r5/{name}/{number}"),
        format!("/{name}?q={number}"),
        format!("/r5/$export?_type={name}"),
    ] {
        assert!(get(&uri).await.is_client_error(), "{uri}");
    }
    // A database that fails says why in the log, and must not say for whom.
    for table in ["patient_name", "patient"] {
        let sql = format!("ALTER TABLE \"{table}\" RENAME TO \"hidden\"");
        disk.execute_batch(&sql).expect("hide");
        assert_eq!(put(&changed).await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(get(&by_name).await, StatusCode::INTERNAL_SERVER_ERROR);
        let sql = format!("ALTER TABLE \"hidden\" RENAME TO \"{table}\"");
        disk.execute_batch(&sql).expect("show");
    }
    let gone = call(app, Method::DELETE, &one, token, None).await;
    assert_eq!(gone, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_never_holds_what_was_stored_or_searched_for() {
    // Without a subscriber, every event goes to the `log` crate, as every
    // dependency's own records do.
    log::set_logger(&LOG).expect("the only logger");
    log::set_max_level(log::LevelFilter::Trace);

    let root = std::env::temp_dir().join(format!("fhir-axum-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("assets dir");
    let db = root.join("fhir.sqlite");
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
    let store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open");
    store.init("log-test").await.expect("install");
    drop(store);
    let asset = map.to_gz_bytes().expect("encode");
    std::fs::write(assets.join("fhir-sqlite-relmap-r5.json.gz"), asset).expect("asset");

    let key = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut claims = Claims::new().expect("claims");
    claims.subject("dr-log").expect("subject");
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
    let disk = rusqlite::Connection::open(root.join("fhir-r5.sqlite")).expect("open");

    let check = |how: &str| {
        let text = LOG.take();
        // It did listen: the start, the requests and the failures are there.
        for said in ["http-request", "store failure"] {
            assert!(text.contains(said), "{how}: no {said:?} in the log: {text}");
        }
        for marker in MARKERS.iter().chain([&token.as_str()]) {
            let line = text.lines().find(|l| l.contains(marker));
            assert_eq!(line, None, "{how}");
        }
    };
    use_everything(&app, &token, &disk, "a").await;
    check("log");

    // As the server itself logs.
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(|| Writer)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
    use_everything(&app, &token, &disk, "b").await;
    check("tracing");
    let _ = std::fs::remove_dir_all(&root);
}
