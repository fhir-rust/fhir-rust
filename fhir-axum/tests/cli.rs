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
        .env_clear()
        .env(fhir_axum::auth::ENV_PUBLIC_KEY, &pub_hex)
        .env("FHIR_AXUM_ASSETS", env!("CARGO_MANIFEST_DIR"))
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

#[test]
fn init_binary_initializes_idempotently_refuses_mismatch_and_cli_accepts_file_secrets() {
    let init_bin = env!("CARGO_BIN_EXE_fhir_axum-init");
    let cli_bin = env!("CARGO_BIN_EXE_fhir_axum-cli");
    let root = std::env::temp_dir().join(format!("fhir-axum-init-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("assets dir");

    let mut map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| name == "Patient");
    let gz = map.to_gz_bytes().expect("encode map");
    std::fs::write(assets.join("fhir-sqlite-relmap-r5.json.gz"), &gz).expect("write asset");

    let db = root.join("fhir.sqlite");
    let run_init = |args: &[&str]| {
        Command::new(init_bin)
            .args(args)
            .env("FHIR_AXUM_BACKEND", "sqlite")
            .env("FHIR_AXUM_DB", &db)
            .env("FHIR_AXUM_ASSETS", &assets)
            .output()
            .expect("run fhir_axum-init")
    };

    let help = run_init(&["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("fhir_axum-init"));

    let bad = run_init(&["r9"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("r9"));

    let first = run_init(&["r5"]);
    assert!(
        first.status.success(),
        "first init failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("initialized sqlite r5"));

    let second = run_init(&[]);
    assert!(
        second.status.success(),
        "second init failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("already initialized sqlite r5"));

    // A different map asset for the same schema refuses to overwrite.
    let mut other = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled r5 map");
    other
        .resources
        .retain(|name, _| matches!(name.as_str(), "Patient" | "Observation"));
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        other.to_gz_bytes().expect("encode other"),
    )
    .expect("overwrite asset");
    let mismatch = run_init(&["r5"]);
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("differs from asset checksum"));

    // `fhir_axum-cli check` accepts public key and chain key via *_FILE mounts.
    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let pub_file = root.join("paseto.pub");
    let chain_file = root.join("chain.key");
    std::fs::write(
        &pub_file,
        format!("{}\n", hex::encode(kp.public.as_bytes())),
    )
    .expect("pub");
    std::fs::write(&chain_file, format!("{}\n", "42".repeat(32))).expect("chain");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&chain_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod chain");
    }

    let mut cmd = Command::new(cli_bin);
    cmd.args(["-e", "test", "check"])
        .env_clear()
        .env("FHIR_AXUM_PASETO_PUBLIC_KEY_FILE", &pub_file)
        .env("FHIR_SQLITE_CHAIN_KEY_FILE", &chain_file)
        // Any directory: `check` asks only that there is one (SV4.1).
        .env("FHIR_AXUM_ASSETS", env!("CARGO_MANIFEST_DIR"));
    let check = cmd.output().expect("run check");
    assert!(
        check.status.success(),
        "check with *_FILE failed: stderr={}",
        String::from_utf8_lossy(&check.stderr)
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn check_validates_service_settings_without_opening_a_store() {
    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fhir_axum-cli"));
    cmd.args(["-e", "production", "check"])
        .env_clear()
        .env("FHIR_AXUM_DB", "/nonexistent/no/fhir.sqlite")
        .env("FHIR_AXUM_ASSETS", env!("CARGO_MANIFEST_DIR"))
        .env(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(kp.public.as_bytes()),
        );
    let valid = cmd.output().unwrap();
    assert!(valid.status.success(), "{valid:?}");
    assert!(String::from_utf8_lossy(&valid.stdout).contains("PORT=5150"));
    for (name, value) in [
        ("FHIR_LOCO_DB", "old"),
        ("FHIR_AXUM_MAX_IN_FLIGHT", "0"),
        ("FHIR_AXUM_BACKEND", "unknown"),
        ("FHIR_AXUM_ADMIN_BIND", "bad"),
        ("FHIR_AXUM_EXPORT_DIR", ""),
        ("FHIR_AXUM_SNOMED_VERSION", "bad"),
        ("FHIR_AXUM_SNOMED_LANGUAGE_REFSET", "bad"),
        ("FHIR_AXUM_SNOMED_RF2", "/nonexistent/snomed/rf2"),
        ("FHIR_SQLITE_CHAIN_KEY_FILE", "/nonexistent/chain"),
        ("FHIR_AXUM_PASETO_PUBLIC_KEY_FILE", "/nonexistent/public"),
    ] {
        if name == "FHIR_AXUM_PASETO_PUBLIC_KEY_FILE" {
            cmd.env_remove(fhir_axum::auth::ENV_PUBLIC_KEY);
        }
        let out = cmd.env(name, value).output().unwrap();
        assert!(!out.status.success(), "{name} was accepted");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(name),
            "{name}: {out:?}"
        );
        assert!(out.stdout.is_empty(), "{name}: printed a successful report");
        cmd.env_remove(name);
    }
}

#[cfg(unix)]
#[test]
fn check_refuses_non_unicode_service_and_legacy_settings() {
    use std::os::unix::ffi::OsStrExt;
    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().unwrap();
    let pub_hex = hex::encode(kp.public.as_bytes());
    let bad = std::ffi::OsStr::from_bytes(&[0xff]);
    let old_name = std::ffi::OsStr::from_bytes(b"FHIR_LOCO_\xff");

    for (name, val, expect) in [
        (
            std::ffi::OsStr::new("FHIR_AXUM_EXPORT_DIR"),
            bad,
            "FHIR_AXUM_EXPORT_DIR",
        ),
        (old_name, std::ffi::OsStr::new("1"), "FHIR_LOCO_"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_fhir_axum-cli"))
            .args(["-e", "production", "check"])
            .env_clear()
            .env("FHIR_AXUM_DB", "/nonexistent/no/fhir.sqlite")
            .env(fhir_axum::auth::ENV_PUBLIC_KEY, &pub_hex)
            .env(name, val)
            .output()
            .unwrap();
        assert!(!out.status.success(), "check accepted {name:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(expect), "{name:?}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn check_and_start_refuse_non_unicode_listener_settings() {
    use std::os::unix::ffi::OsStrExt;
    for name in axa::config::LISTENER_ONLY {
        for command in ["check", "start"] {
            let out = Command::new(env!("CARGO_BIN_EXE_fhir_axum-cli"))
                .args(["-e", "production", command])
                .env_clear()
                .env(name, std::ffi::OsStr::from_bytes(&[0xff]))
                .output()
                .unwrap();
            assert!(!out.status.success(), "{command} accepted {name}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains(name) && err.contains("Unicode"),
                "{command} {name}: {err}"
            );
        }
    }
}

#[test]
fn help_lists_only_supported_service_commands() {
    let out = Command::new(env!("CARGO_BIN_EXE_fhir_axum-cli"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    let commands: Vec<_> = help
        .split_once("Commands:")
        .unwrap()
        .1
        .split_once("Options:")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| !line.starts_with(' '))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(commands, ["start", "check", "upgrade", "help"]);
}
