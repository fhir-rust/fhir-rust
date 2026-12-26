//! `SV2.15a`: an export whose process restarts before expiry leaves orphaned
//! PHI on disk; the fresh process removes every UUID export directory at boot
//! (and nothing else) and returns 404 for both status and file URLs.
//!
//! Spawns two real child processes from this same test binary so each boot runs
//! with a fresh process-wide store registry and in-memory export job map, while
//! driving `app::boot` + `Router::oneshot` in-process (zero TCP sockets).

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use fhir_axum::app::boot;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::keys::Generate;
use serde_json::{json, Value};
use tower::ServiceExt;

const FHIR_JSON: &str = "application/fhir+json";
const MARKER: &str = "RestartOrphanPhiMarker991";

fn sampled_patient_map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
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

async fn run_child_before() {
    let auth = std::env::var("FHIR_AXUM_TEST_TOKEN").expect("FHIR_AXUM_TEST_TOKEN");
    let export_dir =
        std::path::PathBuf::from(std::env::var("FHIR_AXUM_EXPORT_DIR").expect("EXPORT_DIR"));

    let (_ctx, app) = boot(Environment::Test).await.expect("boot child 1");

    let patient = json!({
        "resourceType": "Patient",
        "id": "pat-restart",
        "name": [{ "family": MARKER }]
    })
    .to_string();
    let (st, _, put_body) = call(
        &app,
        Method::PUT,
        "/r5/Patient/pat-restart",
        &[
            ("authorization", &auth),
            ("content-type", FHIR_JSON),
            ("accept", FHIR_JSON),
        ],
        Some(patient),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "seed Patient: {put_body}");

    let (st, hdrs, kick_body) = call(
        &app,
        Method::GET,
        "/r5/$export?_type=Patient",
        &[("authorization", &auth), ("prefer", "respond-async")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "kickoff: {kick_body}");
    let status_url = hdrs
        .get(header::CONTENT_LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("content-location header")
        .to_string();
    let job_id = status_url
        .rsplit('/')
        .next()
        .expect("job id segment")
        .to_string();

    let mut manifest: Option<Value> = None;
    for _ in 0..200 {
        let (st, _, body) = call(
            &app,
            Method::GET,
            &status_url,
            &[("authorization", &auth)],
            None,
        )
        .await;
        if st == StatusCode::OK {
            manifest = Some(serde_json::from_str(&body).expect("manifest json"));
            break;
        }
        assert_eq!(st, StatusCode::ACCEPTED, "unexpected poll body: {body}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let manifest = manifest.expect("export completes within timeout");
    let file_url = manifest["output"][0]["url"]
        .as_str()
        .expect("output[0].url")
        .to_string();

    let (st, _, ndjson) = call(
        &app,
        Method::GET,
        &file_url,
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "fetch export file: {ndjson}");
    assert!(ndjson.contains(MARKER), "ndjson missing marker: {ndjson}");

    // Plant non-UUID sibling directory and plain file that boot must preserve.
    let keep_dir = export_dir.join("keep-operator-notes");
    std::fs::create_dir_all(&keep_dir).expect("keep dir");
    std::fs::write(keep_dir.join("readme.txt"), b"operator note\n").expect("keep note");
    std::fs::write(export_dir.join("keep.txt"), b"keep me\n").expect("keep file");

    let ndjson_path = export_dir.join(&job_id).join("Patient.ndjson");
    let on_disk = std::fs::read_to_string(&ndjson_path).expect("exported ndjson on disk");
    assert!(on_disk.contains(MARKER), "disk ndjson missing marker");

    println!("JOB_ID={job_id}");
    println!("STATUS_URL={status_url}");
    println!("FILE_URL={file_url}");
}

async fn run_child_after() {
    let auth = std::env::var("FHIR_AXUM_TEST_TOKEN").expect("FHIR_AXUM_TEST_TOKEN");
    let export_dir =
        std::path::PathBuf::from(std::env::var("FHIR_AXUM_EXPORT_DIR").expect("EXPORT_DIR"));
    let job_id = std::env::var("FHIR_AXUM_ORPHAN_JOB_ID").expect("ORPHAN_JOB_ID");
    let status_url = std::env::var("FHIR_AXUM_ORPHAN_STATUS_URL").expect("ORPHAN_STATUS_URL");
    let file_url = std::env::var("FHIR_AXUM_ORPHAN_FILE_URL").expect("ORPHAN_FILE_URL");

    let (_ctx, app) = boot(Environment::Test).await.expect("boot child 2");

    assert!(
        !export_dir.join(&job_id).exists(),
        "restart must remove orphaned UUID directory {job_id}"
    );
    assert!(
        export_dir.join("keep-operator-notes/readme.txt").exists(),
        "restart must not remove non-UUID directory"
    );
    assert!(
        export_dir.join("keep.txt").exists(),
        "restart must not remove non-UUID plain file"
    );

    for (label, url) in [("status", &status_url), ("file", &file_url)] {
        let (st, _, body) = call(&app, Method::GET, url, &[("authorization", &auth)], None).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{label} after restart: {body}");
        assert!(
            !body.contains(MARKER),
            "{label} response leaked PHI after restart: {body}"
        );
        let parsed: Value = serde_json::from_str(&body).expect("OperationOutcome json");
        assert_eq!(
            parsed["resourceType"], "OperationOutcome",
            "{label}: {body}"
        );
    }
}

fn spawn_phase(
    phase: &str,
    db: &Path,
    assets: &Path,
    export_dir: &Path,
    pub_hex: &str,
    auth: &str,
    extra: &[(&str, &str)],
) -> String {
    let exe = std::env::current_exe().expect("current test binary");
    let mut cmd = Command::new(exe);
    cmd.args([
        "--exact",
        "an_export_orphaned_by_a_process_restart_is_deleted_and_unreachable",
        "--nocapture",
    ])
    .env("FHIR_AXUM_EXPORT_RESTART_PHASE", phase)
    .env("FHIR_AXUM_BACKEND", "sqlite")
    .env("FHIR_AXUM_DB", db)
    .env("FHIR_AXUM_ASSETS", assets)
    .env("FHIR_AXUM_EXPORT_DIR", export_dir)
    .env("FHIR_AXUM_EXPORT_TTL_SECS", "3600")
    .env(fhir_axum::auth::ENV_PUBLIC_KEY, pub_hex)
    .env("FHIR_AXUM_TEST_TOKEN", auth)
    .env_remove("FHIR_AXUM_ADMIN_BIND")
    .env_remove("FHIR_AXUM_SNOMED_RF2")
    .env_remove("FHIR_AXUM_DISCLOSURE_FAIL_OPEN");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("spawn child phase");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "phase {phase} failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    stdout
}

fn extract_line(stdout: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    stdout
        .lines()
        .find_map(|line| {
            line.strip_prefix(&prefix).or_else(|| {
                line.rsplit_once(" ... ")
                    .and_then(|(_, rest)| rest.strip_prefix(&prefix))
            })
        })
        .unwrap_or_else(|| panic!("missing {key}= in child stdout:\n{stdout}"))
        .trim()
        .to_string()
}

#[tokio::test]
async fn an_export_orphaned_by_a_process_restart_is_deleted_and_unreachable() {
    match std::env::var("FHIR_AXUM_EXPORT_RESTART_PHASE")
        .ok()
        .as_deref()
    {
        Some("before") => {
            run_child_before().await;
            return;
        }
        Some("after") => {
            run_child_after().await;
            return;
        }
        Some(other) => panic!("unknown FHIR_AXUM_EXPORT_RESTART_PHASE={other:?}"),
        None => {}
    }

    let root =
        std::env::temp_dir().join(format!("fhir-axum-export-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    let export_dir = root.join("exports");
    std::fs::create_dir_all(&assets).expect("assets dir");
    std::fs::create_dir_all(&export_dir).expect("export dir");

    let db = root.join("fhir.sqlite");
    let map = sampled_patient_map();
    let store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open sqlite");
    store
        .init("export-restart-test")
        .await
        .expect("init sqlite");
    drop(store);
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode relmap"),
    )
    .expect("write relmap asset");

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let pub_hex = hex::encode(kp.public.as_bytes());
    let auth = mint_token(&kp, "dr-restart");

    let before_out = spawn_phase("before", &db, &assets, &export_dir, &pub_hex, &auth, &[]);
    let job_id = extract_line(&before_out, "JOB_ID");
    let status_url = extract_line(&before_out, "STATUS_URL");
    let file_url = extract_line(&before_out, "FILE_URL");

    // Verify the exported PHI NDJSON still sits on disk AFTER Child 1 exited
    // and BEFORE Child 2 boots.
    let orphaned_file = export_dir.join(&job_id).join("Patient.ndjson");
    let on_disk = std::fs::read_to_string(&orphaned_file)
        .expect("orphaned Patient.ndjson must survive process 1 exit before restart");
    assert!(on_disk.contains(MARKER));
    assert!(export_dir.join("keep-operator-notes/readme.txt").exists());
    assert!(export_dir.join("keep.txt").exists());

    let _after_out = spawn_phase(
        "after",
        &db,
        &assets,
        &export_dir,
        &pub_hex,
        &auth,
        &[
            ("FHIR_AXUM_ORPHAN_JOB_ID", &job_id),
            ("FHIR_AXUM_ORPHAN_STATUS_URL", &status_url),
            ("FHIR_AXUM_ORPHAN_FILE_URL", &file_url),
        ],
    );

    let _ = std::fs::remove_dir_all(&root);
}
