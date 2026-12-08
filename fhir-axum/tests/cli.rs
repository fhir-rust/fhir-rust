//! CLI binary entry point (`src/bin/main.rs`), `app::run` subcommands, empty
//! schema-mount startup warning (`app.rs`), and unmounted `/ready` + invalid
//! `FHIR_AXUM_ADMIN_BIND` handling (`admin.rs`).

use std::process::Command;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use fhir_axum::app::boot;
use pasetors::keys::Generate;
use tower::ServiceExt;

#[test]
fn cli_check_succeeds_and_unsupported_or_health_subcommands_fail_loudly() {
    let bin = env!("CARGO_BIN_EXE_fhir_axum-cli");
    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let pub_hex = hex::encode(kp.public.as_bytes());

    let health = Command::new(bin)
        .args(["-e", "test", "health"])
        .output()
        .expect("run health");
    assert!(!health.status.success(), "health must exit non-zero");
    let health_err = String::from_utf8_lossy(&health.stderr);
    assert!(
        health_err.contains("FHIR_AXUM_ADMIN_BIND"),
        "expected admin bind message, got: {health_err}"
    );

    let task = Command::new(bin)
        .args(["-e", "test", "task"])
        .env(fhir_axum::auth::ENV_PUBLIC_KEY, &pub_hex)
        .output()
        .expect("run task");
    assert!(!task.status.success(), "task must exit non-zero");
    let task_err = String::from_utf8_lossy(&task.stderr);
    assert!(
        task_err.contains("this service has no tasks"),
        "expected task refusal, got: {task_err}"
    );

    let db = Command::new(bin)
        .args(["-e", "test", "db", "status"])
        .env(fhir_axum::auth::ENV_PUBLIC_KEY, &pub_hex)
        .output()
        .expect("run db status");
    assert!(!db.status.success(), "db must exit non-zero");
    let db_err = String::from_utf8_lossy(&db.stderr);
    assert!(
        db_err.contains("this service keeps its data in the FHIR stores"),
        "expected db refusal, got: {db_err}"
    );

    let check = Command::new(bin)
        .args(["-e", "test", "check"])
        .env(fhir_axum::auth::ENV_PUBLIC_KEY, &pub_hex)
        .output()
        .expect("run check");
    assert!(
        check.status.success(),
        "check failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}

#[tokio::test]
async fn empty_assets_boot_and_invalid_admin_bind_behave_as_specified() {
    std::env::set_var("FHIR_AXUM_ADMIN_BIND", "not-a-socket-addr");
    let err = fhir_axum::admin::spawn_if_configured()
        .await
        .expect_err("invalid admin bind must be rejected");
    assert!(
        err.contains("FHIR_AXUM_ADMIN_BIND is not a socket address"),
        "{err}"
    );
    std::env::remove_var("FHIR_AXUM_ADMIN_BIND");

    let root = std::env::temp_dir().join(format!("fhir-axum-cli-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("empty-assets");
    let export_dir = root.join("exports");
    std::fs::create_dir_all(&assets).expect("assets dir");
    std::fs::create_dir_all(&export_dir).expect("export dir");

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", root.join("fhir.sqlite").to_str().unwrap());
    std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().unwrap());
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", export_dir.to_str().unwrap());
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
    std::env::remove_var(fhir_axum::terminology::ENV_RF2);

    let (_ctx, _app) = boot(Environment::Test)
        .await
        .expect("empty assets directory still boots metadata-only server");

    let admin_router = fhir_axum::admin::router();
    let resp = admin_router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("oneshot /ready");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = to_bytes(resp.into_body(), 1024 * 64)
        .await
        .expect("read body");
    assert_eq!(String::from_utf8_lossy(&bytes), "no FHIR store mounted\n");

    let _ = std::fs::remove_dir_all(&root);
}
