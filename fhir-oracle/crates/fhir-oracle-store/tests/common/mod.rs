//! Finding the live Oracle server, in one place.
//!
//! Two things used to be true of every live test in this port, and both are
//! `T11.12` failures — "coverage MUST NOT degrade silently".
//!
//! **A bare `cargo test` reported success without touching a database.** Each
//! test read `FHIR_ORACLE_TEST_CONNECT` itself, printed `skipping` to stderr and returned;
//! libtest captures and discards stderr on a *passing* test, so a run that
//! connected to nothing printed `test result: ok` and looked exactly like a
//! green suite. Only the 0.00s gave it away.
//!
//! **`FHIR_ORACLE_REQUIRE_DB` reached one test file, not the suite.** The
//! mechanism existed — `ssl_live.rs` and `fhir-mssql`'s `mssql_ddl.rs` have
//! had it since **F-06** — but a live job that reached no server still went
//! green through every other file, which is `T11.13` exactly.
//!
//! So resolution happens once per binary, here:
//!
//! 1. `FHIR_ORACLE_TEST_CONNECT` when set — CI, and anyone who ran
//!    `eval "$(scripts/db.sh dsn)"`. Nothing is guessed.
//! 2. otherwise the `scripts/db.sh` container, if it is listening on its
//!    documented port. This is what makes a bare `cargo test` real.
//! 3. otherwise skip, saying so where it can be seen and saying what to run —
//!    unless `FHIR_ORACLE_REQUIRE_DB` is set, in which case a skip is a
//!    failure, because a run that was promised a database and reached none
//!    must be red.

use std::sync::OnceLock;

/// Where `scripts/db.sh up` publishes this engine. Kept in step with that
/// script by hand; if it moves, a local run stops finding it and says so
/// rather than pretending to pass.
const HOST: &str = "127.0.0.1";
const PORT: &str = "11521";

type Credentials = (String, String, String);

/// Cache the entire connection setting together. A test thread must never
/// publish the container defaults by mutating the process environment.
pub fn creds() -> Option<&'static Credentials> {
    static RESOLVED: OnceLock<Option<Credentials>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let connect = setting(std::env::var("FHIR_ORACLE_TEST_CONNECT"));
            let user = setting(std::env::var("FHIR_ORACLE_TEST_USER"));
            let password = setting(std::env::var("FHIR_ORACLE_TEST_PASSWORD"));
            let required = setting(std::env::var("FHIR_ORACLE_REQUIRE_DB"))
                .is_some_and(|v| v != "0" && !v.is_empty());
            match resolve(connect, user, password, listening) {
                Ok(creds) => Some(creds),
                Err(reason) => {
                    assert!(!required, "FHIR_ORACLE_REQUIRE_DB is set, but {reason}");
                    // libtest captures eprintln! on a passing test. Show one skip per binary.
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr(),
                        "fhir-oracle live tests SKIPPED: {reason}"
                    );
                    None
                }
            }
        })
        .as_ref()
}

fn setting(value: Result<String, std::env::VarError>) -> Option<String> {
    match value {
        Ok(v) => Some(v),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => panic!("Oracle test setting is not UTF-8"),
    }
}

fn resolve(
    connect: Option<String>,
    user: Option<String>,
    password: Option<String>,
    listening: impl FnOnce() -> bool,
) -> Result<Credentials, &'static str> {
    let (connect, user, password) = match connect {
        Some(d) if d.trim().is_empty() => return Err("FHIR_ORACLE_TEST_CONNECT is empty"),
        Some(d) => (d, user, password),
        None if listening() => (
            format!("{HOST}:{PORT}/FHIR"),
            user.or_else(|| Some("r5".into())),
            password.or_else(|| Some("Fhir-Oracle-Local-2026".into())),
        ),
        None => {
            return Err(
                "start the test server with scripts/db.sh up or set FHIR_ORACLE_TEST_CONNECT",
            );
        }
    };
    match (user, password) {
        (Some(u), Some(p)) if !u.is_empty() && !p.is_empty() => Ok((u, p, connect)),
        _ => Err(
            "FHIR_ORACLE_TEST_CONNECT needs FHIR_ORACLE_TEST_USER and FHIR_ORACLE_TEST_PASSWORD",
        ),
    }
}

#[test]
fn an_explicit_server_needs_both_credentials() {
    for (user, password) in [
        (None, Some("p")),
        (Some("u"), None),
        (None, None),
        (Some(""), Some("p")),
        (Some("u"), Some("")),
    ] {
        let resolved = resolve(
            Some("db".into()),
            user.map(String::from),
            password.map(String::from),
            || true,
        );
        assert!(resolved.is_err());
    }
}

#[test]
fn only_an_unconfigured_target_uses_container_defaults() {
    let local = resolve(None, None, None, || true).expect("local");
    assert_eq!(local.0, "r5");
    assert!(!local.1.is_empty());
    assert_eq!(local.2, format!("{HOST}:{PORT}/FHIR"));
    let custom = resolve(None, Some("u".into()), Some("p".into()), || true).expect("local");
    assert_eq!((custom.0, custom.1), ("u".into(), "p".into()));
    let remote = resolve(
        Some("db".into()),
        Some("u".into()),
        Some("p".into()),
        || panic!("an explicit target never probes the local server"),
    )
    .expect("explicit");
    assert_eq!(remote, ("u".into(), "p".into(), "db".into()));
    assert!(resolve(Some(" ".into()), None, None, || true).is_err());
    assert!(resolve(None, None, None, || false).is_err());
}

fn listening() -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let Ok(mut addrs) = format!("{HOST}:{PORT}").to_socket_addrs() else {
        return false;
    };
    addrs.any(|a| TcpStream::connect_timeout(&a, std::time::Duration::from_millis(500)).is_ok())
}
