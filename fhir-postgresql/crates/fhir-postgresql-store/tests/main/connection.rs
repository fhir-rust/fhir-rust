//! Connection configuration: SSL policy, trust anchors, environment defaults,
//! timeouts, pool exhaustion, and what a database error says (O10.3, O10.7,
//! O10.8).
//!
//! Cases that depend on environment variables run in a child copy of this test
//! binary with the environment set on the process, so nothing here mutates the
//! environment other tests read.

use std::sync::Arc;
use std::time::Duration;

use fhir_postgresql_map::RelMap;
use fhir_postgresql_store::{SslPolicy, Store, StoreError, pg_config};

use crate::common;

/// A throwaway self-signed certificate; only ever used as a trust anchor.
const ROOT_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIICxjCCAa4CCQDeAKOcyqnrNzANBgkqhkiG9w0BAQsFADAkMSIwIAYDVQQDDBlm
aGlyLXBvc3RncmVzcWwtdGVzdC1yb290MCAXDTI2MTIwMzEyMTUzNVoYDzIxMjYx
MTA5MTIxNTM1WjAkMSIwIAYDVQQDDBlmaGlyLXBvc3RncmVzcWwtdGVzdC1yb290
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAs8Dp6GuqbWhfykpuvxt8
G4voe5B+n8rDByEeHAgsbfbARUUVIXQPKNIvVmy1i+UQMgAV9+ZC+25ETHiRbATX
nPQbpNBYfxoOI6giSg56OwB0FhSOQYSu93zJtij7Gk3MHRaWxmQeQtyL8OmDPIvs
rDZwi6p7CIXrh0/VipM5Rkeyqf/MapWxxMyyLaWRRvARzOCz11anv2fhDmWmKxKV
4J9VrE5bUOE5IG98igz6rei13JmbHpBGS2T0WDeZxUKwBsIrL+vW1OkwfXGOI3Vr
Z1yPgTGD9VbvGI6RtMzgRJRwNqCfi7ivQNjzMXIaDq2p6AjvUVykhFpcOzqjBQ6o
BwIDAQABMA0GCSqGSIb3DQEBCwUAA4IBAQAWW/GgHglkKkI3Wn/jzYouYyEa8XMZ
SkwUvKPbn3E0LUomr0fH33F1SKphpJjmx9088VFfzQEuBX6Vv2+2Gp/RfKqFhUO5
TEg6uNh2HRwZFCaYADAqxC2vJAAo/Cvm5L+1JvqimyC9hZQGzbZQYk72RfdG8YOQ
qRYSVjjzZXVHM1+dWMynhLpkDt64WmtEK3qYSE+KLSVtRTOmvjFtZoyJ/3IZ4jwZ
C31/aKuisWzr/9x1hnv+I7Q9lYRrDhrdCtPRKY81C+uXA8nzjURdXfW2u45t85Yo
9i93/g1PjGTIswlaB4ku7FnqQR0H82NdyPCDcFhMpFEskW1i9yDcOz+N
-----END CERTIFICATE-----
";

fn map() -> Arc<RelMap> {
    Arc::new(RelMap {
        fhir_version: "r5".into(),
        schema: "cov_connection".into(),
        resources: std::collections::BTreeMap::new(),
    })
}

async fn connect(ssl: SslPolicy, pool: Option<usize>) -> Result<Store, StoreError> {
    Store::connect_full(pg_config(None).expect("cfg"), map(), ssl, pool).await
}

