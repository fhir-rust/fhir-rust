//! Does the emitted DDL actually execute on a live server?
//!
//! The unit tests in `ddl.rs` assert the *shape* of individual statements, which
//! catches a forgotten `bytea` but not an over-long index key, a `TEXT` column
//! keyed without a prefix, or a trigger body the parser rejects. This runs the
//! whole generated schema through a real server.
//!
//! Uses `FHIR_MARIADB_TEST_DSN` or the local db.sh server. A required live
//! run needs both the server and a working mysql or mariadb client (T11.13).
//!
//! The emitted DDL uses MariaDB-specific syntax where MariaDB does it better —
//! `CREATE OR REPLACE TRIGGER`, `ADD COLUMN IF NOT EXISTS`,
//! `utf8mb4_nopad_bin` — and is deliberately *not* portable to MySQL (M14.0a,
//! M14.0b). That is why this test runs against a real server rather than
//! trusting that the sibling port's verification carries over.

use std::process::Command;

use crate::common;

/// `(host, port, user)` parsed loosely from a DSN, or `None` to skip.
fn dsn() -> Option<(String, String, String)> {
    let raw = common::dsn()?.to_string();
    let rest = raw.strip_prefix("mysql://").unwrap_or(&raw);
    let (user, hostport) = match rest.split_once('@') {
        Some((u, h)) => (u.split(':').next().unwrap_or("root").to_string(), h),
        None => ("root".to_string(), rest),
    };
    let hostport = hostport.split('/').next().unwrap_or(hostport);
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h.to_string(), p.to_string()),
        None => (hostport.to_string(), "3306".to_string()),
    };
    Some((host, port, user))
}

fn mysql_cli() -> Option<&'static str> {
    ["mysql", "mariadb"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

/// Whether the client is MariaDB-flavored (vs Oracle's mysql 8 client),
/// which decides the TLS flag spelling it understands.
fn client_is_mariadb(cli: &str) -> bool {
    Command::new(cli)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("MariaDB"))
        .unwrap_or(false)
}

/// Render statements into a client script.
///
/// The append-only DELETE trigger has a compound `BEGIN … END` body containing
/// its own semicolons. A driver sends that as one statement and it is fine, but
/// the command-line client splits on `;`, so compound statements are wrapped in
/// `DELIMITER` blocks. This is a property of the harness, not of the DDL.
fn script_of(statements: &[String]) -> String {
    let mut out = String::new();
    for st in statements {
        if st.contains(" BEGIN ") {
            out.push_str("DELIMITER $$\n");
            out.push_str(st);
            out.push_str("$$\nDELIMITER ;\n");
        } else {
            out.push_str(st);
            out.push_str(";\n");
        }
    }
    out
}

/// Run a script through the client's stdin, returning stderr on failure.
fn run_script(script: &str) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::Stdio;
    let (host, port, user) = dsn().ok_or("no dsn")?;
    let cli = mysql_cli().ok_or("no mysql client")?;
    // --default-character-set: the runner's client may default to utf8mb3,
    // and a utf8mb4 collation named against a utf8mb3 literal is ERROR 1253
    // (found by the first hosted CI run). --skip-ssl-verify-server-cert is
    // MariaDB's client flag; Oracle's mysql 8 client rejects it as unknown
    // (its TLS default, PREFERRED, does not verify — no flag needed).
    let mut args = vec![
        "-h".to_string(),
        host,
        "-P".to_string(),
        port,
        "-u".to_string(),
        user,
        "--batch".to_string(),
        "--raw".to_string(),
        "--default-character-set=utf8mb4".to_string(),
    ];
    if client_is_mariadb(cli) {
        args.push("--skip-ssl-verify-server-cert".to_string());
    }
    let mut child = Command::new(cli)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // A client that exits early — an unknown option, or an SQL error under
    // --batch — closes stdin, and the write fails with EPIPE. The diagnosis
    // is on the client's stderr, so fall through and collect it rather than
    // masking it as "Broken pipe" (the first hosted CI run did exactly
    // that, hiding the real error).
    let write_err = child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .err();
    drop(child.stdin.take());
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    // The client warns about passwordless TLS; that is not a failure.
    let fatal: Vec<&str> = err
        .lines()
        .filter(|l| l.starts_with("ERROR") || l.contains("errno"))
        .collect();
    if out.status.success() && fatal.is_empty() {
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    Err(if !fatal.is_empty() {
        fatal.join("\n")
    } else if !err.trim().is_empty() {
        err
    } else if let Some(w) = write_err {
        format!("client exited early: {w}")
    } else {
        "client failed with no diagnostics".to_string()
    })
}

