//! In-process HTTP and lifecycle integration suite for `fhir-axum`.
//!
//! Drives the real Axum routers built by `app::router`
//! and `admin::router` through `tower::ServiceExt::oneshot` against a real
//! SQLite FHIR store, real PASETO v4.public Ed25519 credentials, and a real
//! synthetic SNOMED CT RF2 snapshot — with zero TCP sockets so it runs
//! deterministically in offline/sandboxed environments as well as CI.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::boot;
use serde_json::{json, Value};
use snomed::core::sctid::{ComponentType, SctId};
use tower::ServiceExt;

const FHIR_JSON: &str = "application/fhir+json";
const VERSION: &str = "http://snomed.info/sct/900000000000207008/version/20190731";
const ROOT: &str = "138875005";
const FINDING: &str = "404684003";
const DISEASE: &str = "64572001";
const SYSTEM: &str = "http://snomed.info/sct";

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write fixture");
}

fn write_snomed_release(root: &Path) {
    let module = "900000000000207008";
    write_file(
        root,
        "Snapshot/Terminology/sct2_Concept_Snapshot_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tdefinitionStatusId\n\
             {ROOT}\t20190731\t1\t{module}\t900000000000074008\n\
             {FINDING}\t20190731\t1\t{module}\t900000000000074008\n\
             {DISEASE}\t20190731\t1\t{module}\t900000000000074008\n"
        ),
    );
    let desc = |item: u64| SctId::compose(item, ComponentType::Description, None).unwrap();
    let fsn = "900000000000003001";
    let synonym = "900000000000013009";
    let cs = "900000000000448009";
    write_file(
        root,
        "Snapshot/Terminology/sct2_Description_Snapshot-en_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tconceptId\tlanguageCode\ttypeId\tterm\tcaseSignificanceId\n\
             {}\t20190731\t1\t{module}\t{ROOT}\ten\t{fsn}\tSNOMED CT Concept (SNOMED RT+CTV3)\t{cs}\n\
             {}\t20190731\t1\t{module}\t{FINDING}\ten\t{fsn}\tClinical finding (finding)\t{cs}\n\
             {}\t20190731\t1\t{module}\t{FINDING}\ten\t{synonym}\tClinical finding\t{cs}\n\
             {}\t20190731\t1\t{module}\t{DISEASE}\ten\t{fsn}\tDisease (disorder)\t{cs}\n",
            desc(1001),
            desc(1002),
            desc(1004),
            desc(1003),
        ),
    );
    write_file(
        root,
        "Snapshot/Refset/Language/der2_cRefset_LanguageSnapshot-en_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\trefsetId\treferencedComponentId\tacceptabilityId\n\
             80000000-0000-4000-8000-000000000001\t20190731\t1\t{module}\t900000000000509007\t{}\t900000000000548007\n",
            desc(1004),
        ),
    );
    let rel = |item: u64| SctId::compose(item, ComponentType::Relationship, None).unwrap();
    write_file(
        root,
        "Snapshot/Terminology/sct2_Relationship_Snapshot_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tsourceId\tdestinationId\trelationshipGroup\ttypeId\tcharacteristicTypeId\tmodifierId\n\
             {}\t20190731\t1\t{module}\t{FINDING}\t{ROOT}\t0\t116680003\t900000000000011006\t900000000000451002\n\
             {}\t20190731\t1\t{module}\t{DISEASE}\t{FINDING}\t0\t116680003\t900000000000011006\t900000000000451002\n",
            rel(1001),
            rel(1002),
        ),
    );
}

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
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if body.is_some() && !has_ct {
        req = req.header(header::CONTENT_TYPE, FHIR_JSON);
    }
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

fn json_body(text: &str) -> Value {
    serde_json::from_str(text).expect("valid json")
}

