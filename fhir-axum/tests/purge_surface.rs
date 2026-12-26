//! `M3.18`: end-to-end HTTP verification of `purge` across live reads,
//! `vread`, search, `_include`, instance/type/system `_history`, Bulk Data
//! `$export`, and disclosure logging (`PHI.md` Erasure boundary).

use std::sync::Arc;
use std::time::Duration;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::boot;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::Audit;
use pasetors::keys::Generate;
use serde_json::{json, Value};
use tower::ServiceExt;

const FHIR_JSON: &str = "application/fhir+json";
const MARKER: &str = "PurgedSecretName771";

fn sampled_map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources
        .retain(|name, _| name == "Patient" || name == "Observation");
    map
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

async fn run_export_and_poll(router: &Router, auth: &str) -> (String, Value) {
    let (st, hdrs, body) = call(
        router,
        Method::GET,
        "/r5/$export?_type=Patient",
        &[("authorization", auth), ("prefer", "respond-async")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "kickoff: {body}");
    let status_url = hdrs
        .get(header::CONTENT_LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("content-location")
        .to_string();
    for _ in 0..200 {
        let (st, _, body) = call(
            router,
            Method::GET,
            &status_url,
            &[("authorization", auth)],
            None,
        )
        .await;
        if st == StatusCode::OK {
            return (
                status_url,
                serde_json::from_str(&body).expect("manifest json"),
            );
        }
        assert_eq!(st, StatusCode::ACCEPTED, "unexpected poll response: {body}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("export {status_url} did not complete in time");
}

#[tokio::test]
async fn purge_removes_live_and_historical_phi_across_http_and_new_exports_while_leaving_documented_boundaries(
) {
    let root = std::env::temp_dir().join(format!("fhir-axum-purge-surface-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    let export_dir = root.join("exports");
    std::fs::create_dir_all(&assets).expect("assets dir");
    std::fs::create_dir_all(&export_dir).expect("export dir");

    let db = root.join("fhir.sqlite");
    let map = sampled_map();
    let schema_db = root.join(format!("fhir-{}.sqlite", map.schema));
    let init_store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open sqlite");
    init_store
        .init("purge-surface-test")
        .await
        .expect("init sqlite");
    drop(init_store);
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode relmap"),
    )
    .expect("write asset");

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let auth = mint_token(&kp, "dr-purge");

    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", db.to_str().expect("utf8 db"));
    std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().expect("utf8 assets"));
    std::env::set_var(
        "FHIR_AXUM_EXPORT_DIR",
        export_dir.to_str().expect("utf8 export_dir"),
    );
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
    std::env::remove_var("FHIR_AXUM_ADMIN_BIND");
    std::env::remove_var(fhir_axum::terminology::ENV_RF2);

    let (_ctx, app) = boot(Environment::Test).await.expect("boot app");

    let v1 = json!({
        "resourceType": "Patient",
        "id": "pat-purge",
        "gender": "female",
        "name": [{ "family": MARKER }]
    })
    .to_string();
    let v2 = json!({
        "resourceType": "Patient",
        "id": "pat-purge",
        "gender": "other",
        "name": [{ "family": MARKER }]
    })
    .to_string();
    let obs = json!({
        "resourceType": "Observation",
        "id": "obs-ref",
        "status": "final",
        "code": { "coding": [{ "system": "http://loinc.org", "code": "15074-8" }] },
        "subject": { "reference": "Patient/pat-purge" }
    })
    .to_string();

    let (st, _, b) = call(
        &app,
        Method::PUT,
        "/r5/Patient/pat-purge",
        &[("authorization", &auth), ("content-type", FHIR_JSON)],
        Some(v1),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "put v1: {b}");

    let (st, _, b) = call(
        &app,
        Method::PUT,
        "/r5/Patient/pat-purge",
        &[("authorization", &auth), ("content-type", FHIR_JSON)],
        Some(v2),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "put v2: {b}");

    let (st, _, b) = call(
        &app,
        Method::PUT,
        "/r5/Observation/obs-ref",
        &[("authorization", &auth), ("content-type", FHIR_JSON)],
        Some(obs),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "put obs: {b}");

    // Disclose pat-purge over HTTP before erasure so access log records exist.
    let (st, _, read_before) = call(
        &app,
        Method::GET,
        "/r5/Patient/pat-purge",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "read before purge: {read_before}");
    assert!(read_before.contains(MARKER));

    // Pre-purge Bulk Data export captures the snapshot on disk.
    let (pre_status_url, pre_manifest) = run_export_and_poll(&app, &auth).await;
    let pre_file_url = pre_manifest["output"][0]["url"]
        .as_str()
        .expect("pre export output url")
        .to_string();
    let (st, _, pre_ndjson) = call(
        &app,
        Method::GET,
        &pre_file_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(pre_ndjson.contains(MARKER));

    // Purge Patient/pat-purge through the store API (`M3.18`).
    let store = SqliteStore::open(&db, Arc::new(map))
        .await
        .expect("open store for purge");
    let report = store
        .purge(
            "Patient",
            "pat-purge",
            &Audit::principal("privacy-officer", "cli")
                .with_reason(Some("gdpr-art-17-erasure".to_string())),
        )
        .await
        .expect("purge");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 2);
    assert!(
        store.verify_audit().await.expect("verify_audit").is_empty(),
        "audit chain must remain valid with deliberate purge tombstone"
    );

    // 1. Live read -> 410 Gone, zero PHI.
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Patient/pat-purge",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::GONE, "read after purge: {body}");
    assert!(!body.contains(MARKER));

    // 2. Historical vread -> 404 on erased versions 1 and 2, 410 on tombstone version 3.
    for vid in [1, 2] {
        let (st, _, body) = call(
            &app,
            Method::GET,
            &format!("/r5/Patient/pat-purge/_history/{vid}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "vread {vid}: {body}");
        assert!(!body.contains(MARKER));
    }
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Patient/pat-purge/_history/3",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::GONE, "vread tombstone v3: {body}");
    assert!(!body.contains(MARKER));

    // 3. Direct search -> 0 matches.
    let (st, _, body) = call(
        &app,
        Method::GET,
        &format!("/r5/Patient?family={MARKER}&_total=accurate"),
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "search after purge: {body}");
    let search_bundle: Value = serde_json::from_str(&body).expect("search json");
    assert_eq!(search_bundle["total"], 0);
    assert!(search_bundle["entry"]
        .as_array()
        .expect("entry array")
        .is_empty());

    let (st, _, all_patients_body) = call(
        &app,
        Method::GET,
        "/r5/Patient",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "unfiltered Patient search: {all_patients_body}"
    );
    assert!(!all_patients_body.contains(MARKER));

    // 4. Referencing Observation + `_include=Observation:subject` keeps Observation
    //    (purge does not cascade references) and returns no Patient PHI.
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/Observation?subject=Patient/pat-purge&_include=Observation:subject",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "include search after purge: {body}");
    assert!(!body.contains(MARKER));
    let inc_bundle: Value = serde_json::from_str(&body).expect("include json");
    let entries = inc_bundle["entry"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "only Observation stays: {entries:?}");
    assert_eq!(entries[0]["resource"]["resourceType"], "Observation");
    assert_eq!(entries[0]["search"]["mode"], "match");

    // 5. Instance, type, and system `_history` show only tombstone v3 for pat-purge, with zero PHI.
    for path in [
        "/r5/Patient/pat-purge/_history",
        "/r5/Patient/_history",
        "/r5/_history",
    ] {
        let (st, _, body) = call(&app, Method::GET, path, &[("authorization", &auth)], None).await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
        assert!(!body.contains(MARKER), "{path} leaked purged PHI: {body}");
        let hist: Value = serde_json::from_str(&body).expect("history json");
        let pat_entries: Vec<&Value> = hist["entry"]
            .as_array()
            .expect("history entry array")
            .iter()
            .filter(|e| e["request"]["url"] == "Patient/pat-purge")
            .collect();
        assert_eq!(
            pat_entries.len(),
            1,
            "{path} must keep only tombstone: {pat_entries:?}"
        );
        assert_eq!(pat_entries[0]["request"]["method"], "DELETE");
        assert_eq!(pat_entries[0]["response"]["status"], "204");
        assert_eq!(pat_entries[0]["response"]["etag"], "W/\"3\"");
        assert!(pat_entries[0].get("resource").is_none());
    }

    // 6. Post-purge `$export` emits no Patient file; pre-purge export stays until deleted.
    let (_post_status_url, post_manifest) = run_export_and_poll(&app, &auth).await;
    assert!(
        post_manifest["output"]
            .as_array()
            .expect("output array")
            .is_empty(),
        "post-purge export must have empty output: {post_manifest}"
    );
    let (st, _, still_there) = call(
        &app,
        Method::GET,
        &pre_file_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "pre-purge export persists until DELETE");
    assert!(still_there.contains(MARKER));

    let (st, _, _) = call(
        &app,
        Method::DELETE,
        &pre_status_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let (st, _, _) = call(
        &app,
        Method::GET,
        &pre_file_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 7. Access-log rows naming `pat-purge` are intentionally preserved (`PHI.md`).
    let log = store
        .access_log_for("Patient", "pat-purge")
        .await
        .expect("access_log_for");
    assert!(
        !log.is_empty(),
        "disclosure rows naming pat-purge stay after purge"
    );

    // 8. Export misconfiguration (`max_jobs` / `ttl`) and background listing failures
    // fail cleanly with 500 without leaking configuration or store errors (`SV2.7`).
    std::env::set_var("FHIR_AXUM_EXPORT_MAX_JOBS", "bad");
    let (st, _, body) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &[("authorization", &auth), ("prefer", "respond-async")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.contains("bad"), "{body}");
    std::env::remove_var("FHIR_AXUM_EXPORT_MAX_JOBS");

    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "bad");
    let (st, _, body) = call(
        &app,
        Method::GET,
        &pre_file_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.contains("bad"), "{body}");
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");

    drop(store);
    let conn = rusqlite::Connection::open(&schema_db).expect("open attached schema db");
    conn.execute("DROP TABLE \"patient\"", [])
        .expect("drop patient table to trigger background export store error");
    drop(conn);
    let (st, hdrs, kick_err_body) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &[("authorization", &auth), ("prefer", "respond-async")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "kickoff: {kick_err_body}");
    let fail_status_url = hdrs
        .get(header::CONTENT_LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("content-location")
        .to_string();
    let mut final_status = None;
    for _ in 0..200 {
        let (st, _, body) = call(
            &app,
            Method::GET,
            &fail_status_url,
            &[("authorization", &auth)],
            None,
        )
        .await;
        if st == StatusCode::INTERNAL_SERVER_ERROR {
            final_status = Some(body);
            break;
        }
        assert_eq!(st, StatusCode::ACCEPTED, "unexpected poll: {body}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let fail_body = final_status.expect("failed background export must report 500");
    assert!(fail_body.contains("export failed"), "{fail_body}");
    assert!(!fail_body.contains("no such table"), "{fail_body}");

    let _ = std::fs::remove_dir_all(&root);
}