/// Run one or more plain (non-compound) statements.
fn run(sql: &str) -> Result<String, String> {
    run_script(&format!("{sql};\n"))
}

// A previous test may have stopped mid-install. Verify the cleanup itself
// before a later CREATE TABLE can obscure its failure (T11.15).
fn drop_schema(schema: &str) -> Result<(), String> {
    let out = run(&format!(
        "DROP SCHEMA IF EXISTS `{schema}`;\n\
         SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = '{schema}'"
    ))?;
    if out.lines().last().map(str::trim) != Some("0") {
        return Err(format!("could not confirm removal of {schema}: {out}"));
    }
    Ok(())
}

fn live_inputs_available() -> bool {
    if common::dsn().is_none() {
        return false;
    }
    if mysql_cli().is_none() {
        assert!(
            !common::require_db(),
            "FHIR_MARIADB_REQUIRE_DB requires a working mysql or mariadb client"
        );
        eprintln!("skipping: no mysql/mariadb client");
        return false;
    }
    true
}

fn install(version: &str) {
    if !live_inputs_available() {
        return;
    }
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join(format!("fhir-mariadb-relmap-{version}.json.gz"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut map = fhir_mariadb_map::model::RelMap::from_gz_bytes(&bytes)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    // A throwaway schema name, so a run cannot disturb a real database.
    let schema = format!("fhir_mariadb_ddltest_{version}");

    // Creating every InnoDB table with its foreign key takes tens of minutes on
    // a laptop — MariaDB is far slower at this than PostgreSQL or SQLite, which is
    // itself worth knowing (M14.22). So the default run installs a bounded
    // sample of resources, which is enough to exercise every table kind and
    // every column type, and `FHIR_MARIADB_DDL_FULL=1` installs all of them.
    let full = std::env::var("FHIR_MARIADB_DDL_FULL").is_ok();
    if !full {
        let limit = match std::env::var("FHIR_MARIADB_DDL_LIMIT") {
            Ok(value) => value
                .parse::<std::num::NonZeroUsize>()
                .expect("FHIR_MARIADB_DDL_LIMIT must be a positive integer")
                .get(),
            Err(std::env::VarError::NotPresent) => 25,
            Err(e) => panic!("FHIR_MARIADB_DDL_LIMIT: {e}"),
        };
        map.resources = map.resources.into_iter().take(limit).collect();
    }

    let statements = fhir_mariadb_map::ddl::ddl_in(&map, &schema);
    assert!(!map.resources.is_empty(), "{version}: empty resource map");
    // Each schema adds metadata, access log and countersign tables. Each
    // resource has a history table with UPDATE and DELETE guards (M3.17).
    let expected_tables = map
        .resources
        .values()
        .try_fold(3usize, |n, r| n.checked_add(r.tables.len()))
        .expect("table count overflow");
    let expected_triggers = map
        .resources
        .len()
        .checked_mul(2)
        .expect("trigger count overflow");
    drop_schema(&schema).expect("clean schema before installation");

    // Apply in batches: one enormous -e argument would exceed the client's
    // limits, and a failure mid-way should name the batch it happened in.
    let mut applied = 0usize;
    for (i, chunk) in statements.chunks(200).enumerate() {
        if let Err(e) = run_script(&script_of(chunk)) {
            if let Err(cleanup) = drop_schema(&schema) {
                panic!("{version}: batch {i} failed: {e}\ncleanup also failed: {cleanup}");
            }
            panic!("{version}: batch {i} rejected after {applied} statements:\n{e}");
        }
        applied += chunk.len();
    }

    // Prove a real schema exists rather than an empty one that quietly worked.
    let count = run(&format!(
        "SELECT count(*) FROM information_schema.tables WHERE table_schema = '{schema}'"
    ))
    .expect("count query runs");
    let tables: usize = count
        .lines()
        .last()
        .unwrap_or("0")
        .trim()
        .parse()
        .unwrap_or(0);

    // And that the triggers landed — they are the load-bearing part of M3.17.
    let trg = run(&format!(
        "SELECT count(*) FROM information_schema.triggers WHERE trigger_schema = '{schema}'"
    ))
    .expect("trigger query runs");
    let triggers: usize = trg
        .lines()
        .last()
        .unwrap_or("0")
        .trim()
        .parse()
        .unwrap_or(0);

    drop_schema(&schema).expect("remove installed schema");
    assert_eq!(tables, expected_tables, "{version}: installed table count");
    assert_eq!(
        triggers, expected_triggers,
        "{version}: history trigger count"
    );
    eprintln!(
        "{version}: {} statements, {tables} tables, {triggers} triggers ({})",
        statements.len(),
        if full { "full" } else { "sampled" }
    );
}

#[test]
fn r5_schema_installs_on_a_live_server() {
    install("r5");
}

#[test]
fn r4_schema_installs_on_a_live_server() {
    install("r4");
}

#[test]
fn r3_schema_installs_on_a_live_server() {
    install("r3");
}

#[test]
fn append_only_triggers_actually_refuse_writes() {
    if !live_inputs_available() {
        return;
    }
    let schema = "fhir_mariadb_trgtest";
    drop_schema(schema).expect("clean schema before trigger test");
    let mut setup = vec![
        format!("CREATE SCHEMA `{schema}`"),
        format!(
            "CREATE TABLE `{schema}`.`patient_history` (\
             `id` VARCHAR(64) NOT NULL, `version_id` BIGINT NOT NULL, \
             PRIMARY KEY (`id`,`version_id`)) ENGINE=InnoDB"
        ),
    ];
    setup.extend(fhir_mariadb_map::ddl::append_only_triggers(
        schema,
        "patient_history",
    ));
    setup.push(format!(
        "INSERT INTO `{schema}`.`patient_history` VALUES ('p1', 1)"
    ));
    run_script(&script_of(&setup)).expect("setup succeeds");

    // UPDATE is refused outright — there is no escape hatch.
    let e = run(&format!(
        "UPDATE `{schema}`.`patient_history` SET `version_id` = 2"
    ))
    .expect_err("UPDATE on history should have been refused");
    assert!(e.contains("append-only"), "unexpected error: {e}");

    // DELETE is refused while the session variable is unset.
    let e = run(&format!("DELETE FROM `{schema}`.`patient_history`"))
        .expect_err("DELETE on history should have been refused");
    assert!(e.contains("append-only"), "unexpected error: {e}");

    // With the variable set, the same DELETE is permitted (M3.18 erasure).
    let ok = run(&format!(
        "SET @fhir_mariadb_erasure = 'on';\n\
         DELETE FROM `{schema}`.`patient_history`;\n\
         SET @fhir_mariadb_erasure = NULL"
    ));
    drop_schema(schema).expect("remove trigger schema");
    ok.expect("erasure-flagged DELETE should be permitted");
}

#[test]
fn exact_collation_does_not_pad_trailing_spaces() {
    // The string assertions in `ddl.rs` only prove the collation is *named*.
    // This proves the property that matters: under the PAD SPACE collations
    // ('utf8mb4_bin'), 'Smith' = 'Smith ' is TRUE, which would silently widen
    // `:exact` matching and weaken primary-key identity. PostgreSQL's
    // COLLATE "C" does not pad, and neither must this.
    if !live_inputs_available() {
        return;
    }
    let ty = fhir_mariadb_map::ddl::col_sql(fhir_mariadb_map::model::ColTy::TextC);
    assert!(
        ty.contains("utf8mb4_nopad_bin"),
        "unexpected collation: {ty}"
    );

    let out = run(
        "SELECT ('Smith' COLLATE utf8mb4_nopad_bin) = ('Smith ' COLLATE utf8mb4_nopad_bin) AS padded",
    )
    .expect("collation comparison runs");
    let last = out.lines().last().unwrap_or("").trim().to_string();
    assert_eq!(
        last, "0",
        "utf8mb4_nopad_bin treated 'Smith' and 'Smith ' as equal — it pads, so it is the wrong collation"
    );
}