fn failure(r: Result<Store, StoreError>) -> String {
    match r {
        Ok(_) => panic!("connect should have failed"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn sslmode_parsing_never_weakens() {
    for (text, want) in [
        ("disable", SslPolicy::Disable),
        ("prefer", SslPolicy::Prefer),
        ("allow", SslPolicy::Prefer),
        (" Require ", SslPolicy::Require),
        ("verify-ca", SslPolicy::Require),
        ("verify-full", SslPolicy::Require),
    ] {
        let got = SslPolicy::parse(text).expect(text);
        assert_eq!(got, want, "{text}");
        assert_eq!(got.is_encrypted(), want == SslPolicy::Require, "{text}");
    }
    let err = SslPolicy::parse("on").expect_err("unknown mode");
    assert!(err.to_string().contains("unknown sslmode"), "{err}");
}

#[test]
fn an_explicit_dsn_is_parsed_and_a_bad_one_refused() {
    let cfg = pg_config(Some("host=db.example port=6000 user=u dbname=d")).expect("dsn");
    assert_eq!(cfg.get_ports(), [6000]);
    assert_eq!(cfg.get_user(), Some("u"));
    assert_eq!(cfg.get_dbname(), Some("d"));
    let err = pg_config(Some("port=not-a-number")).expect_err("bad dsn");
    assert!(matches!(err, StoreError::Pg(_)), "{err}");
    // The cause survives the rendering, not only "invalid configuration".
    assert!(err.to_string().contains("port"), "{err}");
}

#[tokio::test]
async fn a_plaintext_server_is_refused_under_require_and_accepted_under_prefer() {
    if common::test_db().is_none() {
        return;
    }
    let prefer = connect(SslPolicy::Prefer, None).await.expect("prefer");
    prefer
        .ping()
        .await
        .expect("prefer may fall back to plaintext");
    // The dev container serves no TLS (db.sh), so this must not connect.
    let require = connect(SslPolicy::Require, None).await.expect("build");
    let err = require
        .ping()
        .await
        .expect_err("require must not downgrade");
    assert!(matches!(err, StoreError::Pool(_)), "{err}");
}

#[tokio::test]
async fn an_exhausted_pool_fails_in_bounded_time() {
    if common::test_db().is_none() {
        return;
    }
    let store = Arc::new(connect(SslPolicy::Disable, Some(1)).await.expect("connect"));
    store.ping().await.expect("ping");
    let busy = Arc::clone(&store);
    let hold = tokio::spawn(async move { busy.execute_raw_for_test("SELECT pg_sleep(4)").await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let err = tokio::time::timeout(Duration::from_secs(3), store.ping())
        .await
        .expect("the wait is bounded")
        .expect_err("the only connection is busy");
    assert!(matches!(err, StoreError::Pool(_)), "{err}");
    hold.await.expect("join").expect("sleep");
}

#[tokio::test]
async fn database_errors_carry_sqlstate_detail_and_hint() {
    if common::test_db().is_none() {
        return;
    }
    let store = connect(SslPolicy::Disable, None).await.expect("connect");
    let err = store
        .execute_raw_for_test(
            "DO $$ BEGIN RAISE EXCEPTION 'boom' USING ERRCODE = 'P0001', \
             DETAIL = 'the detail', HINT = 'the hint'; END $$",
        )
        .await
        .expect_err("raise");
    assert!(matches!(err, StoreError::Pg(_)), "{err}");
    let text = err.to_string();
    for part in ["[P0001]", "boom", "the detail", "(hint: the hint)"] {
        assert!(text.contains(part), "missing {part:?} in {text}");
    }
}

/// Run `case` in a child process with exactly these environment changes.
fn in_child(case: &str, set: &[(&str, &str)], unset: &[&str]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("exe"));
    cmd.args([
        "--exact",
        "connection::child",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("FHIR_POSTGRESQL_COV_CHILD", case);
    for k in unset {
        cmd.env_remove(k);
    }
    cmd.envs(set.iter().copied());
    let out = cmd.output().expect("spawn child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{case} failed:\n{stdout}\n{stderr}");
    // Guard against the filter matching nothing and "passing".
    assert!(
        stdout.contains(&format!("ran child case {case}")),
        "{case} did not run:\n{stdout}"
    );
}

#[tokio::test]
async fn child() {
    let Ok(case) = std::env::var("FHIR_POSTGRESQL_COV_CHILD") else {
        return;
    };
    match case.as_str() {
        "env-defaults" => {
            let cfg = pg_config(None).expect("cfg");
            assert_eq!(cfg.get_user(), Some("fallback-user"));
            assert_eq!(cfg.get_dbname(), Some("fallback-user"));
            assert_eq!(cfg.get_ports(), [5432]);
            assert_eq!(
                cfg.get_hosts(),
                [tokio_postgres::config::Host::Tcp("localhost".into())]
            );
            assert_eq!(cfg.get_password(), None);
            assert_eq!(cfg.get_options(), Some("-c statement_timeout=30000"));
        }
        "no-user" => {
            let cfg = pg_config(None).expect("cfg");
            assert_eq!(cfg.get_user(), Some("postgres"));
        }
        "statement-timeout" => {
            let store = connect(SslPolicy::Disable, None).await.expect("connect");
            let err = store
                .execute_raw_for_test("SELECT pg_sleep(3)")
                .await
                .expect_err("runaway statement must die server-side");
            assert!(err.to_string().contains("[57014]"), "{err}");
        }
        // M14.18: a configuration parsed from a DSN is limited like any other.
        "dsn-timeout" => {
            let env = |name: &str| std::env::var(name).expect(name);
            let dsn = format!(
                "host={} port={} user={} password={} dbname={}",
                env("PGHOST"),
                env("PGPORT"),
                env("PGUSER"),
                env("PGPASSWORD"),
                env("PGDATABASE")
            );
            for (options, want) in [
                ("", env("FHIR_POSTGRESQL_COV_LIMIT")),
                (
                    " options='-c lock_timeout=5s'",
                    env("FHIR_POSTGRESQL_COV_LIMIT"),
                ),
                (" options='-c statement_timeout=7s'", "7s".to_string()),
            ] {
                let cfg = pg_config(Some(&format!("{dsn}{options}"))).expect("dsn");
                let store = Store::connect_full(cfg, map(), SslPolicy::Disable, None)
                    .await
                    .expect("connect");
                store
                    .execute_raw_for_test(&format!(
                        "DO $$ BEGIN IF current_setting('statement_timeout') <> '{want}' THEN \
                         RAISE EXCEPTION 'limit is %', current_setting('statement_timeout'); \
                         END IF; END $$"
                    ))
                    .await
                    .unwrap_or_else(|e| panic!("DSN{options}: {e}"));
            }
        }
        // M14.18a: refused for a DSN as well, not only for PG* variables.
        "refused-dsn-timeout" => {
            let cfg = pg_config(Some("host=localhost user=u")).expect("dsn");
            let err = failure(Store::connect_full(cfg, map(), SslPolicy::Disable, None).await);
            assert!(
                err.contains("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS"),
                "{err}"
            );
        }
        "pool-size" => {
            let store = Arc::new(connect(SslPolicy::Disable, None).await.expect("connect"));
            store.ping().await.expect("ping");
            let busy = Arc::clone(&store);
            let hold =
                tokio::spawn(async move { busy.execute_raw_for_test("SELECT pg_sleep(4)").await });
            tokio::time::sleep(Duration::from_millis(500)).await;
            let err = store.ping().await.expect_err("pool of one is busy");
            assert!(matches!(err, StoreError::Pool(_)), "{err}");
            hold.await.expect("join").expect("sleep");
        }
        "bad-sslmode" => {
            let err = failure(Store::connect(pg_config(None).expect("cfg"), map()).await);
            assert!(err.contains("unknown sslmode"), "{err}");
        }
        "root-unreadable" => {
            let err = failure(connect(SslPolicy::Require, None).await);
            assert!(err.contains("PGSSLROOTCERT /nonexistent/root.pem"), "{err}");
        }
        "root-empty" => {
            let err = failure(connect(SslPolicy::Require, None).await);
            assert!(err.contains("contains no certificates"), "{err}");
        }
        "root-garbled" => {
            let err = failure(connect(SslPolicy::Prefer, None).await);
            assert!(err.contains("PGSSLROOTCERT"), "{err}");
        }
        "root-valid" => {
            connect(SslPolicy::Require, None)
                .await
                .expect("a usable root");
        }
        "no-platform-roots" => {
            let err = failure(connect(SslPolicy::Require, None).await);
            assert!(err.contains("no platform trust anchors"), "{err}");
        }
        // O10.8a: the variable in FHIR_POSTGRESQL_COV_NAMES is unusable.
        "refused-config" => {
            let name = std::env::var("FHIR_POSTGRESQL_COV_NAMES").expect("names");
            let err = pg_config(None).expect_err("should be refused").to_string();
            assert!(err.contains(&name), "{err}");
        }
        "refused-sslmode" => {
            let err = SslPolicy::from_env()
                .expect_err("non-UTF-8 PGSSLMODE must be refused")
                .to_string();
            assert!(err.contains("PGSSLMODE"), "{err}");
        }
        "refused-pool" => {
            let err = failure(connect(SslPolicy::Disable, None).await);
            assert!(err.contains("FHIR_POSTGRESQL_POOL_SIZE"), "{err}");
        }
        "refused-explicit-pool" => {
            let err = failure(connect(SslPolicy::Disable, Some(0)).await);
            assert!(err.contains("pool size"), "{err}");
        }
        "empty-is-unset" => {
            let cfg = pg_config(None).expect("cfg");
            assert_eq!(cfg.get_ports(), [5432]);
            assert_eq!(cfg.get_options(), Some("-c statement_timeout=30000"));
        }
        other => panic!("unknown child case {other}"),
    }
    println!("ran child case {case}");
}

#[test]
fn environment_defaults() {
    let all = [
        "PGHOST",
        "PGPORT",
        "PGDATABASE",
        "PGPASSWORD",
        "FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS",
    ];
    let mut unset = all.to_vec();
    unset.push("PGUSER");
    in_child("env-defaults", &[("USER", "fallback-user")], &unset);
    unset.push("USER");
    in_child("no-user", &[], &unset);
    // A malformed mode is an error, never a silent downgrade.
    in_child("bad-sslmode", &[("PGSSLMODE", "sometimes")], &[]);
}

/// O10.8a: a setting that is present and unusable is an error, never the
/// default. A mistyped `PGPORT` would otherwise reach another server.
#[test]
fn an_unusable_setting_is_refused_not_replaced() {
    for (name, value) in [
        ("PGPORT", "54e2"),
        ("PGPORT", "0"),
        ("PGPORT", "70000"),
        ("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS", "30s"),
        // PostgreSQL reads 0 as no timeout at all.
        ("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS", "0"),
    ] {
        in_child(
            "refused-config",
            &[(name, value), ("FHIR_POSTGRESQL_COV_NAMES", name)],
            &[],
        );
    }
    for value in ["many", "0"] {
        in_child("refused-pool", &[("FHIR_POSTGRESQL_POOL_SIZE", value)], &[]);
    }
    in_child("refused-explicit-pool", &[], &[]);
    in_child(
        "refused-dsn-timeout",
        &[("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS", "0")],
        &[],
    );
    in_child(
        "empty-is-unset",
        &[("PGPORT", ""), ("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS", "")],
        &[],
    );
}

#[test]
fn environment_limits_apply_to_the_live_connection() {
    if common::test_db().is_none() {
        return;
    }
    in_child(
        "statement-timeout",
        &[("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS", "200")],
        &[],
    );
    in_child("pool-size", &[("FHIR_POSTGRESQL_POOL_SIZE", "1")], &[]);
    let limit = "FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS";
    in_child(
        "dsn-timeout",
        &[("FHIR_POSTGRESQL_COV_LIMIT", "30s")],
        &[limit],
    );
    in_child(
        "dsn-timeout",
        &[("FHIR_POSTGRESQL_COV_LIMIT", "9s"), (limit, "9000")],
        &[],
    );
}

#[test]
fn trust_anchors_come_from_pgsslrootcert_or_the_platform_or_fail() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("cov-roots");
    std::fs::create_dir_all(&dir).expect("dir");
    let file = |name: &str, body: &str| {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write");
        path.to_str().expect("utf-8 path").to_string()
    };
    let empty = file("empty.pem", "");
    let unterminated = file("unterminated.pem", "-----BEGIN CERTIFICATE-----\nAAAA\n");
    let not_der = file(
        "not-der.pem",
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    );
    let valid = file("valid.pem", ROOT_PEM);
    for (case, path) in [
        ("root-unreadable", "/nonexistent/root.pem"),
        ("root-empty", empty.as_str()),
        ("root-garbled", unterminated.as_str()),
        ("root-garbled", not_der.as_str()),
        ("root-valid", valid.as_str()),
    ] {
        in_child(case, &[("PGSSLROOTCERT", path)], &[]);
    }
    in_child(
        "no-platform-roots",
        &[("SSL_CERT_FILE", &empty)],
        &["PGSSLROOTCERT", "SSL_CERT_DIR"],
    );
}

/// Non-UTF-8 PG* settings must fail loudly naming the variable rather than
/// falling back to defaults (`RCA-IN-4`, `M14.18a`).
#[cfg(unix)]
#[test]
fn non_utf8_settings_are_refused_not_defaulted() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let bad = OsStr::from_bytes(b"\xff");
    for name in ["PGUSER", "PGHOST", "PGDATABASE", "PGPASSWORD"] {
        let out = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "connection::child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("FHIR_POSTGRESQL_COV_CHILD", "refused-config")
            .env("FHIR_POSTGRESQL_COV_NAMES", name)
            .env(name, bad)
            .output()
            .expect("spawn child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{name} failed:\n{stdout}\n{stderr}");
        assert!(stdout.contains("ran child case refused-config"), "{stdout}");
    }
    let out = std::process::Command::new(std::env::current_exe().expect("exe"))
        .args([
            "--exact",
            "connection::child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("FHIR_POSTGRESQL_COV_CHILD", "refused-sslmode")
        .env("PGSSLMODE", bad)
        .output()
        .expect("spawn child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "PGSSLMODE failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("ran child case refused-sslmode"),
        "{stdout}"
    );
}
