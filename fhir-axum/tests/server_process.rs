//! The server as an operator runs it: the real program, its two listeners, its
//! log, and how it stops. The other suites drive the router in their own process.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::keys::Generate as _;

const WAIT: Duration = Duration::from_secs(120);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fhir-axum-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("assets")).expect("scratch");
    dir
}

/// `start` in production, with nothing taken from this process's environment.
fn start(dir: &Path) -> Command {
    let key = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let mut command = Command::new(env!("CARGO_BIN_EXE_fhir_axum-cli"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("FHIR_") || name.starts_with("PG") {
            command.env_remove(name.as_ref());
        }
    }
    command
        .args(["-e", "production", "start"])
        .env(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(key.public.as_bytes()),
        )
        .env("FHIR_AXUM_DB", dir.join("fhir.sqlite"))
        .env("FHIR_AXUM_ASSETS", dir.join("assets"))
        .env("FHIR_AXUM_EXPORT_DIR", dir.join("exports"))
        .stdin(Stdio::null());
    command
}

fn free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    listener.local_addr().expect("address").port()
}

/// The status and body of one `GET`, or `None` while nothing listens.
fn get(port: u16, path: &str) -> Option<(u16, String)> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).ok()?;
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
    )
    .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    let (head, body) = answer.split_once("\r\n\r\n")?;
    let status = head.split(' ').nth(1)?.parse().ok()?;
    Some((status, body.to_string()))
}

