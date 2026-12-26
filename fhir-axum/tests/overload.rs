//! Edge concurrency limit and load shedding (`SV4.2`).
//!
//! Exercises [`fhir_axum::app::shed_overload`], [`fhir_axum::app::InFlightGate`],
//! and [`fhir_axum::app::router_with_max_in_flight`] in-process via
//! `tower::ServiceExt::oneshot` so the suite runs deterministically in
//! offline/sandboxed environments without opening TCP sockets.

use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::Router;
use fhir_axum::app::{router_with_max_in_flight, shed_overload, InFlightGate};
use serde_json::Value;
use tokio::sync::Notify;
use tower::ServiceExt;

#[derive(Clone)]
struct HoldState {
    entered: Arc<AtomicUsize>,
    arrived: Arc<Notify>,
    release: Arc<Notify>,
}

#[tokio::test]
async fn load_shedding_returns_503_with_retry_after_and_releases_on_cancel() {
    let gate = InFlightGate::new(2);
    let state = HoldState {
        entered: Arc::new(AtomicUsize::new(0)),
        arrived: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    };

    let app = Router::new()
        .route(
            "/hold",
            get(|State(st): State<HoldState>| async move {
                st.entered.fetch_add(1, Ordering::SeqCst);
                st.arrived.notify_waiters();
                st.release.notified().await;
                StatusCode::OK
            }),
        )
        .route("/fast", get(|| async { StatusCode::OK }))
        .with_state(state.clone())
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            shed_overload,
        ));

    // Occupy all 2 permitted in-flight slots.
    let mut handles = Vec::new();
    for _ in 0..2 {
        let app_c = app.clone();
        handles.push(tokio::spawn(async move {
            app_c
                .oneshot(Request::builder().uri("/hold").body(Body::empty()).unwrap())
                .await
                .unwrap()
        }));
    }
    while state.entered.load(Ordering::SeqCst) < 2 {
        state.arrived.notified().await;
    }
    assert_eq!(gate.active(), 2);

    // A 3rd concurrent request is shed immediately with 503, Retry-After, and an OperationOutcome.
    let shed = app
        .clone()
        .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
        .await
        .expect("shed response");
    assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        shed.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        shed.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/fhir+json")
    );
    let bytes = to_bytes(shed.into_body(), 1024 * 1024).await.expect("body");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["resourceType"], "OperationOutcome");
    assert_eq!(body["issue"][0]["severity"], "error");
    assert_eq!(body["issue"][0]["code"], "throttled");

    // Cancelling one in-flight future drops its permit even before the handler finishes.
    let cancelled = handles.pop().expect("first handle");
    cancelled.abort();
    let _ = cancelled.await;
    assert_eq!(gate.active(), 1);

    let ok = app
        .clone()
        .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
        .await
        .expect("ok response");
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(gate.active(), 1);

    // Release the remaining held request and confirm the counter drains to zero.
    state.release.notify_waiters();
    for h in handles {
        let res = h.await.expect("join");
        assert_eq!(res.status(), StatusCode::OK);
    }
    assert_eq!(gate.active(), 0);
}

#[tokio::test]
async fn clinical_router_enforces_positive_in_flight_limit() {
    use pasetors::claims::Claims;
    use pasetors::keys::Generate;

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut claims = Claims::new().expect("claims");
    claims.subject("dr-who").expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &kp.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");
    let scratch = std::env::temp_dir().join(format!("fhir-axum-overload-{}", std::process::id()));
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
    store.init("overload-test").await.expect("init");
    drop(store);

    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", &db);
    std::env::set_var("FHIR_AXUM_ASSETS", &assets);
    std::env::set_var("FHIR_AXUM_EXPORT_DIR", scratch.join("exports"));

    let (ctx, _) = fhir_axum::app::boot(Environment::Test).await.expect("boot");
    assert!(router_with_max_in_flight(&ctx, 0).is_err());

    let bounded = router_with_max_in_flight(&ctx, 1).expect("limit 1 router");
    let res = bounded
        .oneshot(
            Request::builder()
                .uri("/r5/metadata")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("metadata response");
    assert_eq!(res.status(), StatusCode::OK);
}
