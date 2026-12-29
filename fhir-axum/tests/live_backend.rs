//! One served backend, end to end: boot with `FHIR_AXUM_BACKEND` set to an
//! engine and run a CRUD round-trip plus search through HTTP against a live
//! server of it — the proof that `AnyStore` serves the same surface over every
//! engine (`SV1.10`).
//!
//! A separate test **binary**, deliberately: the store is a process-global
//! `OnceLock` and the backend is chosen at boot, so this process cannot be
//! shared with the sqlite-backed suite, nor by two engines.
//!
//! `FHIR_AXUM_TEST_BACKEND` names the engine; `postgresql` when unset. Needs a
//! live server (`fhir-<engine>/scripts/db.sh up`) and the settings of that
//! port's own live suite, which that command prints. The test is `#[ignore]`d, so
//! plain `cargo test` reports it as ignored rather than silently passing; run it
//! with `cargo test --locked --test live_backend -- --ignored --nocapture`, which
//! fails if no database is reachable. CI does exactly that for each engine. It
//! drops and recreates the `r5` schema.

#[path = "requests/backend_contract.rs"]
mod backend_contract;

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
    let token = pasetors::version4::PublicToken::sign(
        &issuer().secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign test token");
    format!("Bearer {token}")
}

fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

/// Where the engine listens, and the settings that make the service use it
/// through a port of this machine.
struct Live {
    server: String,
    settings: Box<dyn Fn(u16) -> Vec<(&'static str, String)>>,
}

/// Install a small R5 schema through the library, the way an operator would —
/// this service deliberately does not own installation — and leave its map in
/// `$assets`: the server mounts only the map the schema was installed from.
macro_rules! install {
    ($engine:literal, $map:ident, $schema:literal, $assets:expr, |$given:ident| $connect:expr) => {{
        let mut map = $map::model::RelMap::bundled("r5").expect("relmap");
        map.resources.retain(|k, _| {
            matches!(
                k.as_str(),
                "Patient"
                    | "Practitioner"
                    | "Group"
                    | "Observation"
                    | "RiskAssessment"
                    | "Appointment"
            )
        });
        let name = concat!("fhir-", $engine, "-relmap-r5.json.gz");
        std::fs::write($assets.join(name), map.to_gz_bytes().expect("encode")).expect("asset");
        map.schema = $schema.to_string();
        let $given = std::sync::Arc::new(map);
        let store = $connect.await.expect("connect");
        store.drop_schema().await.expect("drop");
        store.init("axum-live-test").await.expect("install schema");
    }};
}

async fn install(engine: &str, assets: &std::path::Path) -> Live {
    match engine {
        "postgresql" => {
            let cfg = fhir_postgresql_store::pg_config(None).expect("pg config from PG* env");
            install!("postgresql", fhir_postgresql_map, "r5", assets, |map| {
                fhir_postgresql_store::Store::connect(cfg, map)
            });
            let or = |name, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
            Live {
                server: format!("{}:{}", or("PGHOST", "127.0.0.1"), or("PGPORT", "5432")),
                settings: Box::new(move |port| {
                    let dsn = format!(
                        "host=127.0.0.1 port={port} user={} password={} dbname={}",
                        or("PGUSER", "fhir"),
                        or("PGPASSWORD", "fhir"),
                        or("PGDATABASE", "fhir"),
                    );
                    vec![("FHIR_AXUM_PG_DSN", dsn)]
                }),
            }
        }
        "mysql" => {
            let dsn = setting("FHIR_MYSQL_TEST_DSN");
            install!("mysql", fhir_mysql_map, "r5", assets, |map| {
                fhir_mysql_store::mysql::MySqlStore::connect(&dsn, map)
            });
            by_url("FHIR_AXUM_MYSQL_DSN", dsn)
        }
        "mariadb" => {
            let dsn = setting("FHIR_MARIADB_TEST_DSN");
            install!("mariadb", fhir_mariadb_map, "r5", assets, |map| {
                fhir_mariadb_store::mariadb::MariaDbStore::connect(&dsn, map)
            });
            by_url("FHIR_AXUM_MARIADB_DSN", dsn)
        }
        "mssql" => {
            let dsn = setting("FHIR_MSSQL_TEST_DSN");
            install!("mssql", fhir_mssql_map, "r5", assets, |map| {
                fhir_mssql_store::mssql::MsSqlStore::connect(&dsn, map)
            });
            let from = dsn.find("tcp:").expect("server=tcp:host,port") + 4;
            let to = from + dsn[from..].find(';').expect("more than a server");
            Live {
                server: dsn[from..to].replace(',', ":"),
                settings: Box::new(move |port| {
                    let dsn = format!("{}127.0.0.1,{port}{}", &dsn[..from], &dsn[to..]);
                    vec![("FHIR_AXUM_MSSQL_DSN", dsn)]
                }),
            }
        }
        "oracle" => {
            let password = setting("FHIR_ORACLE_TEST_PASSWORD");
            let connect = setting("FHIR_ORACLE_TEST_CONNECT");
            install!("oracle", fhir_oracle_map, "R5", assets, |map| {
                fhir_oracle_store::oracle::OracleStore::connect("R5", &password, &connect, map)
            });
            let (server, service) = connect.split_once('/').expect("host:port/service");
            let service = service.to_string();
            Live {
                server: server.to_string(),
                settings: Box::new(move |port| {
                    vec![
                        (
                            "FHIR_AXUM_ORACLE_CONNECT",
                            format!("127.0.0.1:{port}/{service}"),
                        ),
                        ("FHIR_AXUM_ORACLE_R5_PASSWORD", password.clone()),
                    ]
                }),
            }
        }
        other => panic!("no live test for {other}"),
    }
}

/// `mysql://user:password@host:port/`.
fn by_url(name: &'static str, dsn: String) -> Live {
    let from = dsn.find('@').expect("user@host") + 1;
    let to = dsn[from..].find('/').map_or(dsn.len(), |n| from + n);
    Live {
        server: dsn[from..to].to_string(),
        settings: Box::new(move |port| {
            vec![(
                name,
                format!("{}127.0.0.1:{port}{}", &dsn[..from], &dsn[to..]),
            )]
        }),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a live server (FHIR_AXUM_TEST_BACKEND); run with --ignored"]
async fn crud_and_search_round_trip_on_a_live_backend() {
    let engine = std::env::var("FHIR_AXUM_TEST_BACKEND").unwrap_or_else(|_| "postgresql".into());
    let assets = std::env::temp_dir().join(format!("fhir-axum-live-{}", std::process::id()));
    std::fs::create_dir_all(&assets).expect("assets dir");
    let live = install(&engine, &assets).await;

    // Boot the app through a line that the end of this test cuts.
    let (port, link) = relay(live.server).await;
    unsafe {
        std::env::set_var(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(issuer().public.as_bytes()),
        );
        std::env::set_var("FHIR_AXUM_BACKEND", &engine);
        let prefix = format!("FHIR_{}_CHAIN_KEY", engine.to_uppercase());
        std::env::set_var(&prefix, "11".repeat(32));
        std::env::set_var(format!("{prefix}_ID"), "live");
        for (name, value) in (live.settings)(port) {
            std::env::set_var(name, value);
        }
        std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().expect("utf-8"));
        std::env::set_var("FHIR_AXUM_EXPORT_DIR", assets.join("exports"));
    }

    request(|request, _ctx| async move {
        // Create, read, update, history, delete — the store's distinctions
        // preserved over HTTP, exactly as on sqlite.
        let res = request
            .put("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .text(r#"{"resourceType":"Patient","id":"live-1","name":[{"family":"Backend"}]}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "create: {}", res.text());

        let res = request
            .get("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["name"][0]["family"], "Backend");

        let res = request
            .get("/r5/Patient?family=Backend&_total=accurate")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["total"], 1, "{body}");
        assert_eq!(body["entry"][0]["search"]["mode"], "match");

        // Type-level history on this backend (SV2.17 over its
        // history_page).
        let res = request
            .get("/r5/Patient/_history")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body: serde_json::Value = serde_json::from_str(&res.text()).expect("json");
        assert_eq!(body["type"], "history");
        assert!(body["entry"].as_array().is_some_and(|e| !e.is_empty()));

        // Conditional delete on this backend (SV2.19 over its
        // conditional_delete_audited) — a separate resource from live-1, so
        // the instance-level delete below is unaffected.
        let res = request
            .put("/r5/Patient/live-2")
            .add_header("authorization", &bearer("dr-live"))
            .text(r#"{"resourceType":"Patient","id":"live-2","name":[{"family":"ToDelete"}]}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "create: {}", res.text());
        let res = request
            .delete("/r5/Patient?family=ToDelete")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(
            res.status_code(),
            204,
            "conditional delete on this backend: {}",
            res.text()
        );
        let res = request
            .get("/r5/Patient/live-2")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 410, "the match must actually be gone");
        // No match is idempotent here too, not an error.
        let res = request
            .delete("/r5/Patient?family=ToDelete")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 204);

        // `SV2.5a` on this backend: a stale version deletes nothing.
        let res = request
            .delete("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .add_header("if-match", "W/\"99\"")
            .await;
        assert_eq!(res.status_code(), 412, "stale If-Match: {}", res.text());
        let res = request
            .get("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 200);

        let res = request
            .delete("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .add_header("if-match", "W/\"1\"")
            .await;
        assert_eq!(res.status_code(), 204, "{}", res.text());
        // All six backends accept version zero on a deleted id (SV2.5a).
        for (tag, want) in [("W/\"1\"", 412), ("W/\"2\"", 412), ("W/\"0\"", 204)] {
            let res = request
                .delete("/r5/Patient/live-1")
                .add_header("authorization", &bearer("dr-live"))
                .add_header("if-match", tag)
                .await;
            assert_eq!(res.status_code(), want, "deleted, {tag}");
        }
        // The unconditional delete the store offers beside those above: once.
        let store = fhir_axum::store::versions()
            .and_then(|v| v.get("r5"))
            .expect("mounted");
        assert_eq!(store.chain_key_id().as_deref(), Some("live"));
        let audit = fhir_sqlite_store::Audit::default();
        let kept = serde_json::json!({"resourceType": "Patient", "id": "live-3"});
        store.put_audited(&kept, None, &audit).await.expect("put");
        for deleted in [true, false] {
            let done = store.delete_audited("Patient", "live-3", &audit).await;
            assert_eq!(done.expect("delete"), deleted);
        }
        // Deleted answers 410, never-existed 404 — the distinction is the
        // store's; every backend must preserve it too.
        let res = request
            .get("/r5/Patient/live-1")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 410);
        let res = request
            .get("/r5/Patient/never-was")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 404);

        let auth = bearer("dr-live");
        backend_contract::history_and_reconstruction(&request, &auth).await;
        backend_contract::references_and_modifiers(&request, &auth).await;
        backend_contract::numeric_precision(&request, &auth).await;
        backend_contract::requested_period(&request, &auth).await;

        // The database goes away and comes back. A load balancer is told
        // (SV4.3), a client is asked to retry (SV2.4), and nothing needs a restart.
        let admin = TestServer::new(fhir_axum::admin::router());
        eprintln!("{engine}: checking readiness before disconnect");
        assert_eq!(admin.get("/ready").await.status_code(), 200);
        link.set_online(false).await;
        eprintln!("{engine}: checking readiness during outage");
        let asked = std::time::Instant::now();
        let res = admin.get("/ready").await;
        assert_eq!(res.status_code(), 503);
        // Before the request timeout, which would answer 408/504 instead (SV4.2).
        assert!(asked.elapsed().as_secs() < 25, "{:?}", asked.elapsed());
        assert_eq!(res.text(), "FHIR store unreachable\n");
        assert_eq!(admin.get("/health").await.status_code(), 200);
        let res = request
            .get("/r5/Patient/live-2")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 503, "{}", res.text());
        assert!(res.maybe_header("retry-after").is_some());
        link.set_online(true).await;
        eprintln!("{engine}: checking readiness after reconnect");
        assert_eq!(admin.get("/ready").await.status_code(), 200);
        let res = request
            .get("/r5/Patient/live-2")
            .add_header("authorization", &bearer("dr-live"))
            .await;
        assert_eq!(res.status_code(), 410);
    })
    .await;
}