/// Kills the server if the test ends early.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_started_server_answers_on_both_listeners_and_stops_when_told() {
    let dir = scratch("process");
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
    std::fs::write(
        dir.join("assets/fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("asset");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), Arc::new(map))
        .await
        .expect("open");
    store.init("process-test").await.expect("install");
    drop(store);

    let (port, admin) = (free_port(), free_port());
    let log = std::fs::File::create(dir.join("log")).expect("log");
    let child = start(&dir)
        .args(["--port", &port.to_string()])
        .env("FHIR_AXUM_ADMIN_BIND", format!("127.0.0.1:{admin}"))
        .env("FHIR_AXUM_TLS_TERMINATED_UPSTREAM", "true")
        .env("FHIR_AXUM_DISCLOSURE_FAIL_OPEN", "true")
        .stdout(log.try_clone().expect("log"))
        .stderr(log)
        .spawn()
        .expect("start");
    let mut server = Server(child);
    let read_log = || std::fs::read_to_string(dir.join("log")).expect("log");

    let begun = Instant::now();
    while get(port, "/r5/metadata").is_none() {
        let ended = server.0.try_wait().expect("status");
        assert!(ended.is_none(), "ended early: {}", read_log());
        assert!(begun.elapsed() < WAIT, "not up: {}", read_log());
        std::thread::sleep(Duration::from_millis(50));
    }
    // SV4.3: operations on their own listener, and only there.
    assert_eq!(get(admin, "/health"), Some((200, "ok\n".into())));
    assert_eq!(get(admin, "/ready"), Some((200, "ready\n".into())));
    let (status, metrics) = get(admin, "/metrics").expect("metrics");
    assert_eq!(status, 200);
    assert!(metrics.contains("fhir_axum_http_request_duration_seconds"));
    // Without a credential the FHIR listener does not say which paths exist.
    for path in ["/health", "/ready", "/metrics", "/no-such-path"] {
        assert_eq!(get(port, path).expect("answer").0, 401, "{path}");
    }
    assert_eq!(get(admin, "/r5/metadata").expect("answer").0, 404);

    // Told to stop, it ends by itself and without an error.
    let pid = server.0.id().to_string();
    let told = Command::new("kill").args(["-TERM", &pid]).status();
    assert!(told.expect("kill").success());
    let begun = Instant::now();
    let ended = loop {
        if let Some(status) = server.0.try_wait().expect("status") {
            break status;
        }
        assert!(begun.elapsed() < WAIT, "did not stop: {}", read_log());
        std::thread::sleep(Duration::from_millis(50));
    };
    let log = read_log();
    assert!(ended.success(), "{ended}: {log}");
    // The two choices that weaken something are said out loud.
    for said in [
        "disclosure cannot be recorded",
        "FHIR_AXUM_BASE_URL is not set",
    ] {
        assert!(log.contains(said), "{said}: {log}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each networked database, not answering: the start fails and names it, and
/// what is said does not hold the password.
#[test]
fn a_database_that_does_not_answer_stops_the_start_without_showing_the_password() {
    const PASSWORD: &str = "zzpasswordzz";
    let dir = scratch("unreachable");
    let port = free_port();
    let by_url = format!("mysql://fhir:{PASSWORD}@127.0.0.1:{port}/");
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
    let map = map.to_gz_bytes().expect("encode");
    for (engine, dsn_name, dsn) in [
        (
            "postgresql",
            "FHIR_AXUM_PG_DSN",
            format!("host=127.0.0.1 port={port} user=fhir password={PASSWORD} dbname=fhir"),
        ),
        ("mysql", "FHIR_AXUM_MYSQL_DSN", by_url.clone()),
        ("mariadb", "FHIR_AXUM_MARIADB_DSN", by_url.clone()),
        (
            "mssql",
            "FHIR_AXUM_MSSQL_DSN",
            format!("server=tcp:127.0.0.1,{port};user=sa;password={PASSWORD}"),
        ),
        (
            "oracle",
            "FHIR_AXUM_ORACLE_CONNECT",
            format!("127.0.0.1:{port}/FREEPDB1"),
        ),
    ] {
        let asset = format!("assets/fhir-{engine}-relmap-r5.json.gz");
        std::fs::write(dir.join(asset), &map).expect("asset");
        if engine == "oracle" {
            // Each version is a user of its own (SV1.10a). With no password at
            // all there is nothing to serve; one without is passed over.
            let out = start(&dir)
                .env("FHIR_AXUM_BACKEND", engine)
                .env(dsn_name, &dsn)
                .output()
                .expect("start");
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success());
            assert!(
                said.contains("needs FHIR_AXUM_ORACLE_R3_PASSWORD"),
                "{said}"
            );
            let mut older = RelMap::from_gz_bytes(&map).expect("decode");
            older.schema = "r4".into();
            older.fhir_version = "4.0.1".into();
            let older = older.to_gz_bytes().expect("encode");
            std::fs::write(dir.join("assets/fhir-oracle-relmap-r4.json.gz"), older).expect("asset");
        }
        let out = start(&dir)
            .args(["--port", &free_port().to_string()])
            .env("FHIR_AXUM_BACKEND", engine)
            .env(dsn_name, dsn)
            .env("FHIR_AXUM_ORACLE_R5_PASSWORD", PASSWORD)
            .output()
            .expect("start");
        let said = [out.stdout, out.stderr].concat();
        let said = String::from_utf8_lossy(&said);
        assert!(!out.status.success(), "{engine}");
        assert!(
            said.contains("connecting") || said.contains("probing r5"),
            "{engine}: {said}"
        );
        assert!(!said.contains(PASSWORD), "{engine}: {said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `SV4.1`: what cannot be used stops the start, and is named.
#[test]
fn a_setting_that_cannot_be_used_stops_the_start_by_name() {
    let dir = scratch("refused");
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let taken = taken.local_addr().expect("address").to_string();
    let missing = dir.join("no-such-release");
    let missing = missing.to_str().expect("utf-8");
    for (name, value, says) in [
        ("FHIR_AXUM_BACKEND", "mongodb", "unknown FHIR_AXUM_BACKEND"),
        ("FHIR_AXUM_BACKEND", "postgresql", "needs FHIR_AXUM_PG_DSN"),
        ("FHIR_AXUM_BACKEND", "mysql", "needs FHIR_AXUM_MYSQL_DSN"),
        (
            "FHIR_AXUM_BACKEND",
            "mariadb",
            "needs FHIR_AXUM_MARIADB_DSN",
        ),
        ("FHIR_AXUM_BACKEND", "mssql", "needs FHIR_AXUM_MSSQL_DSN"),
        (
            "FHIR_AXUM_BACKEND",
            "oracle",
            "needs FHIR_AXUM_ORACLE_CONNECT",
        ),
        ("FHIR_AXUM_ADMIN_BIND", "here", "is not a socket address"),
        (fhir_axum::terminology::ENV_RF2, missing, "SNOMED"),
        (
            "FHIR_AXUM_ADMIN_BIND",
            &taken,
            "admin listener could not bind",
        ),
    ] {
        let out = start(&dir)
            .args(["--port", &free_port().to_string()])
            .env(name, value)
            .output()
            .expect("start");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{name}={value}");
        assert!(said.contains(says), "{name}={value}: {said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
