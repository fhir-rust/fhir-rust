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
    get_as(port, path, "")
}

/// [`get`], with a bearer token when `token` is not empty.
fn get_as(port: u16, path: &str, token: &str) -> Option<(u16, String)> {
    let credential = if token.is_empty() {
        String::new()
    } else {
        format!("authorization: Bearer {token}\r\n")
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).ok()?;
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\n{credential}connection: close\r\n\r\n"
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

/// The program's output once it has ended by itself. One that is still running
/// after a while has started a server, which is what these settings must not do.
fn ended(mut command: Command) -> std::process::Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let begun = Instant::now();
    while child.try_wait().expect("status").is_none() {
        if begun.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running: {command:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.wait_with_output().expect("output")
}

/// The program `name` with nothing taken from this process's environment.
fn bare(name: &str, dir: &Path, public_key: &str) -> Command {
    let mut command = Command::new(name);
    command
        .env_clear()
        .env(fhir_axum::auth::ENV_PUBLIC_KEY, public_key)
        .env("FHIR_AXUM_DB", dir.join("fhir.sqlite"))
        .env("FHIR_AXUM_ASSETS", dir.join("assets"))
        .env("FHIR_AXUM_EXPORT_DIR", dir.join("exports"))
        .stdin(Stdio::null());
    command
}

/// `SV4.1`: an asset directory that is not there, and a second port that would
/// serve nothing, stop `check` and `start` and are named.
#[test]
fn check_and_start_refuse_a_missing_asset_directory_and_an_internal_port() {
    let dir = scratch("refused-early");
    let key = "00".repeat(32);
    std::fs::write(dir.join("a-file"), "x").expect("file");
    let missing = dir.join("no-such-assets").into_os_string();
    let not_a_dir = dir.join("a-file").into_os_string();
    let port = free_port().to_string();
    for (name, value) in [
        ("FHIR_AXUM_ASSETS", missing.as_os_str()),
        ("FHIR_AXUM_ASSETS", not_a_dir.as_os_str()),
        ("INTERNAL_PORT", std::ffi::OsStr::new(&port)),
    ] {
        for subcommand in ["check", "start"] {
            let mut command = bare(env!("CARGO_BIN_EXE_fhir_axum-cli"), &dir, &key);
            command.args(["-e", "production", subcommand]);
            if subcommand == "start" {
                command.args(["--port", &free_port().to_string()]);
            }
            command.env(name, value);
            let out = ended(command);
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{subcommand} accepted {name}");
            assert!(said.contains(name), "{subcommand} {name}: {said}");
        }
    }
    // Unset in effect: `0` asks for no second port.
    let mut command = bare(env!("CARGO_BIN_EXE_fhir_axum-cli"), &dir, &key);
    command
        .args(["-e", "production", "check"])
        .env("INTERNAL_PORT", "0");
    let out = ended(command);
    assert!(out.status.success(), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An R5 map of the named types only, written where the server reads it.
fn write_map(dir: &Path, types: &[&str]) -> Arc<RelMap> {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources
        .retain(|name, _| types.contains(&name.as_str()));
    std::fs::write(
        dir.join("assets/fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode"),
    )
    .expect("asset");
    Arc::new(map)
}

/// Start the server, wait for it to answer, and return what `path` answers to
/// `token`.
fn served(dir: &Path, public_key: &str, token: &str, path: &str) -> (u16, String) {
    let port = free_port();
    let log = std::fs::File::create(dir.join("log")).expect("log");
    let child = bare(env!("CARGO_BIN_EXE_fhir_axum-cli"), dir, public_key)
        .args(["-e", "production", "start", "--port", &port.to_string()])
        .stdout(log.try_clone().expect("log"))
        .stderr(log)
        .spawn()
        .expect("start");
    let mut server = Server(child);
    let begun = Instant::now();
    loop {
        if let Some(answer) = get_as(port, path, token) {
            return answer;
        }
        let ended = server.0.try_wait().expect("status");
        let read_log = || std::fs::read_to_string(dir.join("log")).expect("log");
        assert!(ended.is_none(), "ended early: {}", read_log());
        assert!(begun.elapsed() < WAIT, "not up: {}", read_log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `SV3.5a`: a server that does not look at a token's audience says so when it
/// starts.
#[tokio::test]
async fn start_warns_when_the_audience_is_not_checked() {
    let dir = scratch("audience-warning");
    let pair =
        pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let public_key = hex::encode(pair.public.as_bytes());
    write_map(&dir, &["Patient"]);
    let (status, _) = served(&dir, &public_key, "none", "/fhir/r5/metadata");
    let log = std::fs::read_to_string(dir.join("log")).expect("log");
    assert!(
        log.contains("FHIR_AXUM_PASETO_AUDIENCE is not set"),
        "answered {status} and did not warn:\n{log}"
    );
}

/// `SV1.2b`: a database made with one map is moved to another by the command
/// the server names, which refuses to drop anything unless it is told to.
#[tokio::test]
async fn upgrade_moves_a_database_to_the_new_map_and_then_the_server_starts() {
    let dir = scratch("upgrade");
    let pair =
        pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("key");
    let public_key = hex::encode(pair.public.as_bytes());
    let mut claims = pasetors::claims::Claims::new().expect("claims");
    claims.subject("dr-upgrade").expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &pair.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");

    let cli = |args: &[&str]| {
        let mut command = bare(env!("CARGO_BIN_EXE_fhir_axum-cli"), &dir, &public_key);
        command.args(args);
        let out = ended(command);
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };

    // Before there is anything to upgrade, it says so and makes nothing.
    write_map(&dir, &["Patient"]);
    let (ok, said) = cli(&["upgrade"]);
    assert!(!ok, "{said}");
    assert!(!dir.join("fhir.sqlite").exists(), "{said}");

    // Map A, with a resource in it.
    let out = ended({
        let mut command = bare(env!("CARGO_BIN_EXE_fhir_axum-init"), &dir, &public_key);
        command.arg("r5");
        command
    });
    assert!(out.status.success(), "{out:?}");
    let map_a = write_map(&dir, &["Patient"]);
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map_a)
        .await
        .expect("open");
    let patient = serde_json::json!({"resourceType": "Patient", "id": "kept"});
    store
        .put(&patient, &fhir_sqlite_store::Audit::cli())
        .await
        .expect("put");
    drop(store);

    // Map B: the server refuses it, and says what to run.
    write_map(&dir, &["Patient", "Observation"]);
    let (ok, said) = cli(&[
        "-e",
        "production",
        "start",
        "--port",
        &free_port().to_string(),
    ]);
    assert!(!ok, "{said}");
    assert!(said.contains("fhir_axum-cli upgrade"), "{said}");
    assert!(said.to_lowercase().contains("back up"), "{said}");

    let (ok, said) = cli(&["upgrade"]);
    assert!(ok, "{said}");
    assert!(said.to_lowercase().contains("back up"), "{said}");
    assert!(said.contains("upgraded sqlite r5"), "{said}");
    // Run again, it changes nothing.
    let (ok, said) = cli(&["upgrade", "r5"]);
    assert!(ok, "{said}");
    assert!(said.contains("0 added, 0 dropped"), "{said}");

    let (status, body) = served(&dir, &public_key, &token, "/r5/metadata");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"Observation\""), "the new type is served");
    let (status, body) = served(&dir, &public_key, &token, "/r5/Patient/kept");
    assert_eq!(status, 200, "{body}");

    // Back to map A would drop tables.
    write_map(&dir, &["Patient"]);
    let (ok, said) = cli(&["upgrade"]);
    assert!(!ok, "{said}");
    assert!(said.contains("--allow-destructive"), "{said}");
    let (ok, said) = cli(&["upgrade", "--no-such-flag"]);
    assert!(!ok && said.contains("--no-such-flag"), "{said}");
    write_map(&dir, &["Patient", "Observation"]);
    let (status, body) = served(&dir, &public_key, &token, "/r5/Observation");
    assert_eq!(status, 200, "nothing was dropped: {body}");

    write_map(&dir, &["Patient"]);
    let (ok, said) = cli(&["upgrade", "--allow-destructive"]);
    assert!(ok, "{said}");
    let (status, body) = served(&dir, &public_key, &token, "/r5/Patient/kept");
    assert_eq!(status, 200, "{body}");
    let _ = std::fs::remove_dir_all(&dir);
}