/// A port that passes traffic through to the database while online. During
/// an outage it drops existing connections and refuses new ones.
struct Relay(tokio::sync::mpsc::Sender<(bool, tokio::sync::oneshot::Sender<()>)>);

impl Relay {
    // Readiness immediately follows each transition. Waiting for the switch
    // alone races the tasks still forwarding on pooled connections (F-237).
    async fn set_online(&self, online: bool) {
        let (ack, done) = tokio::sync::oneshot::channel();
        self.0.send((online, ack)).await.expect("relay");
        done.await.expect("relay switched");
    }
}

async fn relay(server: String) -> (u16, Relay) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (switch, mut commands) = tokio::sync::mpsc::channel(1);
    let link = Relay(switch);
    tokio::spawn(async move {
        let mut online = true;
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let Some((enabled, ack)) = command else { break };
                    online = enabled;
                    if !online {
                        connections.shutdown().await;
                    }
                    let _ = ack.send(());
                }
                accepted = listener.accept() => {
                    let (mut client, _) = accepted.expect("relay accept");
                    if !online {
                        continue;
                    }
                    let server = server.clone();
                    connections.spawn(async move {
                        let mut database = tokio::net::TcpStream::connect(server)
                            .await
                            .expect("database");
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut database).await;
                    });
                }
                Some(done) = connections.join_next() => done.expect("relay connection"),
            }
        }
    });
    (port, link)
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
