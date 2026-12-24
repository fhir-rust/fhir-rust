//! The postgres backend, end to end: boot with `FHIR_AXUM_BACKEND=postgresql`
//! and run a CRUD round-trip plus search through HTTP against a live
//! PostgreSQL — the multi-port wiring's proof that `AnyStore` serves the same
//! surface over a second engine.
//!
//! A separate test **binary**, deliberately: the store is a process-global
//! `OnceLock` and the backend is chosen at boot, so a postgres-backed process
//! cannot share a process with the sqlite-backed suite.
//!
//! Needs a live server (`fhir-postgresql/scripts/db.sh up`). The test is
//! `#[ignore]`d, so plain `cargo test` reports it as ignored rather than
//! silently passing; run it with
//! `cargo test --locked --test pg_backend -- --ignored --nocapture`, which
//! fails if no database is reachable. CI does exactly that. Connection details follow the
//! `PG*` environment (`PGHOST`/`PGPORT`/`PGUSER`/`PGPASSWORD`/`PGSSLMODE`),
//! same as the store's own live suite.

use std::sync::OnceLock;

use axa::{AppContext, Environment};
use axum_test::TestServer;

const FHIR_JSON: &str = "application/fhir+json";

fn issuer() -> &'static pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4> {
    use pasetors::keys::Generate;
    static KP: OnceLock<pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4>> =
        OnceLock::new();
    KP.get_or_init(|| {
        pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
            .expect("generate test keypair")
    })
}

fn bearer(subject: &str) -> String {
    use pasetors::claims::Claims;
    let mut claims = Claims::new().expect("claims");
    claims.subject(subject).expect("subject");
    let token =
        pasetors::public::sign(&issuer().secret, &claims, None, None).expect("sign test token");
    format!("Bearer {token}")
}