#[tokio::test]
async fn full_in_process_server_lifecycle_and_http_surface() {
    use pasetors::keys::Generate;

    // 2. Before store & auth init: verify admin /health (200) and /ready (503).
    let admin = fhir_axum::admin::router();
    let (st, _, _) = call(&admin, Method::GET, "/health", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(&admin, Method::GET, "/ready", &[], None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    // Prepare isolated temp scratch dir, SQLite R5 DB, and SNOMED RF2 snapshot.
    let kp =
        pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("keypair");
    let auth_hdr = mint_token(&kp, "dr-house");

    let scratch = std::env::temp_dir().join(format!("fhir-axum-inproc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).expect("scratch");
    let db = scratch.join("fhir.sqlite");
    let export_dir = scratch.join("exports");
    let snomed_dir = scratch.join("snomed");
    write_snomed_release(&snomed_dir);

    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
    let bytes = std::fs::read(assets.join("fhir-sqlite-relmap-r5.json.gz")).expect("r5 asset");
    let map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("decode r5");
    let s = fhir_sqlite_store::sqlite::SqliteStore::open(&db, Arc::new(map))
        .await
        .expect("open sqlite");
    s.init("inproc-test").await.expect("init schema");
    drop(s);

    // Exercise `app::boot` -> `app::prepare` failure paths (missing key, bogus backend, PG without DSN, bad PG DSN).
    std::env::set_var("FHIR_AXUM_BASE_URL", "https://failed.example");
    std::env::remove_var(fhir_axum::auth::ENV_PUBLIC_KEY);
    std::env::remove_var("FHIR_AXUM_ADMIN_BIND");
    assert!(boot(Environment::Test).await.is_err());

    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_DB", db.to_str().unwrap());
    std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().unwrap());
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", export_dir.to_str().unwrap());

    std::env::set_var("FHIR_AXUM_BACKEND", "bogus");
    assert!(boot(Environment::Test).await.is_err());

    std::env::set_var("FHIR_AXUM_BACKEND", "postgresql");
    std::env::remove_var("FHIR_AXUM_PG_DSN");
    assert!(boot(Environment::Test).await.is_err());

    std::env::set_var("FHIR_AXUM_PG_DSN", "not a valid dsn ===");
    assert!(boot(Environment::Test).await.is_err());
    std::env::remove_var("FHIR_AXUM_PG_DSN");

    // Exercise `terminology::init_from_env` / `load` errors before SNOMED loads.
    std::env::set_var(fhir_axum::terminology::ENV_VERSION, VERSION);
    std::env::remove_var(fhir_axum::terminology::ENV_RF2);
    assert!(fhir_axum::terminology::init_from_env().is_err());

    let empty_rf2 = scratch.join("empty-rf2");
    std::fs::create_dir_all(&empty_rf2).unwrap();
    assert!(fhir_axum::terminology::load(&empty_rf2, None, None).is_err());

    // Configure full valid environment and boot the app in-process (zero TCP sockets).
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var(
        fhir_axum::terminology::ENV_RF2,
        snomed_dir.to_str().unwrap(),
    );
    std::env::set_var(fhir_axum::terminology::ENV_VERSION, VERSION);
    std::env::set_var(
        fhir_axum::terminology::ENV_LANGUAGE_REFSET,
        "900000000000509007",
    );
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");

    // Pre-drop an orphan dir in export_dir so `start_retention` removes it and logs warning.
    let orphan_id = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(export_dir.join(&orphan_id)).unwrap();

    std::env::set_var("FHIR_AXUM_BASE_URL", "https://ready.example");
    let (ctx, app) = boot(Environment::Test).await.expect("boot");
    assert!(!export_dir.join(&orphan_id).exists());

    // Cover non-loopback listener posture refusal in `before_run`.
    let mut non_loopback_ctx = ctx.clone();
    Arc::make_mut(&mut non_loopback_ctx.config).server.binding = "0.0.0.0".to_string();
    std::env::remove_var("FHIR_AXUM_TLS_TERMINATED_UPSTREAM");
    assert!(fhir_axum::app::prepare(&non_loopback_ctx).await.is_err());

    // Home endpoint (/api) is unauthenticated and works immediately.
    let (st, _, body) = call(&app, Method::GET, "/api", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["app_name"], "fhir-axum");

    // Second `store::init` returns cached versions; second `terminology::install` errors.
    assert!(
        fhir_axum::store::init(fhir_axum::store::BackendConfig::Sqlite {
            db_path: db.to_str().unwrap(),
            assets_dir: assets.to_str().unwrap(),
        })
        .await
        .is_ok()
    );
    let dup_rel = fhir_axum::terminology::load(&snomed_dir, None, None).unwrap();
    assert!(fhir_axum::terminology::install(dup_rel).is_err());

    // 4. Admin `/ready` is now 200 OK (pings live SQLite)!
    let (st, _, body) = call(&admin, Method::GET, "/ready", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, "ready\n");

    // 5. Auth middleware rejects unauthenticated request and logs to `access_log`.
    let store = fhir_axum::store::versions()
        .unwrap()
        .get("r5")
        .expect("r5 mounted");
    let before_log = store.access_log_len().await.unwrap();
    let (st, _, _) = call(&app, Method::GET, "/r5/Patient/no-auth", &[], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(store.access_log_len().await.unwrap() > before_log);

    let auth = [("authorization", auth_hdr.as_str())];

    // 6. Metadata & unknown version.
    let (st, hdrs, body) = call(&app, Method::GET, "/r5/metadata", &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::CONTENT_TYPE).unwrap(), FHIR_JSON);
    let cap = json_body(&body);
    assert_eq!(cap["resourceType"], "CapabilityStatement");
    // F-126: the live response, in the release's own model.
    serde_json::from_str::<fhir::r5::resources::CapabilityStatement>(&body)
        .expect("a valid R5 CapabilityStatement");
    let (st, _, _) = call(&app, Method::GET, "/r9/metadata", &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 7. POST create + validation errors + conditional create (If-None-Exist).
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &auth,
        Some("{bad".into()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(&app, Method::POST, "/r5/Patient", &auth, Some("{}".into())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &auth,
        Some(json!({"resourceType": "Observation"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Missing required element -> 422 Unprocessable Entity (StoreFailure::Invalid).
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Observation",
        &auth,
        Some(json!({"resourceType": "Observation", "status": "final"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Normal POST create.
    let p_body = json!({
        "resourceType": "Patient",
        "name": [{"family": "Lovelace", "given": ["Ada"]}],
        "active": true
    })
    .to_string();
    let (st, hdrs, body) = call(&app, Method::POST, "/r5/Patient", &auth, Some(p_body)).await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(hdrs.get(header::LOCATION).is_some());
    assert_eq!(hdrs.get(header::ETAG).unwrap(), "W/\"1\"");
    let created = json_body(&body);
    let pid = created["id"].as_str().unwrap().to_string();

    // Conditional create: malformed header (400), created (201), existing (200), multiple (412).
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[("authorization", &auth_hdr), ("if-none-exist", "   ")],
        Some(json!({"resourceType": "Patient"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let cond_body = json!({
        "resourceType": "Patient",
        "identifier": [{"system": "http://ex", "value": "unique-1"}],
        "name": [{"family": "CondUnique"}]
    })
    .to_string();
    let (st, _, body) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", &auth_hdr),
            ("if-none-exist", "identifier=http://ex|unique-1"),
        ],
        Some(cond_body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cond_id = json_body(&body)["id"].as_str().unwrap().to_string();

    let (st, _, body) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", &auth_hdr),
            ("if-none-exist", "identifier=http://ex|unique-1"),
        ],
        Some(cond_body),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["id"], cond_id);

    // Create two patients with same family to trigger If-None-Exist Multiple (412) and CondDelete Multiple (412).
    for id in ["dup-1", "dup-2"] {
        let (st, _, _) = call(
            &app,
            Method::PUT,
            &format!("/r5/Patient/{id}"),
            &auth,
            Some(
                json!({"resourceType": "Patient", "id": id, "name": [{"family": "Twin"}]})
                    .to_string(),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", &auth_hdr),
            ("if-none-exist", "family=Twin"),
        ],
        Some(json!({"resourceType": "Patient", "name": [{"family": "Twin"}]}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);

    // 8. PUT update, id mismatch, non-string id, If-Match bad/stale/valid, upsert without id in body.
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &auth,
        Some(json!({"resourceType": "Patient", "id": "wrong"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &auth,
        Some(json!({"resourceType": "Patient", "id": 123}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, body) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &[("authorization", &auth_hdr), ("if-match", "not-a-ver")],
        Some(json!({"resourceType": "Patient", "id": "p-upsert"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let _ = body;

    // F-174 (`SV2.3a`): PUT omitting `"id"` in body -> 400 Bad Request naming Patient.id.
    let (st, _, missing_id_body) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &auth,
        Some(json!({"resourceType": "Patient", "active": true}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(&missing_id_body)["issue"][0]["expression"],
        json!(["Patient.id"])
    );

    // Create at client-chosen id -> 201 + Location.
    let (st, hdrs, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &auth,
        Some(json!({"resourceType": "Patient", "id": "p-upsert", "active": true}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap(),
        "https://ready.example/r5/Patient/p-upsert/_history/1"
    );

    // Stale If-Match -> 412 Conflict.
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &[("authorization", &auth_hdr), ("if-match", "W/\"99\"")],
        Some(json!({"resourceType": "Patient", "id": "p-upsert", "active": false}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);

    // Matching If-Match -> 200 OK, version 2.
    let (st, hdrs, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/p-upsert",
        &[("authorization", &auth_hdr), ("if-match", "W/\"1\"")],
        Some(json!({"resourceType": "Patient", "id": "p-upsert", "active": false}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::ETAG).unwrap(), "W/\"2\"");

    // 9. GET read (200, 404, 410), DELETE, vread (200, 410, 404), history (instance, type, system).
    let (st, _, body) = call(&app, Method::GET, "/r5/Patient/p-upsert", &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["meta"]["versionId"], "2");

    let (st, _, _) = call(&app, Method::GET, "/r5/Patient/does-not-exist", &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, _) = call(&app, Method::DELETE, "/r5/Patient/p-upsert", &auth, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _, _) = call(&app, Method::GET, "/r5/Patient/p-upsert", &auth, None).await;
    assert_eq!(st, StatusCode::GONE);

    // vread: v1 ok (200), v3 deleted (410), v99 missing (404).
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient/p-upsert/_history/1",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient/p-upsert/_history/3",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient/p-upsert/_history/99",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Instance history (200 and 404).
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Patient/p-upsert/_history",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let history = json_body(&body);
    assert_eq!(history["entry"].as_array().unwrap().len(), 3);
    // F-128 (SV2.17): `lastModified` is an instant with an offset, and a client
    // can hand it straight back as `_since`, boundary version included.
    let newest = &history["entry"][0]["response"];
    // SV2.21: every returned version says which one it is.
    assert_versions_stamped(&history);
    let stamp = newest["lastModified"].as_str().unwrap();
    assert!(
        stamp.contains('T') && stamp.parse::<jiff::Timestamp>().is_ok(),
        "lastModified {stamp:?} is not an RFC 3339 instant"
    );
    let (st, _, since) = call(
        &app,
        Method::GET,
        &format!("/r5/Patient/_history?_since={stamp}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{since}");
    assert!(
        json_body(&since)["entry"]
            .as_array()
            .is_some_and(|all| all.iter().any(|e| e["response"] == *newest)),
        "the version at {stamp} is missing: {since}"
    );
    // SV2.17a: instance history serves `_count` and `_since`, and refuses the
    // rest, rather than ignoring a filter and returning more than was asked.
    let get = async |query: &str| {
        let path = format!("/r5/Patient/p-upsert/_history?{query}");
        let (st, _, body) = call(&app, Method::GET, &path, &auth, None).await;
        (st, json_body(&body))
    };
    let (st, page) = get("_count=2").await;
    assert_eq!(st, StatusCode::OK, "{page}");
    assert_eq!(page["entry"].as_array().unwrap().len(), 2, "{page}");
    assert_eq!(page["entry"][0], history["entry"][0], "newest first");
    assert_eq!(page["total"], 3, "every matching version, not the page");
    let (st, all) = get("_since=2000-01-01T00:00:00Z").await;
    assert_eq!((st, &all["total"]), (StatusCode::OK, &3.into()), "{all}");
    let (st, none) = get("_since=2999-01-01T00:00:00Z").await;
    assert_eq!((st, &none["total"]), (StatusCode::OK, &0.into()), "{none}");
    assert!(none["entry"].as_array().is_none_or(Vec::is_empty), "{none}");
    let (st, from_newest) = get(&format!("_since={stamp}")).await;
    assert_eq!(st, StatusCode::OK, "{from_newest}");
    assert_eq!(
        from_newest["entry"][0]["response"], *newest,
        "{from_newest}"
    );
    for query in ["_count=0", "_since=bad", "_at=2020-01-01", "_bogus=1"] {
        let (st, refusal) = get(query).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{query}: {refusal}");
    }

    let (st, _, _) = call(&app, Method::GET, "/r5/Patient/never/_history", &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Type & system history + _count / _since / error params.
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient/_history?_count=10&_since=2020-01-01T00:00:00Z",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(&app, Method::GET, "/r5/_history?_count=5", &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(&app, Method::GET, "/r5/_history?_count=0", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(&app, Method::GET, "/r5/_history?_since=bad", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(&app, Method::GET, "/r5/_history?_bogus=1", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 10. Conditional DELETE: empty criteria (400), no-match (204), multiple (412), single (204).
    let (st, _, _) = call(&app, Method::DELETE, "/r5/Patient", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::DELETE,
        "/r5/Patient?family=Nobody",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = call(&app, Method::DELETE, "/r5/Patient?family=Twin", &auth, None).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    let (st, _, _) = call(
        &app,
        Method::DELETE,
        "/r5/Patient?family=CondUnique",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // 11. Search + _include + _revinclude + all validation error paths.
    let obs = json!({
        "resourceType": "Observation",
        "id": "obs-1",
        "status": "final",
        "code": {"coding": [{"system": "http://loinc.org", "code": "1234-5"}]},
        "subject": {"reference": format!("Patient/{pid}")}
    })
    .to_string();
    let (st, _, _) = call(&app, Method::PUT, "/r5/Observation/obs-1", &auth, Some(obs)).await;
    assert_eq!(st, StatusCode::CREATED);

    // Observation referencing a dangling/nonexistent patient (exercises Ok(None) in fetch_bundle_entries).
    let obs_dangle = json!({
        "resourceType": "Observation",
        "id": "obs-dangle",
        "status": "final",
        "code": {"text": "dangling"},
        "subject": {"reference": "Patient/ghost-patient"}
    })
    .to_string();
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Observation/obs-dangle",
        &auth,
        Some(obs_dangle),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Search with _count, _offset, _total=accurate, _include.
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Observation?_count=10&_offset=0&_total=accurate&_include=Observation:subject:Patient",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let b = json_body(&body);
    assert!(b["total"].as_i64().unwrap() >= 2);
    for entry in b["entry"].as_array().unwrap() {
        let url = entry["fullUrl"].as_str().unwrap();
        assert!(url.starts_with("https://ready.example/r5/"), "{url}");
        let (_, hdrs, _) = call(&app, Method::GET, url, &auth, None).await;
        let version = entry["resource"]["meta"]["versionId"].as_str();
        assert_eq!(
            Some(format!("W/\"{}\"", version.unwrap_or("?")).as_str()),
            hdrs.get(header::ETAG).and_then(|v| v.to_str().ok()),
            "SV2.21: {entry}"
        );
    }
    assert!(b["entry"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["search"]["mode"] == "include"));

    // Search with _revinclude.
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Patient?family=Lovelace&_revinclude=Observation:subject:Patient",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(json_body(&body)["entry"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["search"]["mode"] == "include" && e["resource"]["id"] == "obs-1"));

    // Empty match_ids with valid _include / _revinclude still validates cleanly.
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient?family=NoSuchName&_revinclude=Observation:subject",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Search error cases.
    for bad_q in [
        "/r5/Patient?_count=abc",
        "/r5/Patient?_offset=-1",
        "/r5/Patient?_total=bogus",
        "/r5/Patient?_include:iterate=Patient:organization",
        "/r5/Patient?_include=Patient:organization:iterate",
        "/r5/Patient?_include=badspec",
        "/r5/Patient?_include=Patient:a:b:c",
        "/r5/Patient?_include=Observation:subject",
        "/r5/Patient?_revinclude=Observation:subject:Organization",
        "/r5/Patient?_revinclude=BogusType:subject",
        "/r5/Patient?_include=Patient:no_such_param",
        "/r5/Patient?_include=Patient:family",
        "/r5/Patient?unknown_param=1",
    ] {
        let (st, _, _) = call(&app, Method::GET, bad_q, &auth, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_q}");
    }

    // 12. System POST (Bundle transaction / batch / invalid).
    let (st, _, _) = call(&app, Method::POST, "/r5", &auth, Some("{bad".into())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5",
        &auth,
        Some(json!({"resourceType": "Patient"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5",
        &auth,
        Some(json!({"resourceType": "Bundle", "type": "transaction"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED);
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5",
        &auth,
        Some(json!({"resourceType": "Bundle", "type": "batch"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED);
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5",
        &auth,
        Some(json!({"resourceType": "Bundle", "type": "collection"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 13. Bulk Data $export full lifecycle (kickoff, poll, download NDJSON, cancel, errors).
    let (st, _, _) = call(&app, Method::GET, "/r5/$export", &auth, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let async_hdr = [
        ("authorization", auth_hdr.as_str()),
        ("prefer", "respond-async"),
    ];
    for bad_exp in [
        "/r5/$export?_type=",
        "/r5/$export?_type=NotAType",
        "/r5/$export?_since=2024-01-01",
    ] {
        let (st, _, _) = call(&app, Method::GET, bad_exp, &async_hdr, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_exp}");
    }

    let (st, hdrs, _) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient,Observation",
        &async_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let status_url = hdrs
        .get(header::CONTENT_LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Poll until Complete (200).
    let mut manifest = Value::Null;
    for _ in 0..100 {
        let (st, _, body) = call(&app, Method::GET, &status_url, &auth, None).await;
        if st == StatusCode::OK {
            manifest = json_body(&body);
            break;
        }
        assert_eq!(st, StatusCode::ACCEPTED);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let outputs = manifest["output"].as_array().expect("outputs");
    assert!(!outputs.is_empty());
    let pat_url = outputs.iter().find(|o| o["type"] == "Patient").unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();

    // Download NDJSON file.
    let (st, hdrs, ndjson) = call(&app, Method::GET, &pat_url, &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).unwrap(),
        "application/fhir+ndjson"
    );
    assert!(ndjson.contains("Lovelace"));
    for line in ndjson.lines() {
        let resource: Value = serde_json::from_str(line).unwrap();
        assert!(resource["meta"]["versionId"].is_string(), "SV2.21: {line}");
    }

    // SV2.15b: a download is streamed from disk. A body of known exact size
    // before it is read is one that was loaded whole.
    let request = Request::builder()
        .uri(&pat_url)
        .header(header::AUTHORIZATION, auth_hdr.as_str())
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_LENGTH).unwrap(),
        ndjson.len().to_string().as_str()
    );
    assert!(
        axum::body::HttpBody::size_hint(response.body())
            .exact()
            .is_none(),
        "SV2.15b: the export file was read into memory"
    );
    let streamed = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(streamed, ndjson.as_bytes());

    // SV2.15c: a kick-off over the limit is shed, not queued.
    std::env::set_var("FHIR_AXUM_EXPORT_MAX_JOBS", "0");
    let (st, hdrs, body) = call(&app, Method::GET, "/r5/$export", &async_hdr, None).await;
    std::env::remove_var("FHIR_AXUM_EXPORT_MAX_JOBS");
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "SV2.15c: {body}");
    assert!(hdrs.contains_key(header::RETRY_AFTER), "SV2.15c: {hdrs:?}");

    // Missing output type & missing job & cancel.
    let missing_file = pat_url.replace("/Patient", "/AllergyIntolerance");
    let (st, _, _) = call(&app, Method::GET, &missing_file, &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/$export-file/no-job/Patient",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(&app, Method::GET, "/r5/$export-status/no-job", &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, _) = call(&app, Method::DELETE, &status_url, &auth, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let (st, _, _) = call(&app, Method::DELETE, &status_url, &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 14. SNOMED CT terminology operations ($lookup, $subsumes, $expand + errors).
    let q = |pairs: &[(&str, &str)]| serde_urlencoded::to_string(pairs).unwrap();

    // $lookup happy path with all supported properties + version match.
    let lookup_uri = format!(
        "/r5/CodeSystem/$lookup?{}",
        q(&[
            ("system", SYSTEM),
            ("code", FINDING),
            ("version", VERSION),
            ("property", "inactive"),
            ("property", "moduleId"),
            ("property", "sufficientlyDefined"),
            ("property", "parent"),
            ("property", "child"),
        ])
    );
    let (st, _, body) = call(&app, Method::GET, &lookup_uri, &auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["resourceType"], "Parameters");

    // $lookup errors: wrong version (404), unsupported system (400), unknown code (404),
    // unsupported property (400), normalForm MissingClassification (400).
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$lookup?{}",
            q(&[
                ("system", SYSTEM),
                ("code", FINDING),
                (
                    "version",
                    "http://snomed.info/sct/900000000000207008/version/20200101"
                )
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$lookup?{}",
            q(&[("system", "http://loinc.org"), ("code", FINDING)])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let unknown_sctid = SctId::compose(999_999, ComponentType::Concept, None)
        .unwrap()
        .to_string();
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$lookup?{}",
            q(&[("system", SYSTEM), ("code", &unknown_sctid)])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$lookup?{}",
            q(&[("system", SYSTEM), ("code", FINDING), ("property", "bogus")])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$lookup?{}",
            q(&[
                ("system", SYSTEM),
                ("code", FINDING),
                ("property", "normalForm")
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // $subsumes.
    let (st, _, body) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$subsumes?{}",
            q(&[
                ("system", SYSTEM),
                ("codeA", FINDING),
                ("codeB", DISEASE),
                ("version", VERSION)
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["parameter"][0]["valueCode"], "subsumes");

    // $expand: plain, versioned, activeOnly, includeDesignations, filter, errors.
    let (st, _, body) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/ValueSet/$expand?{}",
            q(&[
                ("url", &format!("{VERSION}?fhir_vs=isa/{FINDING}")),
                ("activeOnly", "true"),
                ("includeDesignations", "true"),
                ("filter", "finding"),
                ("count", "10"),
                ("offset", "0"),
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_body(&body)["resourceType"], "ValueSet");

    // $expand error paths: count > 1000, offset > total, unsupported VS, bad % encoding, bad ECL, no query url.
    for (pairs, want) in [
        (
            vec![("url", "http://snomed.info/sct?fhir_vs"), ("count", "1001")],
            StatusCode::BAD_REQUEST,
        ),
        (
            vec![("url", "http://snomed.info/sct?fhir_vs"), ("offset", "999")],
            StatusCode::BAD_REQUEST,
        ),
        (
            vec![("url", "http://example.org/vs")],
            StatusCode::BAD_REQUEST,
        ),
        (
            vec![("url", "http://snomed.info/sct?fhir_vs=ecl/%ZZ")],
            StatusCode::BAD_REQUEST,
        ),
        (
            vec![("url", "http://snomed.info/sct?fhir_vs=ecl/<<<invalid")],
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (st, _, _) = call(
            &app,
            Method::GET,
            &format!("/r5/ValueSet/$expand?{}", q(&pairs)),
            &auth,
            None,
        )
        .await;
        assert_eq!(st, want, "expand {pairs:?}");
    }

    // 15. Cover remaining error/edge HTTP branches across auth, fhir, export, and terminology.
    // Auth: bad token + attribution headers (`x-forwarded-for`, `x-request-id`, `x-fhir-axum-reason`).
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/metadata",
        &[("authorization", "Bearer v4.public.not-a-valid-token")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/metadata",
        &[
            ("authorization", auth_hdr.as_str()),
            ("x-forwarded-for", "127.0.0.1"),
            ("x-request-id", "req-42"),
            ("x-fhir-axum-reason", "audit-test"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Unknown version (`/r9`) on every route + unknown resource type (`NoSuchType`) store errors.
    for (m, u, b) in [
        (Method::GET, "/r9/Patient/1", None),
        (Method::GET, "/r9/Patient/1/_history/1", None),
        (Method::POST, "/r9/Patient", Some("{}".into())),
        (Method::PUT, "/r9/Patient/1", Some("{}".into())),
        (Method::DELETE, "/r9/Patient/1", None),
        (Method::DELETE, "/r9/Patient?a=1", None),
        (Method::GET, "/r9/Patient", None),
        (Method::GET, "/r9/Patient/1/_history", None),
        (Method::GET, "/r9/_history", None),
        (Method::POST, "/r9", Some("{}".into())),
        (Method::GET, "/r9/$export", None),
        (Method::GET, "/r9/$export-file/x/Patient", None),
    ] {
        let (st, _, _) = call(&app, m, u, &auth, b).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "expected 404 for {u}");
    }
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/1",
        &auth,
        Some("{bad".into()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    for (m, u, b) in [
        (Method::GET, "/r5/NoSuchType/1", None),
        (Method::GET, "/r5/NoSuchType/1/_history/1", None),
        (Method::DELETE, "/r5/NoSuchType/1", None),
        (Method::DELETE, "/r5/NoSuchType?a=1", None),
        (Method::GET, "/r5/NoSuchType/1/_history", None),
        (Method::GET, "/r5/NoSuchType/_history", None),
        (
            Method::POST,
            "/r5/NoSuchType",
            Some(json!({"resourceType": "NoSuchType"}).to_string()),
        ),
    ] {
        let (st, _, _) = call(&app, m, u, &auth, b).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {u}");
    }
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[("authorization", &auth_hdr), ("if-none-exist", "bogus=1")],
        Some(json!({"resourceType": "Patient"}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Search `_include` edge cases: empty match_ids, self-ref skip, unmapped include target type.
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Observation?code=no-such-code&_include=Observation:subject",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let self_pat = json!({
        "resourceType": "Patient",
        "id": "self-p",
        "link": [{"other": {"reference": "Patient/self-p"}, "type": "seealso"}]
    })
    .to_string();
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Patient/self-p",
        &auth,
        Some(self_pat),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient?_id=self-p&_include=Patient:link&_revinclude=Patient:link",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let obs_unmapped = json!({
        "resourceType": "Observation",
        "id": "obs-unmapped",
        "status": "final",
        "code": {"text": "unmapped"},
        "subject": {"reference": "BogusTarget/1"}
    })
    .to_string();
    let (st, _, _) = call(
        &app,
        Method::PUT,
        "/r5/Observation/obs-unmapped",
        &auth,
        Some(obs_unmapped),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Observation?_id=obs-unmapped&_include=Observation:subject",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // `$subsumes` unknown code -> 404.
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/CodeSystem/$subsumes?{}",
            q(&[
                ("system", SYSTEM),
                ("codeA", &unknown_sctid),
                ("codeB", FINDING)
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Export without `_type` (all types) + immediate cancel + deleted NDJSON file + bad TTL / unwritable dir.
    let (st, hdrs, _) = call(&app, Method::GET, "/r5/$export", &async_hdr, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let all_status = hdrs
        .get(header::CONTENT_LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let (st, _, _) = call(&app, Method::DELETE, &all_status, &auth, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // Start one quick Patient export so we can test both disclosure failure on `$export-file` and missing-file 404.
    let (st, hdrs, _) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &async_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let st_url2 = hdrs
        .get(header::CONTENT_LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mut file_url2 = String::new();
    for _ in 0..100 {
        let (st, _, body) = call(&app, Method::GET, &st_url2, &auth, None).await;
        if st == StatusCode::OK {
            file_url2 = json_body(&body)["output"][0]["url"]
                .as_str()
                .unwrap()
                .to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!file_url2.is_empty());

    // Export kickoff with invalid TTL -> 500; unwritable export dir -> 500.
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "not-a-number");
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &async_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");

    let blocking_file = scratch.join("not-a-dir");
    std::fs::write(&blocking_file, "x").unwrap();
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", blocking_file.to_str().unwrap());
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &async_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", export_dir.to_str().unwrap());

    // 16. PR12.5 fail-closed disclosure test across ALL read/search/history/cond-create/export-file paths!
    let r5_db = scratch.join("fhir-r5.sqlite");
    {
        let conn = rusqlite::Connection::open(&r5_db).expect("raw sqlite");
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .expect("busy timeout");
        conn.execute_batch(
            "CREATE TRIGGER block_access_log BEFORE INSERT ON fhir_sqlite_access_log \
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .expect("install trigger");
    }
    for (m, u, hdrs, b) in [
        (
            Method::GET,
            format!("/r5/Patient/{pid}"),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/p-upsert".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/missing-p".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/p-upsert/_history/1".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/p-upsert/_history/3".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/p-upsert/_history/99".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/p-upsert/_history".into(),
            auth.as_slice(),
            None,
        ),
        (
            Method::GET,
            "/r5/Patient/missing-p/_history".into(),
            auth.as_slice(),
            None,
        ),
        (Method::GET, "/r5/_history".into(), auth.as_slice(), None),
        (
            Method::GET,
            "/r5/Patient?family=Lovelace".into(),
            auth.as_slice(),
            None,
        ),
        (Method::GET, file_url2.clone(), auth.as_slice(), None),
    ] {
        let (st, _, _) = call(&app, m, &u, hdrs, b).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "expected 503 for {u}");
    }
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", &auth_hdr),
            ("if-none-exist", "family=Lovelace"),
        ],
        Some(json!({"resourceType": "Patient", "name": [{"family": "Lovelace"}]}).to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    {
        let conn = rusqlite::Connection::open(&r5_db).expect("raw sqlite");
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .expect("busy timeout");
        conn.execute_batch("DROP TRIGGER block_access_log;")
            .expect("drop trigger");
    }

    // Delete the underlying export NDJSON file to cover the missing-file 404 path in `export::file`.
    let job_id2 = st_url2.rsplit('/').next().unwrap();
    let _ = std::fs::remove_file(export_dir.join(job_id2).join("Patient.ndjson"));
    let (st, _, _) = call(&app, Method::GET, &file_url2, &auth, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(&app, Method::DELETE, &st_url2, &auth, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // `$expand` with `includeDesignations=false` covers the no-designations path.
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!(
            "/r5/ValueSet/$expand?{}",
            q(&[
                ("url", "http://snomed.info/sct?fhir_vs"),
                ("includeDesignations", "false"),
            ])
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 17. Exercise `INCLUDE_CAP` (>1000) in `_revinclude` AND multi-page (>500) `$export`!
    {
        let pat_ref = format!("Patient/{pid}");
        let audit_rec = fhir_sqlite_store::Audit {
            actor: "bulk-seed".into(),
            actor_source: None,
            client: None,
            request_id: None,
            reason: None,
        };
        for i in 0..1002 {
            let doc = json!({
                "resourceType": "Observation",
                "id": format!("bulk-obs-{i:04}"),
                "status": "final",
                "code": {"text": "c"},
                "subject": {"reference": pat_ref}
            });
            store.put_audited(&doc, None, &audit_rec).await.unwrap();
        }
    }
    let (st, _, _) = call(
        &app,
        Method::GET,
        &format!("/r5/Patient?_id={pid}&_revinclude=Observation:subject"),
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Multi-page export (>500 Observations triggers page continuation in `run_export`).
    let (st, hdrs, _) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Observation",
        &async_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let big_status = hdrs
        .get(header::CONTENT_LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    for _ in 0..200 {
        let (st, _, _) = call(&app, Method::GET, &big_status, &auth, None).await;
        if st == StatusCode::OK {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let (st, _, _) = call(&app, Method::DELETE, &big_status, &auth, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // 18. F-174 (`SV2.3a`): Content negotiation (406), Content-Type enforcement (415), and _format.
    for hdrs in [
        [
            ("authorization", auth_hdr.as_str()),
            ("accept", "application/fhir+xml"),
        ],
        [
            ("authorization", auth_hdr.as_str()),
            ("accept", "text/html"),
        ],
        [
            ("authorization", auth_hdr.as_str()),
            ("accept", "application/fhir+json;q=0"),
        ],
        [("authorization", auth_hdr.as_str()), ("accept", "*/*;q=0")],
    ] {
        let (st, _, out_body) = call(&app, Method::GET, "/r5/metadata", &hdrs, None).await;
        assert_eq!(st, StatusCode::NOT_ACCEPTABLE, "headers: {hdrs:?}");
        assert_eq!(json_body(&out_body)["resourceType"], "OperationOutcome");
    }
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient?_format=xml",
        &[("authorization", auth_hdr.as_str()), ("accept", FHIR_JSON)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_ACCEPTABLE);
    // `_format=json` overrides `Accept: application/fhir+xml` and is stripped from search/history/cond-delete.
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient?_format=json",
        &[
            ("authorization", auth_hdr.as_str()),
            ("accept", "application/fhir+xml"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(
        &app,
        Method::GET,
        "/r5/Patient/p-upsert/_history?_format=application/fhir+json",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call(
        &app,
        Method::DELETE,
        "/r5/Patient?_format=json",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "_format alone is not criteria");

    // 415 on POST/PUT with missing or non-JSON Content-Type or non-UTF-8 charset.
    let mut no_ct_req = Request::builder()
        .method(Method::POST)
        .uri("/r5/Patient")
        .header("authorization", auth_hdr.as_str())
        .body(Body::from(r#"{"resourceType":"Patient"}"#))
        .expect("req");
    let no_ct_resp = app.clone().oneshot(no_ct_req).await.expect("oneshot");
    assert_eq!(no_ct_resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    no_ct_req = Request::builder()
        .method(Method::PUT)
        .uri("/r5/Patient/p-ct")
        .header("authorization", auth_hdr.as_str())
        .body(Body::from(r#"{"resourceType":"Patient","id":"p-ct"}"#))
        .expect("req");
    assert_eq!(
        app.clone()
            .oneshot(no_ct_req)
            .await
            .expect("oneshot")
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    for bad_ct in [
        "text/plain",
        "application/fhir+xml",
        "application/fhir+json; charset=iso-8859-1",
    ] {
        let (st, _, out_body) = call(
            &app,
            Method::POST,
            "/r5/Patient",
            &[
                ("authorization", auth_hdr.as_str()),
                ("content-type", bad_ct),
            ],
            Some(r#"{"resourceType":"Patient"}"#.to_string()),
        )
        .await;
        assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE, "bad_ct={bad_ct}");
        assert_eq!(json_body(&out_body)["resourceType"], "OperationOutcome");
    }
    let (st, _, _) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", auth_hdr.as_str()),
            ("content-type", "application/json; charset=utf-8"),
        ],
        Some(r#"{"resourceType":"Patient"}"#.to_string()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 19. Admin `/metrics` reflects all requests observed by `admin::record` middleware.
    let (st, _, metrics) = call(&admin, Method::GET, "/metrics", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(metrics.contains("fhir_axum_http_requests_total"));
    assert!(metrics.contains("fhir_axum_http_request_duration_seconds_count"));

    // Clean up and test `disclosure_fail_open(true)` at the very end (OnceLock).
    fhir_axum::controllers::fhir::set_disclosure_fail_open(true);
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Every history entry that carries a resource carries its version in it,
/// matching the entry's `etag` (`SV2.21`).
fn assert_versions_stamped(bundle: &Value) {
    for entry in bundle["entry"].as_array().unwrap() {
        if entry["resource"].is_null() {
            continue; // a deletion
        }
        let version = entry["resource"]["meta"]["versionId"].as_str();
        assert_eq!(
            Some(format!("W/\"{}\"", version.unwrap_or("?")).as_str()),
            entry["response"]["etag"].as_str(),
            "SV2.21: {entry}"
        );
    }
}