#[tokio::test]
#[ignore = "needs a live PostgreSQL (PG* env); run with --ignored"]
async fn crud_and_search_round_trip_on_the_postgres_backend() {
    // Install a small R5 schema through the library, the way an operator
    // would — this service deliberately does not own installation.
    let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-postgresql/crates/fhir-postgresql-map/assets");
    let bytes = std::fs::read(assets.join("fhir-postgresql-relmap-r5.json.gz"))
        .expect("relmap asset; run from a checkout with fhir-postgresql beside it");
    let mut map =
        fhir_postgresql_map::model::RelMap::from_gz_bytes(&bytes).expect("relmap decodes");
    map.resources
        .retain(|k, _| k == "Patient" || k == "Practitioner");
    // The server mounts only the map the schema was installed from, so the
    // sampled map is what it must be given.
    let sampled = std::env::temp_dir().join(format!("fhir-axum-pg-{}", std::process::id()));
    std::fs::create_dir_all(&sampled).expect("assets dir");
    std::fs::write(
        sampled.join("fhir-postgresql-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("write asset");
    let assets = sampled;
    let cfg = fhir_postgresql_store::pg_config(None).expect("pg config from PG* env");
    let store = fhir_postgresql_store::Store::connect(cfg.clone(), std::sync::Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("loco-pg-test").await.expect("install schema");
    drop(store);

    // Boot the app on the postgres backend, with the sampled map, through a line
    // that the end of this test cuts.
    let server = format!(
        "{}:{}",
        std::env::var("PGHOST").unwrap_or_else(|_| "127.0.0.1".into()),
        std::env::var("PGPORT").unwrap_or_else(|_| "5432".into()),
    );
    let (port, connected) = relay(server).await;
    let dsn = format!(
        "host=127.0.0.1 port={port} user={} password={} dbname={}",
        std::env::var("PGUSER").unwrap_or_else(|_| "fhir".into()),
        std::env::var("PGPASSWORD").unwrap_or_else(|_| "fhir".into()),
        std::env::var("PGDATABASE").unwrap_or_else(|_| "fhir".into()),
    );
    unsafe {
        std::env::set_var(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(issuer().public.as_bytes()),
        );
        std::env::set_var("FHIR_AXUM_BACKEND", "postgresql");
        std::env::set_var("FHIR_AXUM_PG_DSN", &dsn);
        std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().expect("utf-8"));
        std::env::set_var("FHIR_AXUM_EXPORT_DIR", assets.join("exports"));
    }

    request(|request, _ctx| async move {
        // Create, read, update, history, delete — the store's distinctions
        // preserved over HTTP, exactly as on sqlite.
        let res = request
            .put("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .text(r#"{"resourceType":"Patient","id":"pg-1","name":[{"family":"Postgres"}]}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "create: {}", res.text());

        let res = request
            .get("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["name"][0]["family"], "Postgres");

        let res = request
            .get("/r5/Patient?family=Postgres&_total=accurate")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["total"], 1, "{body}");
        assert_eq!(body["entry"][0]["search"]["mode"], "match");

        // Type-level history on the second backend (SV2.17 over pg's
        // history_page).
        let res = request
            .get("/r5/Patient/_history")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["type"], "history");
        assert!(body["entry"].as_array().is_some_and(|e| !e.is_empty()));

        // Conditional delete on the second backend (SV2.19 over pg's
        // conditional_delete_audited) — a separate resource from pg-1, so
        // the instance-level delete below is unaffected.
        let res = request
            .put("/r5/Patient/pg-2")
            .add_header("authorization", &bearer("dr-pg"))
            .text(r#"{"resourceType":"Patient","id":"pg-2","name":[{"family":"ToDelete"}]}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "create: {}", res.text());
        let res = request
            .delete("/r5/Patient?family=ToDelete")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(
            res.status_code(),
            204,
            "conditional delete on the second backend: {}",
            res.text()
        );
        let res = request
            .get("/r5/Patient/pg-2")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 410, "the match must actually be gone");
        // No match is idempotent here too, not an error.
        let res = request
            .delete("/r5/Patient?family=ToDelete")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 204);

        // `SV2.5a` on the second backend: a stale version deletes nothing.
        let res = request
            .delete("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .add_header("if-match", "W/\"99\"")
            .await;
        assert_eq!(res.status_code(), 412, "stale If-Match: {}", res.text());
        let res = request
            .get("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 200);

        let res = request
            .delete("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .add_header("if-match", "W/\"1\"")
            .await;
        assert_eq!(res.status_code(), 204, "{}", res.text());
        // The backends differ on an already-deleted id with version 0
        // (`SV2.5a`): PostgreSQL accepts it, SQLite answers 412.
        for (tag, want) in [("W/\"1\"", 412), ("W/\"2\"", 412), ("W/\"0\"", 204)] {
            let res = request
                .delete("/r5/Patient/pg-1")
                .add_header("authorization", &bearer("dr-pg"))
                .add_header("if-match", tag)
                .await;
            assert_eq!(res.status_code(), want, "deleted, {tag}");
        }
        // The unconditional delete the store offers beside those above: once.
        let store = fhir_axum::store::versions()
            .and_then(|v| v.get("r5"))
            .expect("mounted");
        let audit = fhir_postgresql_store::Audit::default();
        let kept = serde_json::json!({"resourceType": "Patient", "id": "pg-3"});
        store.put_audited(&kept, None, &audit).await.expect("put");
        for deleted in [true, false] {
            let done = store.delete_audited("Patient", "pg-3", &audit).await;
            assert_eq!(done.expect("delete"), deleted);
        }
        // Deleted answers 410, never-existed 404 — the distinction is the
        // store's; the second backend must preserve it too.
        let res = request
            .get("/r5/Patient/pg-1")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 410);
        let res = request
            .get("/r5/Patient/never-was")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 404);

        // The database goes away and comes back. A load balancer is told
        // (SV4.3), a client is asked to retry (SV2.4), and nothing needs a restart.
        let admin = TestServer::new(fhir_axum::admin::router());
        assert_eq!(admin.get("/ready").await.status_code(), 200);
        connected.send(false).expect("relay");
        let res = admin.get("/ready").await;
        assert_eq!(res.status_code(), 503);
        assert_eq!(res.text(), "FHIR store unreachable\n");
        assert_eq!(admin.get("/health").await.status_code(), 200);
        let res = request
            .get("/r5/Patient/pg-2")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 503, "{}", res.text());
        assert!(res.maybe_header("retry-after").is_some());
        connected.send(true).expect("relay");
        assert_eq!(admin.get("/ready").await.status_code(), 200);
        let res = request
            .get("/r5/Patient/pg-2")
            .add_header("authorization", &bearer("dr-pg"))
            .await;
        assert_eq!(res.status_code(), 410);
    })
    .await;
}

/// A port that passes everything on to `server` while the switch is on. Off, it
/// drops every connection and takes no new one.
async fn relay(server: String) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (switch, on) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (server, mut on) = (server.clone(), on.clone());
            tokio::spawn(async move {
                if !*on.borrow() {
                    return;
                }
                let mut database = tokio::net::TcpStream::connect(server)
                    .await
                    .expect("database");
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut database) => {}
                    _ = on.wait_for(|on| !on) => {}
                }
            });
        }
    });
    (port, switch)
}

/// Boot the app as `start` does and hand the test a server over its router.
async fn request<F, Fut>(test: F)
where
    F: FnOnce(TestServer, AppContext) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (ctx, router) = fhir_axum::app::boot(Environment::Test).await.expect("boot");
    test(TestServer::new(router), ctx).await;
}
