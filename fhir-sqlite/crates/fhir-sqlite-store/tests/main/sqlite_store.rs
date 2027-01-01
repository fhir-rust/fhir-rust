//! The SQLite store, exercised against real databases (T64).
//!
//! Unlike the inherited PostgreSQL suites, these need no server and no
//! environment variables, so they always run. That is the point: the
//! PostgreSQL tests self-skip when a database is absent, which meant a green
//! run proved very little; here a green run proves the schema installed.

use std::sync::Arc;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;

fn relmap(version: &str) -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite-map/assets")
        .join(format!("fhir-sqlite-relmap-{version}.json.gz"));
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// Scratch path under the workspace `target/`, not `TMPDIR`, matching the
/// convention the map crate's DDL tests use.
///
/// Panics if two tests ask for the same name. They would otherwise share a
/// directory — the path keys on the process id, which every test in a binary
/// shares — and silently delete each other's database as cargo runs them in
/// parallel. That failed as three unrelated-looking assertion errors before this
/// guard existed, so the collision is worth catching by name rather than by
/// symptom.
fn scratch(name: &str) -> std::path::PathBuf {
    use std::sync::{Mutex, OnceLock};
    static TAKEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let taken = TAKEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    assert!(
        taken
            .lock()
            .expect("scratch registry")
            .insert(name.to_string()),
        "two tests both asked for the scratch name {name:?}; give each its own"
    );

    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[tokio::test]
async fn init_installs_the_full_r5_schema() {
    let Some(map) = relmap("r5") else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let dir = scratch("init-r5");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");

    assert_eq!(
        store.installed_checksum().await.expect("checksum probe"),
        None,
        "a fresh database must not claim to have a schema"
    );

    let n = store.init("test-checksum").await.expect("init");
    assert!(n > 1000, "only {n} statements applied");

    let tables = store.table_count().await.expect("table count");
    assert!(
        tables > 7000,
        "expected the full R5 schema, got {tables} tables"
    );
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("test-checksum".to_string()),
        "init must record the map checksum it installed from"
    );

    // The schema lives in its own file, named for the version, so several FHIR
    // versions can be attached to one process (M14.15).
    assert!(
        dir.join("fhir-r5.sqlite").exists(),
        "expected a per-version database file"
    );

    store.drop_schema().await.expect("drop");
    assert_eq!(
        store
            .installed_checksum()
            .await
            .expect("checksum after drop"),
        None
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn init_is_all_or_nothing() {
    // SQLite's DDL is transactional, which is why the staged-schema install
    // PostgreSQL needs is not carried over (M14.16). An install that collides
    // on an existing table must leave the schema as it was rather than
    // half-modified. The collision is arranged by removing the recorded
    // checksum, so the schema looks like an install that never finished: with
    // it recorded, a second `init` is answered before any statement (G2.5).
    let Some(map) = relmap("r3") else {
        eprintln!("skipping: no r3 relmap asset");
        return;
    };
    let dir = scratch("atomic-r3");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");

    store.init("first").await.expect("first init");
    let before = store.table_count().await.expect("count");
    let schema = store.schema().to_string();
    rusqlite::Connection::open(dir.join(format!("fhir-{schema}.sqlite")))
        .expect("open the schema file")
        .execute(
            "DELETE FROM fhir_sqlite_meta WHERE key = 'map_checksum'",
            [],
        )
        .expect("forget the checksum");
    assert_eq!(store.installed_checksum().await.expect("checksum"), None);

    let err = store
        .init("second")
        .await
        .expect_err("installing over existing tables must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("already exists") && msg.contains("installing schema"),
        "unhelpful error: {msg}"
    );

    let after = store.table_count().await.expect("count");
    assert_eq!(
        before, after,
        "a failed init changed the schema — the transaction did not roll back"
    );
    // And the checksum of the install that failed was not recorded.
    assert_eq!(store.installed_checksum().await.expect("checksum"), None);

    store.drop_schema().await.expect("drop");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `G2.5`: `init` no-ops when the installed checksum matches and refuses a
/// schema installed from a different artifact (**F-166**). A program that
/// calls `init` at every start, as tutorial 1 does, must work the second time.
#[tokio::test]
async fn init_is_a_no_op_for_the_same_artifact_and_refuses_another() {
    let Some(map) = relmap("r3") else {
        eprintln!("skipping: no r3 relmap asset");
        return;
    };
    let dir = scratch("idempotent-r3");
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, map.clone()).await.expect("open");

    assert!(store.init("first").await.expect("first init") > 0);
    let before = store.table_count().await.expect("count");

    assert_eq!(store.init("first").await.expect("the same artifact"), 0);
    // A second process, as a restarted program is.
    let reopened = SqliteStore::open(&db, map).await.expect("reopen");
    assert_eq!(reopened.init("first").await.expect("after a restart"), 0);

    let err = store
        .init("second")
        .await
        .expect_err("a different artifact must be refused");
    let msg = err.to_string();
    assert!(msg.contains("different map"), "unhelpful error: {msg}");
    assert!(!msg.contains("already exists"), "no statement ran: {msg}");

    assert_eq!(store.table_count().await.expect("count"), before);
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("first".to_string())
    );

    store.drop_schema().await.expect("drop");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn foreign_keys_are_enforced() {
    // SQLite ignores foreign keys unless asked. The child tables rely on
    // ON DELETE CASCADE to clear a resource's rows when it is rewritten, so a
    // store that forgot the pragma would silently orphan rows and only fail much
    // later, as an ordinal gap during reconstruction.
    let Some(map) = relmap("r3") else {
        eprintln!("skipping: no r3 relmap asset");
        return;
    };
    let dir = scratch("fk-r3");
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, map).await.expect("open");
    store.init("fk").await.expect("init");
    let schema = store.schema().to_string();
    drop(store);

    let conn = rusqlite::Connection::open(&db).expect("reopen");
    conn.pragma_update(None, "foreign_keys", "ON")
        .expect("pragma");
    conn.execute_batch(&format!(
        "ATTACH DATABASE '{}' AS \"{schema}\"",
        dir.join(format!("fhir-{schema}.sqlite")).display()
    ))
    .expect("attach");

    let on: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .expect("read pragma");
    assert_eq!(on, 1, "foreign keys must be enabled");

    // A child row for a resource that does not exist must be refused.
    let err = conn.execute(
        &format!(
            "INSERT INTO \"{schema}\".\"patient_name\" (\"rid\", \"ords\") VALUES ('nope', '{{1}}')"
        ),
        [],
    );
    match err {
        Err(e) => {
            let m = e.to_string().to_lowercase();
            assert!(
                m.contains("foreign key"),
                "expected a foreign-key violation, got: {e}"
            );
        }
        Ok(_) => panic!("orphan child row was accepted; ON DELETE CASCADE cannot be relied on"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wal_mode_and_durability_pragmas_are_set() {
    // WAL is what lets readers proceed during a write, which is the basis for
    // snapshot reads (M14.19); FULL synchronous is a deliberate choice for
    // health records carrying a hash chain.
    let Some(map) = relmap("r3") else {
        eprintln!("skipping: no r3 relmap asset");
        return;
    };
    let dir = scratch("pragmas");
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, map).await.expect("open");
    store.init("pragmas").await.expect("init");
    drop(store);

    let conn = rusqlite::Connection::open(&db).expect("reopen");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_lowercase(), "wal", "WAL must persist in the file");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A resource exercising the shapes that actually break: repeating elements,
/// nested repeats, a decimal whose trailing zero must survive, and a choice type.
///
/// Parsed from text rather than built with `serde_json::json!`, and that is not
/// incidental. The `json!` macro turns `9.60` into an `f64` *literal* at compile
/// time, so the trailing zero is gone before any store sees it — M3.6's
/// guarantee is about preserving what was *parsed*, and it cannot be tested with
/// a value that was never parsed. Anything constructing resources in Rust from
/// float literals has already lost the precision.
fn observation() -> serde_json::Value {
    serde_json::from_str(
        r#"{
            "resourceType": "Observation",
            "id": "obs-1",
            "status": "final",
            "code": { "coding": [
                { "system": "http://loinc.org", "code": "2339-0", "display": "Glucose" },
                { "system": "http://example.org", "code": "gluc" }
            ] },
            "valueQuantity": { "value": 9.60, "unit": "mg/dL", "system": "http://unitsofmeasure.org" },
            "note": [ { "text": "first" }, { "text": "second" } ]
        }"#,
    )
    .expect("fixture parses")
}

#[tokio::test]
async fn put_then_get_round_trips_a_resource() {
    let Some(map) = relmap("r5") else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let dir = scratch("roundtrip");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");
    store.init("rt").await.expect("init");

    let audit = fhir_sqlite_store::Audit::default();
    let src = observation();

    let put = store.put(&src, &audit).await.expect("put");
    assert_eq!(put.id, "obs-1");
    assert_eq!(put.version_id, 1);
    assert_eq!(put.kind, fhir_sqlite_store::sqlite::PutKind::Created);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("resource should exist");

    // Semantic equality, field by field, so a failure names what drifted.
    for key in ["resourceType", "id", "status"] {
        assert_eq!(got.get(key), src.get(key), "{key} differs");
    }
    assert_eq!(
        got["code"]["coding"].as_array().map(Vec::len),
        Some(2),
        "repeating coding lost entries"
    );
    assert_eq!(got["code"]["coding"][0]["code"], "2339-0");
    assert_eq!(got["code"]["coding"][1]["code"], "gluc");
    assert_eq!(
        got["note"].as_array().map(Vec::len),
        Some(2),
        "repeating note lost entries"
    );
    assert_eq!(got["note"][0]["text"], "first");
    assert_eq!(got["note"][1]["text"], "second");

    // M3.6: a decimal's original textual precision must survive round-trip.
    // 9.60 must not come back as 9.6, which is precisely what REAL storage or
    // a float-based canonical form would have done.
    let v = got["valueQuantity"]["value"].to_string();
    assert_eq!(v, "9.60", "decimal precision lost: {v}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rewrite_bumps_the_version_and_replaces_children() {
    let Some(map) = relmap("r5") else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let dir = scratch("rewrite");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");
    store.init("rw").await.expect("init");
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("v1");

    // Second version has one fewer note; the removed child row must be gone,
    // not merely shadowed. This is what ON DELETE CASCADE buys.
    let mut v2 = observation();
    v2["note"] = serde_json::json!([{ "text": "only" }]);
    let put = store.put(&v2, &audit).await.expect("v2");
    assert_eq!(put.version_id, 2);
    assert_eq!(put.kind, fhir_sqlite_store::sqlite::PutKind::Updated);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(
        got["note"].as_array().map(Vec::len),
        Some(1),
        "stale child rows survived the rewrite"
    );
    assert_eq!(got["note"][0]["text"], "only");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn history_stores_the_canonical_bytes_the_chain_signed() {
    // The point of moving canonicalization into Rust (M14.15): what is stored is
    // exactly what was hashed, so a verifier does not depend on the database's
    // JSON rendering — and the same resource yields the same preimage on every
    // engine.
    let Some(map) = relmap("r5") else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let dir = scratch("canon");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");
    store.init("canon").await.expect("init");
    let audit = fhir_sqlite_store::Audit::default();

    let src = observation();
    store.put(&src, &audit).await.expect("put");

    let stored = store
        .history_canon("Observation", "obs-1", 1)
        .await
        .expect("read history")
        .expect("history row exists");
    let expected = fhir_sqlite_map::canon::canonicalize(&src);
    assert_eq!(stored, expected, "stored bytes are not the canonical bytes");

    // Key order in the submission must not change what gets signed.
    let mut reordered = serde_json::Map::new();
    for k in [
        "note",
        "valueQuantity",
        "code",
        "status",
        "id",
        "resourceType",
    ] {
        reordered.insert(k.to_string(), src[k].clone());
    }
    assert_eq!(
        fhir_sqlite_map::canon::canonicalize(&serde_json::Value::Object(reordered)),
        expected,
        "canonical form depends on submitted key order"
    );
    // And the decimal survives into the signed bytes.
    assert!(
        stored.contains("9.60"),
        "signed bytes lost decimal precision"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Open a store on a fresh scratch database with the schema installed.
async fn fresh(name: &str, version: &str) -> Option<(std::path::PathBuf, SqliteStore)> {
    fresh_keyed(name, version, fhir_sqlite_store::chain::KeyRing::default()).await
}

/// Same, but with a key ring attached — keys live on the store now, so a keyed
/// test has to say so when it opens one rather than at each call.
async fn fresh_keyed(
    name: &str,
    version: &str,
    keys: fhir_sqlite_store::chain::KeyRing,
) -> Option<(std::path::PathBuf, SqliteStore)> {
    let map = relmap(version)?;
    let dir = scratch(name);
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open")
        .with_chain_keys(keys);
    store.init(name).await.expect("init");
    Some((dir, store))
}

#[tokio::test]
async fn history_records_every_version_and_distinguishes_create_from_update() {
    let Some((dir, store)) = fresh("history", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");

    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 2, "expected two versions");
    // Newest first.
    assert_eq!(h[0].version_id, 2);
    assert_eq!(h[1].version_id, 1);
    // The op column must tell a create from an update; inferring it from the
    // version number would be wrong for a resource recreated after deletion.
    assert_eq!(h[1].op, 'C', "first version should be a create");
    assert_eq!(h[0].op, 'U', "second version should be an update");

    // Each version's stored resource is the one submitted at the time.
    assert_eq!(h[1].resource.as_ref().unwrap()["status"], "final");
    assert_eq!(h[0].resource.as_ref().unwrap()["status"], "amended");

    // vread reaches an old version that the live tables no longer hold.
    let old = store
        .vread("Observation", "obs-1", 1)
        .await
        .expect("vread")
        .expect("version 1 exists");
    assert_eq!(old.version_id, 1);
    assert_eq!(old.op, 'C');
    assert_eq!(
        old.resource.as_ref().expect("v1 has content")["status"],
        "final"
    );
    assert!(
        store
            .vread("Observation", "obs-1", 99)
            .await
            .expect("vread")
            .is_none(),
        "a version that was never written must not be invented"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn delete_tombstones_and_keeps_history() {
    let Some((dir, store)) = fresh("delete", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("put");
    let v = store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete")
        .expect("something was deleted");
    assert_eq!(v, 2, "the tombstone is the next version");

    // Gone from the live view...
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none(),
        "deleted resource still readable"
    );
    // ...but history survives, which is what makes the deletion auditable.
    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 2);
    assert_eq!(h[0].op, 'D');
    assert!(
        h[0].resource.is_none(),
        "a tombstone must not carry resource content"
    );
    // The pre-deletion version is still retrievable.
    assert!(
        store
            .vread("Observation", "obs-1", 1)
            .await
            .expect("vread")
            .is_some()
    );

    // Deleting again is not an error, it is a no-op.
    assert!(
        store
            .delete("Observation", "obs-1", &audit)
            .await
            .expect("second delete")
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn verify_audit_accepts_an_untouched_chain() {
    let Some((dir, store)) = fresh("verify-ok", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "a chain nobody touched reported breaks: {breaks:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The chain covers who and why, not only what: a change to any audit column
/// of a history row is reported (`M3.15`, `M3.16`).
#[tokio::test]
async fn verify_audit_detects_a_change_to_any_audit_column() {
    let Some((dir, store)) = fresh_keyed("verify-envelope", "r5", test_keys("ci")).await else {
        return;
    };
    let mut audit = fhir_sqlite_store::Audit::principal("clinician-1", "test");
    audit.client = Some("10.0.0.9".into());
    audit.request_id = Some("req-7".into());
    audit.reason = Some("annual review".into());
    store.put(&observation(), &audit).await.expect("v1");
    assert!(store.verify_audit().await.expect("verify").is_empty());

    let att = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let conn = rusqlite::Connection::open(&att).expect("open attached db");
    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find the append-only update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop trigger");
    for column in ["actor", "actor_source", "client", "request_id", "reason"] {
        let was: String = conn
            .query_row(
                &format!("SELECT {column} FROM observation_history"),
                [],
                |r| r.get(0),
            )
            .expect("read");
        let set = format!("UPDATE observation_history SET {column} = ?1");
        conn.execute(&set, ["forged"]).expect("tamper");
        let breaks = store.verify_audit().await.expect("verify");
        assert!(!breaks.is_empty(), "a change to {column} went undetected");
        conn.execute(&set, [&was]).expect("restore");
        assert!(store.verify_audit().await.expect("verify").is_empty());
    }
}

#[tokio::test]
async fn verify_audit_detects_a_tampered_history_row() {
    // The whole point of the chain. Edit a stored resource behind the store's
    // back and both chains must notice — this is also what proves the canonical
    // bytes are really what the hash covers.
    let Some((dir, store)) = fresh("verify-tamper", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("v1");
    let schema = store.schema().to_string();
    assert!(store.verify_audit().await.expect("verify").is_empty());
    drop(store);

    // The append-only trigger forbids UPDATE on history, so a tamperer has to
    // disable it — which is exactly the deliberate act M3.17 is designed to make
    // visible. Simulate that here.
    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open attached db");
    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find the append-only update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop trigger");
    let n = conn
        .execute(
            "UPDATE \"observation_history\" SET \"resource\" = replace(\"resource\", '\"final\"', '\"entered-in-error\"') WHERE \"version_id\" = 1",
            [],
        )
        .expect("tamper");
    assert_eq!(n, 1, "tamper did not modify a row");
    drop(conn);

    let map = relmap("r5").expect("relmap");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("reopen");
    let breaks = store.verify_audit().await.expect("verify");

    assert!(!breaks.is_empty(), "tampering went undetected");
    // Both chains must flag it, not just one.
    let algs: std::collections::BTreeSet<&str> = breaks.iter().map(|b| b.algorithm).collect();
    assert!(
        algs.contains("sha256") && algs.contains("sha3-256"),
        "only {algs:?} noticed the change; both chains should"
    );
    for b in &breaks {
        assert_eq!(b.id, "obs-1");
        assert_eq!(b.version_id, 1);
        assert!(
            b.detail.contains("differ"),
            "unhelpful detail: {}",
            b.detail
        );
    }

    // Checkpointing is deliberately non-fatal both when it reports a verified
    // break and when the schema itself is unavailable.
    store.emit_checkpoint("tampered-history").await;
    store.drop_schema().await.expect("drop tampered schema");
    store.emit_checkpoint("missing-schema").await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn corrupt_history_json_and_links_fail_with_specific_diagnostics() {
    let Some((dir, store)) = fresh("history-corruption", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");
    let schema = store.schema().to_string();
    drop(store);

    let attached = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&attached).expect("open attached db");
    let trigger: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trigger}\""))
        .expect("drop update trigger");
    conn.execute(
        "UPDATE observation_history SET resource = '{' WHERE id='obs-1' AND version_id=1",
        [],
    )
    .expect("corrupt JSON");
    drop(conn);

    let reopen = || async {
        SqliteStore::open(dir.join("fhir.sqlite"), relmap("r5").expect("relmap"))
            .await
            .expect("reopen")
    };
    let store = reopen().await;
    assert!(
        store
            .history("Observation", "obs-1")
            .await
            .expect_err("history must reject corrupt JSON")
            .to_string()
            .contains("history 1")
    );
    assert!(
        store
            .vread("Observation", "obs-1", 1)
            .await
            .expect_err("vread must reject corrupt JSON")
            .to_string()
            .contains("version 1")
    );
    assert!(
        store
            .history_page(Some("Observation"), 10, None)
            .await
            .expect_err("history page must reject corrupt JSON")
            .to_string()
            .contains("Observation/obs-1/1")
    );
    drop(store);

    let conn = rusqlite::Connection::open(&attached).expect("reopen attached db");
    conn.execute(
        "UPDATE observation_history SET resource = ?1 WHERE id='obs-1' AND version_id=1",
        [fhir_sqlite_map::canon::canonicalize(&observation())],
    )
    .expect("repair JSON");
    conn.execute(
        "UPDATE observation_history SET prev_hash = zeroblob(32), prev_hash_sha3 = zeroblob(32) WHERE id='obs-1' AND version_id=2",
        [],
    )
    .expect("break link only");
    drop(conn);

    let store = reopen().await;
    let breaks = store.verify_audit().await.expect("verify link-only break");
    assert_eq!(breaks.len(), 2, "both digest links must report");
    assert!(
        breaks
            .iter()
            .all(|b| b.detail == "link to the previous version differs")
    );
    drop(store);

    let conn = rusqlite::Connection::open(&attached).expect("reopen attached db");
    conn.execute(
        "UPDATE observation_history SET resource = replace(resource, '\"amended\"', '\"entered-in-error\"') WHERE id='obs-1' AND version_id=2",
        [],
    )
    .expect("break content and link");
    drop(conn);
    let store = reopen().await;
    let breaks = store.verify_audit().await.expect("verify combined break");
    assert_eq!(breaks.len(), 2, "both digest chains must report");
    assert!(
        breaks
            .iter()
            .all(|b| b.detail == "row hash and link both differ")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn legacy_history_without_digest_columns_is_not_mislabeled_tampering() {
    let Some((dir, store)) = fresh("legacy-null-digests", "r5").await else {
        return;
    };
    store
        .put(&observation(), &fhir_sqlite_store::Audit::default())
        .await
        .expect("put");
    let schema = store.schema().to_string();
    drop(store);

    let attached = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&attached).expect("open attached db");
    let trigger: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trigger}\""))
        .expect("drop update trigger");
    conn.execute(
        "UPDATE observation_history SET row_hash = NULL, row_hash_sha3 = NULL WHERE id='obs-1'",
        [],
    )
    .expect("simulate a row predating digest columns");
    drop(conn);

    let store = SqliteStore::open(dir.join("fhir.sqlite"), relmap("r5").expect("relmap"))
        .await
        .expect("reopen");
    assert!(
        store.verify_audit().await.expect("verify").is_empty(),
        "absence of a historical digest is unverifiable, not evidence of a mismatch"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A throwaway key, deliberately constant: it protects nothing in a test, and a
/// generated one would make failures unreproducible.
fn test_keys(id: &str) -> fhir_sqlite_store::chain::KeyRing {
    let k = fhir_sqlite_store::chain::ChainKey::from_hex(
        id,
        "4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f",
    )
    .expect("key parses");
    fhir_sqlite_store::chain::KeyRing::new(vec![k])
}

async fn record_recovery_checkpoint(store: &SqliteStore, path: &std::path::Path) {
    use tracing::instrument::WithSubscriber;

    let log = std::fs::File::create(path).expect("checkpoint log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || log.try_clone().expect("clone checkpoint log"))
        .finish();
    store
        .emit_checkpoint("recovery-drill")
        .with_subscriber(subscriber)
        .await;
}

#[tokio::test]
async fn sqlite_backup_restores_full_r5_with_keyed_history() {
    use std::{fs, time::Instant};

    let map = Arc::new(RelMap::bundled("r5").expect("bundled R5 map"));
    let dir = scratch("restore-r5");
    let source = dir.join("source");
    let backup = dir.join("backup");
    let restored_dir = dir.join("restored");
    let checksum = "recovery-r5";
    let store = SqliteStore::open(source.join("fhir.sqlite"), map.clone())
        .await
        .expect("open source")
        .with_chain_keys(test_keys("recovery"));
    store.init(checksum).await.expect("install full R5 schema");

    let first = observation();
    let mut second = first.clone();
    second["status"] = serde_json::json!("amended");
    let audit = fhir_sqlite_store::Audit::principal("recovery-reader", "test")
        .with_request_id(Some("recovery-read-v2".into()));
    assert_eq!(
        store.put(&first, &audit).await.expect("create").version_id,
        1
    );
    assert_eq!(
        store.put(&second, &audit).await.expect("update").version_id,
        2
    );
    store
        .log_access(&fhir_sqlite_store::AccessRecord {
            audit: audit.clone(),
            interaction: "read".into(),
            rtype: Some("Observation".into()),
            id: Some("obs-1".into()),
            version_id: Some(2),
            outcome: "ok".into(),
            result_count: Some(1),
        })
        .await
        .expect("record disclosure");
    let expected_checkpoint = dir.join("before.log");
    record_recovery_checkpoint(&store, &expected_checkpoint).await;

    // Hold the recovery point between version 2 and the later deletion
    // while SQLite takes a separate snapshot of each database file.
    fs::create_dir(&backup).expect("backup directory");
    let files = ["fhir.sqlite", "fhir-r5.sqlite"];
    let mut backup_bytes = 0;
    for file in files {
        let snapshot = backup.join(file);
        let conn = rusqlite::Connection::open_with_flags(
            source.join(file),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open snapshot source");
        conn.execute("VACUUM INTO ?1", [snapshot.to_str().expect("UTF-8 path")])
            .expect("snapshot database");
        backup_bytes += fs::metadata(snapshot).expect("snapshot metadata").len();
    }
    assert_eq!(
        store
            .delete("Observation", "obs-1", &audit)
            .await
            .expect("later delete"),
        Some(3)
    );
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("read source")
            .is_none()
    );
    drop(store);

    let start = Instant::now();
    fs::create_dir(&restored_dir).expect("fresh restore directory");
    for file in files {
        fs::copy(backup.join(file), restored_dir.join(file)).expect("restore snapshot file");
    }
    let restored_path = restored_dir.join("fhir.sqlite");
    let restored = SqliteStore::open(&restored_path, map.clone())
        .await
        .expect("open restored store")
        .with_chain_keys(test_keys("recovery"));
    assert_eq!(
        restored
            .get("Observation", "obs-1")
            .await
            .expect("restored resource"),
        Some(second)
    );
    let restore_time = start.elapsed();

    assert_eq!(
        restored
            .installed_checksum()
            .await
            .expect("restored checksum")
            .as_deref(),
        Some(checksum)
    );
    let history = restored
        .history("Observation", "obs-1")
        .await
        .expect("restored history");
    assert_eq!(
        history
            .iter()
            .map(|entry| entry.version_id)
            .collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(history[1].resource.as_ref(), Some(&first));

    let disclosure = restored
        .access_log_for("Observation", "obs-1")
        .await
        .expect("restored disclosure");
    let [record] = disclosure.as_slice() else {
        panic!("expected one restored disclosure, got {disclosure:?}");
    };
    assert_eq!(record.audit, audit);
    assert_eq!(record.interaction, "read");
    assert_eq!(record.rtype.as_deref(), Some("Observation"));
    assert_eq!(record.id.as_deref(), Some("obs-1"));
    assert_eq!(record.version_id, Some(2));
    assert_eq!(record.outcome, "ok");
    assert_eq!(record.result_count, Some(1));
    assert!(
        restored
            .verify_audit()
            .await
            .expect("verify restored chain")
            .is_empty()
    );

    let restored_checkpoint = dir.join("restored.log");
    record_recovery_checkpoint(&restored, &restored_checkpoint).await;
    let expected = fs::read_to_string(expected_checkpoint).expect("read retained checkpoint");
    assert!(expected.contains("audit_checkpoint: chain checkpoint: verified"));
    assert!(expected.contains("keyed=true"));
    assert_eq!(
        fs::read_to_string(restored_checkpoint).expect("read restored checkpoint"),
        expected
    );
    drop(restored);

    // An empty verdict with the right key alone would also pass for unsigned
    // rows. The same key ID with different key material must flag both tags.
    let wrong_key = fhir_sqlite_store::chain::ChainKey::from_hex("recovery", &"a1".repeat(32))
        .expect("wrong key parses");
    let wrong_keys = fhir_sqlite_store::chain::KeyRing::new(vec![wrong_key]);
    let with_wrong_key = SqliteStore::open(&restored_path, map)
        .await
        .expect("open restored store for negative control")
        .with_chain_keys(wrong_keys);
    let breaks = with_wrong_key
        .verify_audit()
        .await
        .expect("wrong-key verdict");
    let mut versions = breaks
        .iter()
        .map(|b| {
            assert_eq!(
                (b.rtype.as_str(), b.id.as_str(), b.algorithm),
                ("Observation", "obs-1", "hmac-sha256")
            );
            b.version_id
        })
        .collect::<Vec<_>>();
    versions.sort_unstable();
    assert_eq!(versions, [1, 2]);

    eprintln!(
        "SQLite {}: {backup_bytes} bytes across two snapshot files, restored through first resource read in {restore_time:?}",
        rusqlite::version()
    );
    drop(with_wrong_key);
    fs::remove_dir_all(dir).expect("remove recovery drill files");
}

#[tokio::test]
async fn keyed_tags_are_written_and_verified() {
    let Some((dir, store)) = fresh_keyed("mac-ok", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("put");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");

    let breaks = store.verify_audit().await.expect("verify");
    assert!(breaks.is_empty(), "keyed chain reported breaks: {breaks:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_tampered_keyed_row_fails_its_tag_too() {
    // Before this, the MAC was written but never re-verified, so a keyed
    // deployment got strictly less checking than an unkeyed one — the tag was
    // decorative. This asserts it now carries weight.
    let Some((dir, store)) = fresh_keyed("mac-tamper", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    let schema = store.schema().to_string();
    drop(store);

    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open");
    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [], |r| r.get(0),
        )
        .expect("find trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop trigger");
    conn.execute(
        "UPDATE \"observation_history\" SET \"actor\" = 'someone-else' WHERE \"version_id\" = 1",
        [],
    )
    .expect("tamper");
    drop(conn);

    let map = relmap("r5").expect("relmap");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("reopen")
        .with_chain_keys(test_keys("ci"));
    let breaks = store.verify_audit().await.expect("verify");

    let algs: std::collections::BTreeSet<&str> = breaks.iter().map(|b| b.algorithm).collect();
    assert!(
        algs.contains("hmac-sha256"),
        "the keyed tag did not notice the change; saw {algs:?}"
    );
    // The hash chains cover the actor too, so they should also object — the tag
    // is defence in depth, not the only check.
    assert!(
        algs.contains("sha256"),
        "hash chain missed it; saw {algs:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rows_signed_with_an_unheld_key_are_not_called_tampering() {
    // "I cannot check this" and "this was altered" are different claims. A store
    // verifying with the wrong key must say nothing rather than cry wolf, or
    // operators learn to ignore the report.
    //
    // Keys live on the store now, so testing a *different* verifier means
    // reopening with a different ring — verifying through the same handle would
    // only ever use the key that signed, which proves nothing.
    let Some((dir, store)) = fresh_keyed("mac-unheld", "r5", test_keys("original")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    drop(store);

    let db = dir.join("fhir.sqlite");

    // A ring holding a different key id cannot verify those rows, and must not
    // pretend the rows are broken.
    let map = relmap("r5").expect("relmap");
    let other = SqliteStore::open(&db, map)
        .await
        .expect("reopen")
        .with_chain_keys(test_keys("someone-elses"));
    let breaks = other.verify_audit().await.expect("verify");
    assert!(
        !breaks.iter().any(|b| b.algorithm == "hmac-sha256"),
        "rows signed by a key we do not hold were reported as tampering: {breaks:?}"
    );
    drop(other);

    // An empty ring behaves the same way: silence, not accusation.
    let map = relmap("r5").expect("relmap");
    let unkeyed = SqliteStore::open(&db, map).await.expect("reopen");
    let breaks = unkeyed.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "verifying without keys reported breaks: {breaks:?}"
    );
    drop(unkeyed);

    // And the key that did sign them still verifies, so the rows really are
    // sound — without this the test would pass just as well on garbage.
    let map = relmap("r5").expect("relmap");
    let right = SqliteStore::open(&db, map)
        .await
        .expect("reopen")
        .with_chain_keys(test_keys("original"));
    assert!(
        right.verify_audit().await.expect("verify").is_empty(),
        "the signing key could not verify its own rows"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An Observation with a given id, status, LOINC code and numeric value.
fn obs(id: &str, status: &str, code: &str, value: &str) -> serde_json::Value {
    serde_json::from_str(&format!(
        r#"{{
            "resourceType": "Observation",
            "id": "{id}",
            "status": "{status}",
            "code": {{ "coding": [ {{ "system": "http://loinc.org", "code": "{code}" }} ] }},
            "valueQuantity": {{ "value": {value}, "unit": "mg/dL" }}
        }}"#
    ))
    .expect("fixture parses")
}

/// Seed three Observations into a database of this test's own.
///
/// The name is a parameter, not a constant: `scratch` keys on the process id,
/// which every test in a binary shares, so two tests asking for the same scratch
/// name delete each other's database the moment cargo runs them in parallel.
async fn seeded(name: &str) -> Option<(std::path::PathBuf, SqliteStore)> {
    let (dir, store) = fresh(name, "r5").await?;
    let audit = fhir_sqlite_store::Audit::default();
    for (id, status, code, value) in [
        ("a", "final", "2339-0", "9"),
        ("b", "final", "2339-0", "10"),
        ("c", "amended", "1234-5", "100"),
    ] {
        store
            .put(&obs(id, status, code, value), &audit)
            .await
            .expect("seed");
    }
    Some((dir, store))
}

#[tokio::test]
async fn search_by_token_and_by_id() {
    let Some((dir, store)) = seeded("search-token").await else {
        return;
    };
    let p = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];

    let r = store
        .search_full("Observation", &p("status", "final"), 10, 0, &[], true)
        .await
        .expect("search");
    assert_eq!(r.ids, vec!["a", "b"], "token search returned {:?}", r.ids);
    assert_eq!(r.total, Some(2), "_total should count matches");

    // A token with a system qualifier.
    let r = store
        .search_full(
            "Observation",
            &p("code", "http://loinc.org|1234-5"),
            10,
            0,
            &[],
            false,
        )
        .await
        .expect("search");
    assert_eq!(r.ids, vec!["c"]);

    // _id, and a comma list meaning OR.
    let r = store
        .search_full("Observation", &p("_id", "a,c"), 10, 0, &[], false)
        .await
        .expect("search");
    assert_eq!(r.ids, vec!["a", "c"]);

    // No match is an empty page, not an error.
    let r = store
        .search_full("Observation", &p("status", "cancelled"), 10, 0, &[], true)
        .await
        .expect("search");
    assert!(r.ids.is_empty());
    assert_eq!(r.total, Some(0));

    let _ = std::fs::remove_dir_all(&dir);
}

/// `active=true` — FHIR's own boolean-token spelling — must find a
/// `Patient.active` that is `true`. `active` binds as SQLite `INTEGER`
/// (`ColTy::Bool`), and a bound TEXT parameter only gets SQLite's NUMERIC
/// affinity conversion when it *looks like* a number: `"1"` does, `"true"`
/// does not. Binding the literal word compared the TEXT value `'true'`
/// against the INTEGER `1` and never matched, silently returning zero
/// rows — found live, not by reading the code, while verifying this port's
/// book against real behavior.
#[tokio::test]
async fn boolean_token_search_finds_a_true_value() {
    let Some((dir, store)) = fresh("search-bool-token", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let patient = serde_json::json!({
        "resourceType": "Patient",
        "id": "example",
        "active": true
    });
    store.put(&patient, &audit).await.expect("put");

    let p = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
    let r = store
        .search_full("Patient", &p("active", "true"), 10, 0, &[], false)
        .await
        .expect("search");
    assert_eq!(
        r.ids,
        vec!["example"],
        "active=true must match a true value"
    );

    let r = store
        .search_full("Patient", &p("active", "false"), 10, 0, &[], false)
        .await
        .expect("search");
    assert!(r.ids.is_empty(), "active=false must not match a true value");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn numeric_search_compares_arithmetically_not_lexicographically() {
    // The case that makes this worth a test: values are stored as their exact
    // lexical form, because M3.6 requires that to survive round-trip. Compared
    // as text, "9" > "10" and "100" < "9" — so `gt9` would miss 10 and 100.
    // Only an explicit numeric comparison gets this right.
    let Some((dir, store)) = seeded("search-numeric").await else {
        return;
    };
    let p = |v: &str| vec![("value-quantity".to_string(), v.to_string())];

    let r = store
        .search_full("Observation", &p("gt9"), 10, 0, &[], false)
        .await
        .expect("search");
    let mut got = r.ids.clone();
    got.sort();
    assert_eq!(
        got,
        vec!["b", "c"],
        "gt9 should match 10 and 100, got {:?} — this is the lexicographic bug",
        r.ids
    );

    let r = store
        .search_full("Observation", &p("lt50"), 10, 0, &[], false)
        .await
        .expect("search");
    let mut got = r.ids.clone();
    got.sort();
    assert_eq!(got, vec!["a", "b"], "lt50 should match 9 and 10");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn paging_and_total_are_independent() {
    let Some((dir, store)) = seeded("search-paging").await else {
        return;
    };
    // _total counts every match; the page is bounded by _count/_offset. A count
    // that shrank with the page would make paging impossible to drive.
    let first = store
        .search_full("Observation", &[], 2, 0, &[], true)
        .await
        .expect("page 1");
    assert_eq!(first.ids.len(), 2);
    assert_eq!(first.total, Some(3), "total must ignore paging");

    let second = store
        .search_full("Observation", &[], 2, 2, &[], true)
        .await
        .expect("page 2");
    assert_eq!(second.ids.len(), 1);
    assert_eq!(second.total, Some(3));

    // The two pages together cover the set exactly once.
    let mut all: Vec<String> = first.ids.into_iter().chain(second.ids).collect();
    all.sort();
    assert_eq!(all, vec!["a", "b", "c"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn search_values_are_bound_never_interpolated() {
    // The fuzz invariant the PostgreSQL original protects: an attacker-supplied
    // value must reach the database as a parameter, never as SQL text.
    let Some(map) = relmap("r5") else {
        return;
    };
    let rm = map.resources.get("Observation").expect("Observation");
    let nasty = "'; DROP TABLE patient; --";
    let q = fhir_sqlite_store::sqlite_search::build_search_sql(
        &map,
        rm,
        &[("status".to_string(), nasty.to_string())],
        10,
        0,
        &[],
        None,
    )
    .expect("build");

    assert!(
        !q.sql.contains("DROP TABLE"),
        "attacker value was interpolated into SQL:\n{}",
        q.sql
    );
    assert!(
        q.binds.iter().any(|b| b.contains("DROP TABLE")),
        "attacker value did not reach the binds"
    );
    // And the emitted SQL is SQLite's dialect, not the one it was forked from.
    assert!(
        !q.sql.contains("::text"),
        "PostgreSQL cast survived: {}",
        q.sql
    );
    assert!(!q.sql.contains("ILIKE"), "ILIKE survived: {}", q.sql);
    assert!(q.sql.contains('?'), "no bound placeholders: {}", q.sql);
}

#[tokio::test]
async fn disclosures_are_logged() {
    let Some((dir, store)) = fresh("access-log", "r5").await else {
        return;
    };
    assert_eq!(store.access_log_len().await.expect("len"), 0);

    let rec = fhir_sqlite_store::AccessRecord {
        audit: fhir_sqlite_store::Audit {
            actor: "dr-who".into(),
            actor_source: Some("header:X-Fhir-Sqlite-Principal".into()),
            client: Some("10.0.0.1".into()),
            request_id: Some("req-1".into()),
            reason: Some("treatment".into()),
        },
        interaction: "read".into(),
        rtype: Some("Observation".into()),
        id: Some("obs-1".into()),
        version_id: Some(1),
        outcome: "ok".into(),
        result_count: Some(1),
    };
    store.log_access(&rec).await.expect("log");
    // A read that found nothing is still a disclosure attempt worth recording.
    let mut miss = rec.clone();
    miss.outcome = "not-found".into();
    miss.result_count = Some(0);
    store.log_access(&miss).await.expect("log miss");

    assert_eq!(store.access_log_len().await.expect("len"), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn server_surface_preserves_reference_conditional_and_audit_semantics() {
    let Some((dir, store)) = fresh("server-surface", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    assert_eq!(store.schema(), "r5");
    assert_eq!(store.map().fhir_version, "5.0.0");
    assert_eq!(store.path(), dir.join("fhir.sqlite"));
    assert_eq!(store.chain_key_id(), None);
    store.ping().await.expect("readiness query");

    let patient = serde_json::json!({
        "resourceType": "Patient",
        "id": "pat-1",
        "active": true,
        "name": [{"family": "Surface"}]
    });
    let mut first = observation();
    first["subject"] = serde_json::json!({"reference": "Patient/pat-1"});
    let mut second = observation();
    second["id"] = serde_json::json!("obs-2");
    second["subject"] = serde_json::json!({"reference": "Patient/pat-1"});

    store.put(&patient, &audit).await.expect("patient");
    store.put(&first, &audit).await.expect("first observation");
    store
        .put(&second, &audit)
        .await
        .expect("second observation");

    let got = store
        .get_versioned("Observation", "obs-1")
        .await
        .expect("versioned read")
        .expect("present");
    assert_eq!(got.version_id, 1);
    assert_eq!(got.resource["subject"]["reference"], "Patient/pat-1");
    assert!(
        store
            .get_versioned("Observation", "absent")
            .await
            .expect("missing versioned read")
            .is_none()
    );

    let refs = store
        .refs_of("Observation", &["obs-1".into(), "obs-2".into()], "subject")
        .await
        .expect("subject references");
    assert_eq!(refs, [("Patient".into(), "pat-1".into())]);
    assert!(
        store
            .refs_of("Observation", &[], "subject")
            .await
            .expect("empty reference input")
            .is_empty()
    );
    assert!(
        store
            .refs_of("Observation", &["obs-1".into()], "status")
            .await
            .expect("non-reference search target")
            .is_empty()
    );
    assert!(
        store
            .refs_of("Unknown", &["obs-1".into()], "subject")
            .await
            .is_err()
    );
    assert!(
        store
            .refs_of("Observation", &["obs-1".into()], "unknown")
            .await
            .is_err()
    );

    assert_eq!(
        store
            .conditional_delete_audited("Observation", &[("_id".into(), "absent".into())], &audit,)
            .await
            .expect("no-match conditional delete"),
        fhir_sqlite_store::CondDelete::NoMatch
    );
    assert_eq!(
        store
            .conditional_delete_audited(
                "Observation",
                &[("status".into(), "final".into())],
                &audit,
            )
            .await
            .expect("multiple conditional delete"),
        fhir_sqlite_store::CondDelete::Multiple
    );
    assert_eq!(
        store
            .conditional_delete_audited("Observation", &[("_id".into(), "obs-1".into())], &audit,)
            .await
            .expect("single conditional delete"),
        fhir_sqlite_store::CondDelete::Deleted
    );
    assert!(
        store
            .get_versioned("Observation", "obs-1")
            .await
            .expect("deleted versioned read")
            .is_none()
    );

    let missing = serde_json::json!({"resourceType": "Patient", "id": "never-stored"});
    let err = store
        .put_audited(&missing, Some(4), &audit)
        .await
        .expect_err("If-Match cannot create a missing resource");
    assert!(matches!(
        err,
        fhir_sqlite_store::StoreError::Conflict {
            expected: 4,
            found: 0
        }
    ));
    let malformed = serde_json::json!({"id": "no-type"});
    assert!(
        store
            .put_audited(&malformed, Some(1), &audit)
            .await
            .expect_err("guarded write needs resourceType")
            .to_string()
            .contains("resourceType")
    );

    let disclosure = fhir_sqlite_store::AccessRecord {
        audit: fhir_sqlite_store::Audit {
            actor: "coverage-clinician".into(),
            actor_source: Some("test".into()),
            client: Some("127.0.0.1".into()),
            request_id: Some("surface-1".into()),
            reason: Some("treatment".into()),
        },
        interaction: "read".into(),
        rtype: Some("Patient".into()),
        id: Some("pat-1".into()),
        version_id: Some(1),
        outcome: "ok".into(),
        result_count: Some(1),
    };
    let mut later = disclosure.clone();
    later.audit.request_id = Some("surface-2".into());
    later.interaction = "vread".into();
    store
        .log_access_batch(&[disclosure, later])
        .await
        .expect("batch disclosure");
    let log = store
        .access_log_for("Patient", "pat-1")
        .await
        .expect("resource disclosure log");
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].audit.request_id.as_deref(), Some("surface-2"));
    assert_eq!(log[0].audit.actor, "coverage-clinician");
    assert_eq!(log[0].interaction, "vread");
    assert_eq!(log[0].audit.reason.as_deref(), Some("treatment"));

    assert!(
        store
            .transact_audited(&[], &audit)
            .await
            .expect("empty transaction")
            .is_empty()
    );
    store.emit_checkpoint("server-surface").await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn server_surface_rejects_unknown_and_malformed_requests_explicitly() {
    let Some((dir, store)) = fresh("surface-errors", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    for result in [
        store.get("Missing", "id").await.map(|_| ()),
        store.history("Missing", "id").await.map(|_| ()),
        store.vread("Missing", "id", 1).await.map(|_| ()),
        store.delete("Missing", "id", &audit).await.map(|_| ()),
        store.purge("Missing", "id", &audit).await.map(|_| ()),
        store.status("Missing", "id").await.map(|_| ()),
        store.search("Missing", &[], 10, 0).await.map(|_| ()),
        store.refs_of("Missing", &[], "subject").await.map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(fhir_sqlite_store::StoreError::Unsupported(_))),
            "unknown resource types must be rejected explicitly: {result:?}"
        );
    }

    for resource in [
        serde_json::json!({"id": "missing-type"}),
        serde_json::json!({"resourceType": "Patient"}),
        serde_json::json!({"resourceType": "Missing", "id": "x"}),
    ] {
        assert!(store.put(&resource, &audit).await.is_err(), "{resource}");
    }

    assert!(
        store
            .put_audited(
                &serde_json::json!({"resourceType": "Patient"}),
                Some(1),
                &audit,
            )
            .await
            .expect_err("guarded write needs an id")
            .to_string()
            .contains("id")
    );
    assert!(
        store
            .refs_of("Patient", &[], "missing")
            .await
            .expect_err("unknown include parameter")
            .to_string()
            .contains("_include")
    );
    assert!(
        store
            .refs_of("Observation", &[], "value-canonical")
            .await
            .expect_err("targetless include parameter")
            .to_string()
            .contains("no reference targets")
    );
    assert!(
        store
            .refs_of("Patient", &[], "general-practitioner")
            .await
            .expect("an empty id set is a valid empty include")
            .is_empty()
    );

    store.put(&observation(), &audit).await.expect("create");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");
    assert!(matches!(
        store.put_audited(&observation(), Some(1), &audit).await,
        Err(fhir_sqlite_store::StoreError::Conflict {
            expected: 1,
            found: 2
        })
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn purge_erases_history_and_leaves_a_verifiable_hole() {
    let Some((dir, store)) = fresh_keyed("purge", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");
    assert_eq!(
        store
            .history("Observation", "obs-1")
            .await
            .expect("h")
            .len(),
        2
    );

    let report = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 2, "both versions should be gone");

    // The resource is unreadable and its old versions are unrecoverable...
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none()
    );
    assert!(
        store
            .vread("Observation", "obs-1", 1)
            .await
            .expect("vread")
            .is_none(),
        "an erased version must not still be readable"
    );

    // ...but the erasure left a record that it happened. A hole you can see is
    // the whole point: silence would be indistinguishable from never existing.
    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 1, "expected exactly the tombstone");
    assert_eq!(h[0].op, 'X');
    assert!(h[0].resource.is_none(), "a tombstone must carry no content");
    assert_eq!(h[0].version_id, 3, "the tombstone continues the numbering");

    // And the chain still verifies: a lawful erasure is not tampering.
    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "a lawful erasure was reported as tampering: {breaks:?}"
    );

    // Purging something unknown is a no-op, not an error.
    let again = store
        .purge("Observation", "nobody", &audit)
        .await
        .expect("purge missing");
    assert!(!again.existed);
    assert_eq!(again.versions_erased, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn history_cannot_be_deleted_without_the_erasure_flag() {
    // The flag is what separates a sanctioned erasure from a stray DELETE. This
    // asserts the trigger is doing that work at the store's own schema, not just
    // in the DDL unit tests.
    let Some((dir, store)) = fresh("erasure-flag", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    let schema = store.schema().to_string();
    drop(store);

    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open");

    let err = conn
        .execute(
            "DELETE FROM \"observation_history\" WHERE \"id\" = 'obs-1'",
            [],
        )
        .expect_err("history delete should be refused without the flag");
    assert!(
        err.to_string().contains("append-only"),
        "unexpected error: {err}"
    );

    // With the flag row present the same delete is permitted — and the flag is
    // an ordinary row, so it rolls back with a failed transaction rather than
    // leaking permission the way a session variable would.
    conn.execute(
        "INSERT INTO \"fhir_sqlite_erasure\" (\"token\") VALUES ('t')",
        [],
    )
    .expect("set flag");
    let n = conn
        .execute(
            "DELETE FROM \"observation_history\" WHERE \"id\" = 'obs-1'",
            [],
        )
        .expect("flagged delete should be permitted");
    assert_eq!(n, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_tampered_erasure_tombstone_is_caught() {
    // Backs the claim that verifying the MAC against the row's stored prev_hash
    // buys real coverage: the tombstone is the only surviving evidence that an
    // erasure happened, so forging one must not be free.
    let Some((dir, store)) = fresh_keyed("tomb-tamper", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(store.verify_audit().await.expect("verify").is_empty());
    let schema = store.schema().to_string();
    drop(store);

    // Rewrite who did the erasing — the single most attractive edit on a
    // tombstone, since it is the only remaining record of responsibility.
    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open");
    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [], |r| r.get(0),
        )
        .expect("find trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop trigger");
    conn.execute(
        "UPDATE \"observation_history\" SET \"actor\" = 'not-me' WHERE \"op\" = 'X'",
        [],
    )
    .expect("tamper");
    drop(conn);

    let map = relmap("r5").expect("relmap");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("reopen")
        .with_chain_keys(test_keys("ci"));
    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.iter().any(|b| b.algorithm == "hmac-sha256"),
        "a forged tombstone went unnoticed: {breaks:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn status_distinguishes_live_deleted_and_unknown() {
    // These are three different HTTP answers — 200, 410 Gone, 404 — and
    // collapsing the last two would tell a caller that a record it once held
    // never existed.
    let Some((dir, store)) = fresh("status", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    use fhir_sqlite_store::ResourceStatus as S;

    assert!(matches!(
        store.status("Observation", "obs-1").await.expect("status"),
        S::Unknown
    ));

    store.put(&observation(), &audit).await.expect("put");
    assert!(matches!(
        store.status("Observation", "obs-1").await.expect("status"),
        S::Active(1)
    ));

    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");
    match store.status("Observation", "obs-1").await.expect("status") {
        S::Deleted(v) => assert_eq!(v, 2, "deleted status should name the tombstone version"),
        other => panic!("expected Deleted, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn if_match_refuses_a_stale_write() {
    // Optimistic concurrency. Without this a client that read v1, thought about
    // it, and wrote back would silently discard whatever landed in between.
    let Some((dir, store)) = fresh("if-match", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();

    let first = store
        .put_audited(&observation(), None, &audit)
        .await
        .expect("create");
    assert!(first.created);
    assert_eq!(first.version_id, 1);

    // Someone else writes v2.
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");

    // Our write, still believing v1, must be refused rather than clobbering it.
    let err = store
        .put_audited(&observation(), Some(1), &audit)
        .await
        .expect_err("stale write should be refused");
    assert!(
        matches!(
            err,
            fhir_sqlite_store::StoreError::Conflict {
                expected: 1,
                found: 2
            }
        ),
        "unexpected error: {err:?}"
    );

    // Naming the current version lets it through.
    let ok = store
        .put_audited(&observation(), Some(2), &audit)
        .await
        .expect("current-version write");
    assert!(!ok.created);
    assert_eq!(ok.version_id, 3);

    // And the resource still exists exactly once at the new version.
    assert!(matches!(
        store.status("Observation", "obs-1").await.expect("status"),
        fhir_sqlite_store::ResourceStatus::Active(3)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn get_all_preserves_order_and_absence() {
    // The caller is resolving _include targets and needs to know *which* ones
    // were missing, so a shorter list would lose the association.
    let Some((dir, store)) = seeded("get-all").await else {
        return;
    };
    let want = vec![
        ("Observation".to_string(), "a".to_string()),
        ("Observation".to_string(), "nope".to_string()),
        ("Observation".to_string(), "c".to_string()),
    ];
    let got = store.get_all(&want).await.expect("get_all");
    assert_eq!(got.len(), 3, "absence must hold its place");
    assert!(got[0].is_some());
    assert!(got[1].is_none(), "a missing id must be None in place");
    assert!(got[2].is_some());
    assert_eq!(got[0].as_ref().unwrap().version_id, 1);
    assert_eq!(got[2].as_ref().unwrap().resource["id"], "c");

    store.ping().await.expect("ping");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn vread_distinguishes_a_deleted_version_from_a_missing_one() {
    // 410 Gone and 404 are different answers, and the caller can only tell them
    // apart if vread reports the deletion rather than simply finding nothing.
    let Some((dir, store)) = fresh("vread-shapes", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");

    let v1 = store
        .vread("Observation", "obs-1", 1)
        .await
        .expect("vread")
        .expect("v1");
    assert_eq!(v1.op, 'C');
    assert!(v1.resource.is_some());

    let v2 = store
        .vread("Observation", "obs-1", 2)
        .await
        .expect("vread")
        .expect("v2 is the deletion");
    assert_eq!(v2.op, 'D');
    assert!(
        v2.resource.is_none(),
        "a deletion carries no content, and that is how it is recognised"
    );

    assert!(
        store
            .vread("Observation", "obs-1", 9)
            .await
            .expect("vread")
            .is_none(),
        "a version that was never written must not be invented"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Asking whether a schema is installed must not create its file. A server
/// probing r3, r4 and r5 left two empty databases beside the real one.
#[tokio::test]
async fn asking_for_the_installed_checksum_creates_no_file() {
    let Some(map) = relmap("r5") else {
        return;
    };
    let dir = scratch("probe-no-file");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open");
    let before: Vec<_> = std::fs::read_dir(&dir).expect("dir").flatten().collect();
    assert_eq!(store.installed_checksum().await.expect("probe"), None);
    let after: Vec<_> = std::fs::read_dir(&dir)
        .expect("dir")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(
        after.len(),
        before.len(),
        "the probe left a file: {after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|n| n.to_string_lossy().contains("-r5.sqlite")),
        "{after:?}"
    );
    // And the store still installs afterwards.
    assert!(store.init("probe").await.expect("init") > 0);
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("probe")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// P6.3c, audit F-171. SQLite reads `LIMIT -1` as "no limit", so a caller
/// passing an unchecked count through got every row of the type.
#[tokio::test]
async fn search_refuses_a_negative_count_or_offset() {
    use fhir_sqlite_store::StoreError;
    let Some((dir, store)) = fresh("negative-page", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    for id in ["a", "b", "c"] {
        let p = serde_json::json!({"resourceType": "Patient", "id": id});
        store.put(&p, &audit).await.expect("put");
    }
    for (count, offset) in [(-1, 0), (10, -1), (i64::MIN, 0)] {
        let err = store
            .search("Patient", &[], count, offset)
            .await
            .expect_err("negative paging is refused");
        assert!(
            matches!(&err, StoreError::Unsupported(m) if m.contains("must not be negative")),
            "{count} {offset}: {err:?}"
        );
    }
    // Zero is a valid count: it asks for no ids, and gets none.
    assert!(
        store
            .search("Patient", &[], 0, 0)
            .await
            .expect("zero")
            .is_empty()
    );
    assert_eq!(
        store.search("Patient", &[], 2, 1).await.expect("page"),
        ["b", "c"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// H5.4e, audit F-170. Nothing matches the criteria, but the body carries an
/// id that is already someone's record. Until 0.6.13 this replaced that record
/// and answered `Created`.
#[tokio::test]
async fn conditional_create_never_replaces_an_existing_id() {
    use fhir_sqlite_store::{CondCreate, StoreError};
    let Some((dir, store)) = fresh("conditional-id", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let first = serde_json::json!({
        "resourceType": "Patient", "id": "p1", "name": [{"family": "Okafor"}]
    });
    store.put(&first, &audit).await.expect("first");

    let other = serde_json::json!({
        "resourceType": "Patient", "id": "p1", "name": [{"family": "Lindqvist"}]
    });
    let criteria = vec![("family".to_string(), "lindqvist".to_string())];
    let err = store
        .conditional_create_audited("Patient", &criteria, &other, &audit)
        .await
        .expect_err("a create must not replace p1");
    assert!(
        matches!(
            err,
            StoreError::Conflict {
                expected: 0,
                found: 1
            }
        ),
        "{err:?}"
    );
    assert_eq!(store.get("Patient", "p1").await.expect("get"), Some(first));
    assert_eq!(
        store.history("Patient", "p1").await.expect("history").len(),
        1
    );

    // H5.4e (owner decision 2026-12-16): a deleted id has no active current
    // row, so expected_version = 0 / conditional_create recreates it at v3
    // while preserving the prior creation and deletion history.
    store.delete("Patient", "p1", &audit).await.expect("delete");
    match store
        .conditional_create_audited("Patient", &criteria, &other, &audit)
        .await
        .expect("recreate deleted id")
    {
        CondCreate::Created(p) => {
            assert_eq!(p.id, "p1");
            assert_eq!(p.version_id, 3);
            assert!(p.created);
        }
        other => panic!("expected Created, got {other:?}"),
    }
    assert_eq!(
        store.get("Patient", "p1").await.expect("get"),
        Some(other.clone())
    );
    assert_eq!(
        store.history("Patient", "p1").await.expect("history").len(),
        3
    );

    // Now `p1` is active again with family=Lindqvist, so a conditional create
    // with `family=lindqvist` returns Existing("p1"), while an unmatched
    // criterion creates `p2` at v1.
    let mut fresh_id = other.clone();
    fresh_id["id"] = serde_json::json!("p2");
    match store
        .conditional_create_audited("Patient", &criteria, &fresh_id, &audit)
        .await
        .expect("matches recreated p1")
    {
        CondCreate::Existing(id) => assert_eq!(id, "p1"),
        other => panic!("expected Existing(\"p1\"), got {other:?}"),
    }
    fresh_id["name"][0]["family"] = serde_json::json!("Muller");
    let muller = vec![("family".to_string(), "muller".to_string())];
    match store
        .conditional_create_audited("Patient", &muller, &fresh_id, &audit)
        .await
        .expect("p2")
    {
        CondCreate::Created(p) => assert_eq!(p.version_id, 1),
        other => panic!("expected Created, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn conditional_create_is_idempotent_and_refuses_ambiguity() {
    use fhir_sqlite_store::{CondCreate, CondDelete};
    let Some((dir, store)) = fresh("conditional", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let crit = |v: &str| vec![("status".to_string(), v.to_string())];

    // Nothing matches: it creates.
    match store
        .conditional_create_audited("Observation", &crit("final"), &observation(), &audit)
        .await
        .expect("first")
    {
        CondCreate::Created(p) => assert_eq!(p.version_id, 1),
        other => panic!("expected Created, got {other:?}"),
    }

    // Now one matches: the same request must return it rather than make a
    // second copy. That idempotence is the whole point of If-None-Exist.
    let mut second = observation();
    second["id"] = serde_json::json!("obs-2");
    match store
        .conditional_create_audited("Observation", &crit("final"), &second, &audit)
        .await
        .expect("second")
    {
        CondCreate::Existing(id) => assert_eq!(id, "obs-1"),
        other => panic!("expected Existing, got {other:?}"),
    }
    assert!(
        store
            .get("Observation", "obs-2")
            .await
            .expect("get")
            .is_none(),
        "a duplicate was created despite a match"
    );

    // Two match: refuse rather than guess.
    store.put(&second, &audit).await.expect("put obs-2");
    assert!(
        matches!(
            store
                .conditional_create_audited("Observation", &crit("final"), &observation(), &audit)
                .await
                .expect("third"),
            CondCreate::Multiple
        ),
        "two matches must be refused, not resolved by guessing"
    );

    // Conditional delete follows the same three-way shape.
    assert_eq!(
        store
            .conditional_delete_audited("Observation", &crit("final"), &audit)
            .await
            .expect("ambiguous delete"),
        CondDelete::Multiple,
        "deleting several records because a query was vague is not a guess to make"
    );
    assert_eq!(
        store
            .conditional_delete_audited("Observation", &crit("cancelled"), &audit)
            .await
            .expect("no match"),
        CondDelete::NoMatch
    );
    store
        .delete("Observation", "obs-2", &audit)
        .await
        .expect("narrow it");
    assert_eq!(
        store
            .conditional_delete_audited("Observation", &crit("final"), &audit)
            .await
            .expect("single delete"),
        CondDelete::Deleted
    );
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Clinical-safety audit 2026-11-25: `patient=shared` must find only
/// observations whose subject is a *Patient*, not `Group/shared`; `subject`
/// stays broad; a precision-bearing quantity and an ignored modifier behave
/// as the specification says.
#[tokio::test]
async fn patient_search_keeps_its_target_type_and_quantities_use_precision() {
    let Some((dir, store)) = fresh("patient-type", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    for (id, subject, status, value) in [
        ("lab-p", "Patient/shared", "final", "5.04"),
        ("lab-g", "Group/shared", "entered-in-error", "5.00"),
        ("lab-out", "Patient/other", "preliminary", "5.06"),
    ] {
        let doc = serde_json::json!({
            "resourceType": "Observation", "id": id, "status": status,
            "code": { "text": "Synthetic assay" },
            "subject": { "reference": subject },
            "valueQuantity": { "value": value.parse::<f64>().unwrap(), "system": "http://unitsofmeasure.org", "code": "mg" }
        });
        store.put(&doc, &audit).await.expect("seed");
    }
    let ids = |k: &str, v: &str| {
        let store = &store;
        let q = vec![(k.to_string(), v.to_string())];
        async move {
            store
                .search_full("Observation", &q, 10, 0, &[], false)
                .await
                .map(|r| r.ids)
        }
    };

    assert_eq!(ids("patient", "shared").await.unwrap(), ["lab-p"]);
    assert_eq!(ids("patient", "Patient/shared").await.unwrap(), ["lab-p"]);
    assert!(ids("patient", "Group/shared").await.unwrap().is_empty());
    let mut both = ids("subject", "shared").await.unwrap();
    both.sort();
    assert_eq!(both, ["lab-g", "lab-p"], "subject is not restricted");

    // 5.0 means [4.95, 5.05): 5.04 and 5.00 match, 5.06 does not.
    let mut q = ids("value-quantity", "5.0|http://unitsofmeasure.org|mg")
        .await
        .unwrap();
    q.sort();
    assert_eq!(q, ["lab-g", "lab-p"]);
    assert!(
        ids("value-quantity", "5.0|http://unitsofmeasure.org|kg")
            .await
            .unwrap()
            .is_empty()
    );

    // An ignored modifier is refused, never run as its opposite.
    assert!(ids("status:not", "entered-in-error").await.is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

/// M3.18a: a tombstone records who erased what and why, so a later purge of
/// the same id must not erase it.
#[tokio::test]
async fn a_second_purge_keeps_the_first_tombstone() {
    let Some((_dir, store)) = fresh_keyed("purge_twice", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let tombstones = |history: Vec<fhir_sqlite_store::HistEntry>| {
        history
            .into_iter()
            .map(|h| (h.version_id, h.op, h.last_updated))
            .collect::<Vec<_>>()
    };
    let read = || async {
        tombstones(
            store
                .history("Observation", "obs-1")
                .await
                .expect("history"),
        )
    };

    store.put(&observation(), &audit).await.expect("v1");
    store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    let first = read().await;
    assert_eq!(first.len(), 1);

    // Nothing left to erase: nothing is written or removed.
    let again = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("again");
    assert!(!again.existed);
    assert_eq!(again.versions_erased, 0);
    assert_eq!(read().await, first);

    // The id used again, then erased again: both erasures stay on record.
    store.put(&observation(), &audit).await.expect("reused");
    let third = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("third");
    assert!(third.existed);
    assert_eq!(third.versions_erased, 1);
    let after = read().await;
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(after.contains(&first[0]), "{after:?}");
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

/// H5.4d: criteria that select nothing in particular must not delete the one
/// resource that happens to be there, nor stand in for a create.
#[tokio::test]
async fn conditional_delete_refuses_criteria_that_narrow_nothing() {
    let Some((_dir, store)) = fresh_keyed("cond_empty", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let patient = serde_json::json!({"resourceType": "Patient", "id": "only",
        "name": [{"family": "Okafor"}], "identifier": [{"value": "A1"}]});
    store.put(&patient, &audit).await.expect("seed");
    let mut deleted = Vec::new();
    for criteria in [
        &[][..],
        &[("family", "")],
        &[("family:contains", "")],
        &[("family", "Okafor,")],
        &[("identifier", "")],
        &[("family", "Okafor"), ("identifier", "")],
    ] {
        let criteria: Vec<(String, String)> = criteria
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let outcome = store
            .conditional_delete_audited("Patient", &criteria, &audit)
            .await;
        if !matches!(outcome, Err(fhir_sqlite_store::StoreError::Unsupported(_))) {
            deleted.push(format!("{criteria:?}: {outcome:?}"));
        }
        let other = serde_json::json!({"resourceType": "Patient", "id": "other"});
        let outcome = store
            .conditional_create_audited("Patient", &criteria, &other, &audit)
            .await;
        if !matches!(outcome, Err(fhir_sqlite_store::StoreError::Unsupported(_))) {
            deleted.push(format!("create {criteria:?}: {outcome:?}"));
        }
        store.put(&patient, &audit).await.expect("restore");
    }
    assert!(deleted.is_empty(), "{deleted:#?}");
}

/// T11.8 / M3.16a / M3.16b: each cryptographic verification layer (SHA-256,
/// SHA3-256, and HMAC-SHA-256) detects tampering independently on its own.
#[tokio::test]
async fn per_algorithm_tampering_is_detected_independently() {
    let Some((dir, store)) = fresh_keyed("per-alg-tamper", "r5", test_keys("ci")).await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");
    let schema = store.schema().to_string();
    drop(store);

    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open");
    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' \
             AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop update trigger");

    let (orig_256, orig_3, orig_mac): (Vec<u8>, Vec<u8>, String) = conn
        .query_row(
            "SELECT row_hash, row_hash_sha3, row_mac FROM observation_history \
             WHERE id='obs-1' AND version_id=2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("read original row");
    drop(conn);

    for alg in ["sha256", "sha3-256", "hmac-sha256"] {
        let conn = rusqlite::Connection::open(&att).expect("open for tamper");
        match alg {
            "sha256" => {
                let mut flipped = orig_256.clone();
                flipped[0] ^= 0xff;
                conn.execute(
                    "UPDATE observation_history SET row_hash = ?1 WHERE id='obs-1' AND version_id=2",
                    [flipped],
                )
                .expect("tamper sha256");
            }
            "sha3-256" => {
                let mut flipped = orig_3.clone();
                flipped[0] ^= 0xff;
                conn.execute(
                    "UPDATE observation_history SET row_hash_sha3 = ?1 WHERE id='obs-1' AND version_id=2",
                    [flipped],
                )
                .expect("tamper sha3-256");
            }
            "hmac-sha256" => {
                conn.execute(
                    "UPDATE observation_history SET row_mac = 'ci:00' WHERE id='obs-1' AND version_id=2",
                    [],
                )
                .expect("tamper mac");
            }
            _ => unreachable!(),
        }
        drop(conn);

        let map = relmap("r5").expect("relmap");
        let reopened = SqliteStore::open(dir.join("fhir.sqlite"), map)
            .await
            .expect("reopen")
            .with_chain_keys(test_keys("ci"));
        let breaks = reopened.verify_audit().await.expect("verify");
        assert_eq!(breaks.len(), 1, "expected 1 break for {alg}: {breaks:?}");
        assert_eq!(breaks[0].algorithm, alg, "{breaks:?}");
        drop(reopened);

        let conn = rusqlite::Connection::open(&att).expect("restore");
        conn.execute(
            "UPDATE observation_history \
             SET row_hash = ?1, row_hash_sha3 = ?2, row_mac = ?3 \
             WHERE id='obs-1' AND version_id=2",
            rusqlite::params![&orig_256, &orig_3, &orig_mac],
        )
        .expect("restore row");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// M3.16c / T11.8: `chain_witness` is deterministic across reads, keyed when
/// configured, and detects tail truncation that per-row chain verification alone
/// cannot see.
#[tokio::test]
async fn chain_witness_is_deterministic_keyed_and_detects_truncation() {
    let Some((dir, store)) = fresh("witness-trunc", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");

    let unkeyed_a = store.chain_witness().await.expect("witness a");
    let unkeyed_b = store.chain_witness().await.expect("witness b");
    assert_eq!(unkeyed_a, unkeyed_b, "witness must be deterministic");
    assert!(unkeyed_a.starts_with("1:"), "{unkeyed_a}");

    let schema = store.schema().to_string();
    drop(store);

    let map = relmap("r5").expect("relmap");
    let keyed_store = SqliteStore::open(dir.join("fhir.sqlite"), map.clone())
        .await
        .expect("reopen keyed")
        .with_chain_keys(test_keys("ci"));
    let keyed_before = keyed_store.chain_witness().await.expect("keyed witness");
    assert!(keyed_before.starts_with("ci:"), "{keyed_before}");
    assert_ne!(keyed_before, unkeyed_a);
    drop(keyed_store);

    // Tail truncation: delete v2 directly from history (after dropping the
    // append-only trigger). `verify_audit` still sees an intact v1 chain, while
    // `chain_witness` notices immediately.
    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open att");
    let del_trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' \
             AND tbl_name='observation_history' AND name LIKE '%del%'",
            [],
            |r| r.get(0),
        )
        .expect("find delete trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{del_trg}\""))
        .expect("drop delete trigger");
    conn.execute(
        "DELETE FROM observation_history WHERE id='obs-1' AND version_id=2",
        [],
    )
    .expect("truncate v2");
    drop(conn);

    let after = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("reopen")
        .with_chain_keys(test_keys("ci"));
    assert!(
        after.verify_audit().await.expect("verify").is_empty(),
        "truncated v1 chain still verifies internally"
    );
    let keyed_after_trunc = after.chain_witness().await.expect("witness after trunc");
    assert_ne!(keyed_after_trunc, keyed_before);

    // A lawful erasure (`purge`) advances the witness cleanly too.
    let report = after
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(report.existed);
    assert!(
        after
            .verify_audit()
            .await
            .expect("verify after purge")
            .is_empty()
    );
    assert_ne!(
        after.chain_witness().await.expect("witness after purge"),
        keyed_after_trunc
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// M3.16d / T11.8: `resign_history` counter-signs every row atomically so a
/// retired key can be dropped safely, catches tampered counter-signs, and
/// refuses unkeyed or broken chains.
#[tokio::test]
async fn resign_history_retires_a_compromised_key_and_refuses_unkeyed_or_tampered_chains() {
    use fhir_sqlite_store::chain::{ChainKey, KeyRing, ResignPolicy};

    let Some((dir, unkeyed)) = fresh("resign-hist", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).expect("k1");
    let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).expect("k2");

    // Unkeyed store refuses re-signing cleanly.
    let err = unkeyed
        .resign_history(&audit, "no signer", ResignPolicy::Strict)
        .await
        .expect_err("unkeyed resign must fail");
    assert!(err.to_string().contains("signing key"), "{err}");
    let schema = unkeyed.schema().to_string();
    drop(unkeyed);

    let map = relmap("r5").expect("relmap");
    let s1 = SqliteStore::open(dir.join("fhir.sqlite"), map.clone())
        .await
        .expect("open k1")
        .with_chain_keys(KeyRing::new(vec![k1.clone()]));
    s1.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    s1.put(&v2, &audit).await.expect("v2");
    s1.delete("Observation", "obs-1", &audit)
        .await
        .expect("v3 delete");
    drop(s1);

    // Re-sign under k2 while k1 is still held for verification, then retire k1.
    let both = SqliteStore::open(dir.join("fhir.sqlite"), map.clone())
        .await
        .expect("open k2+k1")
        .with_chain_keys(KeyRing::new(vec![k2.clone(), k1.clone()]));
    let n = both
        .resign_history(&audit, "k1 suspected compromised", ResignPolicy::Strict)
        .await
        .expect("resign");
    assert_eq!(n, 3);
    assert_eq!(
        both.resign_history(&audit, "idempotent replay", ResignPolicy::Strict)
            .await
            .expect("replay"),
        3
    );
    drop(both);

    // Holding k2 alone verifies all 3 rows via counter-signatures.
    let only_k2 = SqliteStore::open(dir.join("fhir.sqlite"), map.clone())
        .await
        .expect("open k2")
        .with_chain_keys(KeyRing::new(vec![k2.clone()]));
    assert!(
        only_k2
            .verify_audit()
            .await
            .expect("verify under k2 only")
            .is_empty()
    );
    drop(only_k2);

    // A tampered counter-signature is caught as `hmac-sha256` tampering.
    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open att");
    let orig_cs: String = conn
        .query_row(
            "SELECT row_mac FROM fhir_sqlite_countersign WHERE id='obs-1' AND version_id=2",
            [],
            |r| r.get(0),
        )
        .expect("read cs");
    conn.execute(
        "UPDATE fhir_sqlite_countersign SET row_mac='k2:00' WHERE id='obs-1' AND version_id=2",
        [],
    )
    .expect("corrupt cs");
    drop(conn);

    let check_k2 = SqliteStore::open(dir.join("fhir.sqlite"), map.clone())
        .await
        .expect("open check k2")
        .with_chain_keys(KeyRing::new(vec![k2.clone()]));
    let cs_breaks = check_k2.verify_audit().await.expect("verify bad cs");
    assert_eq!(cs_breaks.len(), 1, "{cs_breaks:?}");
    assert_eq!(cs_breaks[0].algorithm, "hmac-sha256");
    drop(check_k2);

    // Restore valid counter-signature, then tamper with history itself and verify
    // `resign_history` refuses rather than laundering forged rows.
    let conn = rusqlite::Connection::open(&att).expect("open att tamper");
    conn.execute(
        "UPDATE fhir_sqlite_countersign SET row_mac=?1 WHERE id='obs-1' AND version_id=2",
        [&orig_cs],
    )
    .expect("restore cs");
    let upd_trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' \
             AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find upd trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{upd_trg}\""))
        .expect("drop upd trigger");
    conn.execute(
        "UPDATE observation_history SET actor='forged-actor' WHERE id='obs-1' AND version_id=1",
        [],
    )
    .expect("tamper actor");
    drop(conn);

    let reject = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open reject")
        .with_chain_keys(KeyRing::new(vec![k2, k1]));
    let refuse = reject
        .resign_history(&audit, "must not launder", ResignPolicy::Strict)
        .await
        .expect_err("tampered chain must abort resign_history");
    assert!(
        refuse.to_string().contains("refusing to re-sign"),
        "{refuse}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn transact_and_transact_audited_commit_atomically_and_roll_back_on_any_failure() {
    use fhir_sqlite_store::chain::{ChainKey, KeyRing};
    use fhir_sqlite_store::{Audit, ResourceStatus, StoreError, TxOp, TxOutcome};

    let Some(map) = relmap("r5") else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let dir = scratch("transact-atomic");
    let key = ChainKey::from_hex("tx-k1", &"55".repeat(32)).expect("key");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), map)
        .await
        .expect("open")
        .with_chain_keys(KeyRing::new(vec![key]));
    store.init("transact-atomic").await.expect("init");
    let schema = store.schema().to_string();

    let patient = |id: &str, family: &str| {
        serde_json::json!({
            "resourceType": "Patient",
            "id": id,
            "name": [{ "family": family }],
        })
    };
    let obs_for = |id: &str, pat_id: &str| {
        serde_json::json!({
            "resourceType": "Observation",
            "id": id,
            "status": "final",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "29463-7" }] },
            "subject": { "reference": format!("Patient/{pat_id}") }
        })
    };

    let seed = Audit::cli();
    let v1 = store
        .put(&patient("p", "V1"), &seed)
        .await
        .expect("seed v1");
    assert_eq!(v1.version_id, 1);
    let v2 = store
        .put_audited(&patient("p", "V2"), Some(1), &seed)
        .await
        .expect("seed v2");
    assert_eq!(v2.version_id, 2);

    let witness_before = store.chain_witness().await.expect("witness before");

    // 1. A Conflict in op 3 must roll back op 1 (create) and op 2 (delete).
    let err = store
        .transact(&[
            TxOp::Put {
                resource: patient("q", "Temp"),
                expected: None,
            },
            TxOp::Delete {
                rtype: "Patient".into(),
                id: "p".into(),
            },
            TxOp::Put {
                resource: patient("r", "BadVersion"),
                expected: Some(9),
            },
        ])
        .await
        .expect_err("conflict must abort the entire bundle");
    assert!(
        matches!(
            err,
            StoreError::Conflict {
                expected: 9,
                found: 0
            }
        ),
        "{err}"
    );
    assert_eq!(
        store.status("Patient", "q").await.expect("status q"),
        ResourceStatus::Unknown
    );
    assert!(
        store
            .history("Patient", "q")
            .await
            .expect("history q")
            .is_empty()
    );
    assert_eq!(
        store.status("Patient", "p").await.expect("status p"),
        ResourceStatus::Active(2)
    );
    assert_eq!(
        store
            .history("Patient", "p")
            .await
            .expect("history p")
            .len(),
        2
    );
    assert!(store.verify_audit().await.expect("verify").is_empty());
    assert_eq!(
        store.chain_witness().await.expect("witness after conflict"),
        witness_before
    );

    // 2. An Unsupported op in op 2 must also roll back op 1.
    let err = store
        .transact(&[
            TxOp::Put {
                resource: patient("q", "Temp"),
                expected: None,
            },
            TxOp::Delete {
                rtype: "MissingResource".into(),
                id: "x".into(),
            },
        ])
        .await
        .expect_err("unknown resourceType must abort the bundle");
    assert!(matches!(err, StoreError::Unsupported(_)), "{err}");
    assert_eq!(
        store.status("Patient", "q").await.expect("status q"),
        ResourceStatus::Unknown
    );
    assert_eq!(
        store
            .chain_witness()
            .await
            .expect("witness after unsupported"),
        witness_before
    );

    // 3. A Shred failure in op 2 must also roll back op 1.
    let err = store
        .transact(&[
            TxOp::Put {
                resource: patient("q", "Temp"),
                expected: None,
            },
            TxOp::Put {
                resource: serde_json::json!({
                    "resourceType": "Patient",
                    "id": "bad-date",
                    "birthDate": "not-a-fhir-date"
                }),
                expected: None,
            },
        ])
        .await
        .expect_err("shred error must abort the bundle");
    assert!(matches!(err, StoreError::Shred(_)), "{err}");
    assert_eq!(
        store.status("Patient", "q").await.expect("status q"),
        ResourceStatus::Unknown
    );
    assert_eq!(
        store
            .chain_witness()
            .await
            .expect("witness after shred error"),
        witness_before
    );

    // 4. Conflict takes precedence over a malformed body on the guarded Put,
    //    matching put_audited.
    let err = store
        .transact(&[TxOp::Put {
            resource: serde_json::json!({
                "resourceType": "Patient",
                "id": "p",
                "birthDate": "not-a-fhir-date"
            }),
            expected: Some(99),
        }])
        .await
        .expect_err("stale version wins over shred error");
    assert!(
        matches!(
            err,
            StoreError::Conflict {
                expected: 99,
                found: 2
            }
        ),
        "{err}"
    );

    // 5. Atomic commit across create + intra-bundle update + referencing resource
    //    + delete + idempotent delete, all carrying one Audit envelope.
    let clerk = Audit::principal("clerk-7", "header:X-Fhir-Principal")
        .with_reason(Some("registration".into()));
    let outcomes = store
        .transact_audited(
            &[
                TxOp::Put {
                    resource: patient("q", "First"),
                    expected: Some(0),
                },
                TxOp::Put {
                    resource: patient("q", "Second"),
                    expected: Some(1),
                },
                TxOp::Put {
                    resource: obs_for("obs-q", "q"),
                    expected: Some(0),
                },
                TxOp::Delete {
                    rtype: "Patient".into(),
                    id: "p".into(),
                },
                TxOp::Delete {
                    rtype: "Patient".into(),
                    id: "ghost".into(),
                },
            ],
            &clerk,
        )
        .await
        .expect("atomic bundle commit");
    assert_eq!(outcomes.len(), 5);
    assert!(
        matches!(&outcomes[0], TxOutcome::Put(p) if p.id == "q" && p.version_id == 1 && p.created),
        "{:?}",
        outcomes[0]
    );
    assert!(
        matches!(&outcomes[1], TxOutcome::Put(p) if p.id == "q" && p.version_id == 2 && !p.created),
        "{:?}",
        outcomes[1]
    );
    assert!(
        matches!(&outcomes[2], TxOutcome::Put(p) if p.id == "obs-q" && p.version_id == 1 && p.created),
        "{:?}",
        outcomes[2]
    );
    assert!(matches!(outcomes[3], TxOutcome::Delete(true)));
    assert!(matches!(outcomes[4], TxOutcome::Delete(false)));

    let got_q = store
        .get_versioned("Patient", "q")
        .await
        .expect("get q")
        .expect("q exists");
    assert_eq!(got_q.version_id, 2);
    assert_eq!(got_q.resource, patient("q", "Second"));

    let got_obs = store
        .get_versioned("Observation", "obs-q")
        .await
        .expect("get obs-q")
        .expect("obs-q exists");
    assert_eq!(got_obs.version_id, 1);

    assert_eq!(
        store.status("Patient", "p").await.expect("status p"),
        ResourceStatus::Deleted(3)
    );
    assert_eq!(
        store
            .status("Patient", "ghost")
            .await
            .expect("status ghost"),
        ResourceStatus::Unknown
    );
    assert!(
        store
            .history("Patient", "ghost")
            .await
            .expect("history ghost")
            .is_empty()
    );

    let q_hist = store.history("Patient", "q").await.expect("history q");
    assert_eq!(q_hist.len(), 2);
    let p_v3 = store
        .vread("Patient", "p", 3)
        .await
        .expect("vread p v3")
        .expect("tombstone present");
    assert_eq!(p_v3.op, 'D');

    let att =
        rusqlite::Connection::open(dir.join(format!("fhir-{schema}.sqlite"))).expect("open att");
    for (rid, want_rows) in [("q", 2usize), ("p", 1usize)] {
        let mut st = att
            .prepare(
                "SELECT actor, reason, version_id FROM patient_history \
                 WHERE id = ?1 AND actor = 'clerk-7' ORDER BY version_id",
            )
            .expect("prep hist");
        let rows: Vec<(String, Option<String>, i64)> = st
            .query_map([rid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query hist")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(rows.len(), want_rows, "{rid}: {rows:?}");
        assert!(
            rows.iter().all(|(actor, reason, _)| actor == "clerk-7"
                && reason.as_deref() == Some("registration")),
            "{rid}: {rows:?}"
        );
    }
    drop(att);

    assert!(store.verify_audit().await.expect("verify").is_empty());
    let witness_after = store.chain_witness().await.expect("witness after");
    assert_ne!(witness_after, witness_before);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `X15.11` + `T11.8`: a foreign verifier reading only the raw history table
/// over SQLite recomputes SHA-256, SHA3-256, and HMAC-SHA-256 independently,
/// and single-column tampering on `row_hash`, `row_hash_sha3`, or `row_mac` is
/// isolated by algorithm.
#[tokio::test]
async fn foreign_verifier_recomputes_chain_and_isolates_each_algorithm() {
    let Some((dir, store)) = fresh_keyed("foreign-chain-isolation", "r5", test_keys("ci")).await
    else {
        return;
    };
    let mut audit = fhir_sqlite_store::Audit::principal("clinician-1", "test");
    audit.client = Some("10.0.0.9".into());
    audit.request_id = Some("req-7".into());
    audit.reason = Some("annual review".into());
    store.put(&observation(), &audit).await.expect("v1");
    let mut v2 = observation();
    v2["status"] = serde_json::json!("amended");
    store.put(&v2, &audit).await.expect("v2");
    let mut obs2 = observation();
    obs2["id"] = serde_json::json!("obs-2");
    store.put(&obs2, &audit).await.expect("obs-2 v1");
    let schema = store.schema().to_string();

    let att = dir.join(format!("fhir-{schema}.sqlite"));
    let conn = rusqlite::Connection::open(&att).expect("open raw sqlite");
    let mut st = conn
        .prepare(
            "SELECT id, version_id, last_updated, op, resource, actor, row_hash, row_hash_sha3, row_mac \
             FROM observation_history ORDER BY id, version_id",
        )
        .expect("prepare");
    type HistRow = (
        String,
        i64,
        String,
        String,
        Option<String>,
        String,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
        Option<String>,
    );
    let rows: Vec<HistRow> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert_eq!(rows.len(), 3);

    let key = fhir_sqlite_store::chain::ChainKey::from_hex("ci", &"4f".repeat(32)).expect("key");
    let (mut prev_id, mut prior_256, mut prior_3) =
        (String::new(), None::<Vec<u8>>, None::<Vec<u8>>);
    let mut v2_saved: Option<(Vec<u8>, Vec<u8>, String)> = None;
    for (id, version_id, ts, op, resource, actor, row_hash, row_sha3, row_mac) in &rows {
        if id != &prev_id {
            prev_id.clone_from(id);
            prior_256 = None;
            prior_3 = None;
        }
        let canon = resource.as_deref().map(|stored| {
            let v: serde_json::Value = serde_json::from_str(stored).expect("history json");
            fhir_sqlite_map::canon::canonicalize(&v)
        });
        let by = fhir_sqlite_store::chain::Envelope {
            actor,
            ..fhir_sqlite_store::chain::Envelope::from(&audit)
        };
        let pre = fhir_sqlite_store::chain::preimage(id, *version_id, ts, op, canon.as_deref(), by);
        let (want_256, want_3) =
            fhir_sqlite_store::chain::link(prior_256.as_deref(), prior_3.as_deref(), &pre);
        let want_mac = fhir_sqlite_store::chain::mac(&key, prior_256.as_deref(), &pre);
        assert_eq!(row_hash.as_deref(), Some(want_256.as_slice()));
        assert_eq!(row_sha3.as_deref(), Some(want_3.as_slice()));
        assert_eq!(row_mac.as_deref(), Some(want_mac.as_str()));
        if id == "obs-1" && *version_id == 2 {
            v2_saved = Some((want_256.clone(), want_3.clone(), want_mac));
        }
        prior_256 = Some(want_256);
        prior_3 = Some(want_3);
    }
    let (orig_256, orig_3, orig_mac) = v2_saved.expect("obs-1 v2");

    let trg: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='observation_history' AND name LIKE '%upd%'",
            [],
            |r| r.get(0),
        )
        .expect("find update trigger");
    conn.execute_batch(&format!("DROP TRIGGER \"{trg}\""))
        .expect("drop update trigger");

    let bad_mac = format!("ci:{}", "00".repeat(32));
    for (alg, col_sql, bad_param) in [
        (
            "sha256",
            "row_hash = ?1",
            rusqlite::types::Value::Blob(vec![0u8; 32]),
        ),
        (
            "sha3-256",
            "row_hash_sha3 = ?1",
            rusqlite::types::Value::Blob(vec![0u8; 32]),
        ),
        (
            "hmac-sha256",
            "row_mac = ?1",
            rusqlite::types::Value::Text(bad_mac),
        ),
    ] {
        conn.execute(
            &format!(
                "UPDATE observation_history SET {col_sql} WHERE id = 'obs-1' AND version_id = 2"
            ),
            [bad_param],
        )
        .expect("corrupt single column");
        let breaks = store.verify_audit().await.expect("verify");
        assert_eq!(breaks.len(), 1, "{alg}: {breaks:?}");
        assert_eq!(breaks[0].id, "obs-1");
        assert_eq!(breaks[0].version_id, 2);
        assert_eq!(breaks[0].algorithm, alg);

        conn.execute(
            "UPDATE observation_history SET row_hash = ?1, row_hash_sha3 = ?2, row_mac = ?3 \
             WHERE id = 'obs-1' AND version_id = 2",
            rusqlite::params![&orig_256, &orig_3, &orig_mac],
        )
        .expect("restore row");
    }
    assert!(
        store
            .verify_audit()
            .await
            .expect("clean after restore")
            .is_empty()
    );

    drop(st);
    drop(conn);
    store.drop_schema().await.expect("drop");
    let _ = std::fs::remove_dir_all(&dir);
}

/// M3.16d: a row that no held key vouches for is signed only when the caller
/// has said how many such rows there are, and a malformed tag never is.
#[tokio::test]
async fn resigning_refuses_rows_no_held_key_vouches_for_until_they_are_counted() {
    use fhir_sqlite_store::chain::{ChainKey, KeyRing, ResignPolicy};

    let Some((dir, unkeyed)) = fresh("resign-policy", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    let key = |id: &str, byte: &str| ChainKey::from_hex(id, &byte.repeat(32)).expect("key");
    let db = dir.join("fhir.sqlite");
    let map = relmap("r5").expect("relmap");
    let signed = || {
        rusqlite::Connection::open(dir.join("fhir-r5.sqlite"))
            .expect("open the schema file")
            .query_row("SELECT count(*) FROM fhir_sqlite_countersign", [], |r| {
                r.get::<_, i64>(0)
            })
            .expect("count")
    };

    // One row without a tag, one signed by a key that is then lost, one by the
    // key that is still held.
    let versions = [
        (unkeyed, "final"),
        (
            SqliteStore::open(&db, map.clone())
                .await
                .expect("open")
                .with_chain_keys(KeyRing::new(vec![key("lost", "11")])),
            "amended",
        ),
        (
            SqliteStore::open(&db, map.clone())
                .await
                .expect("open")
                .with_chain_keys(KeyRing::new(vec![key("held", "22")])),
            "corrected",
        ),
    ];
    for (store, status) in &versions {
        let mut body = observation();
        body["status"] = serde_json::json!(status);
        store.put(&body, &audit).await.expect("put");
    }
    let (held, _) = &versions[2];
    assert!(
        held.verify_audit().await.expect("verify").is_empty(),
        "the chain itself verifies"
    );

    let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
        absent,
        unverifiable,
    };
    for policy in [
        ResignPolicy::Strict,
        accept(1, 0),
        accept(0, 1),
        accept(2, 1),
        accept(1, 2),
    ] {
        let err = held
            .resign_history(&audit, "counts differ", policy)
            .await
            .expect_err("a count that differs must be refused");
        let msg = err.to_string();
        assert!(
            msg.contains("1 row(s) without a tag") && msg.contains("1 signed by a key not held"),
            "{policy:?}: {msg}"
        );
        assert_eq!(signed(), 0, "{policy:?}: refused, but rows were signed");
    }
    assert_eq!(
        held.resign_history(&audit, "counted", accept(1, 1))
            .await
            .expect("the exact counts are accepted"),
        3
    );
    assert_eq!(signed(), 3);
    // Every row now verifies under the held key.
    assert_eq!(
        held.resign_history(&audit, "again", ResignPolicy::Strict)
            .await
            .expect("nothing is unsigned any more"),
        3
    );

    rusqlite::Connection::open(dir.join("fhir-r5.sqlite"))
        .expect("open the schema file")
        .execute_batch(
            "DROP TRIGGER observation_history_append_only_upd_trg_ix; \
             UPDATE observation_history SET row_mac = 'no key id' WHERE version_id = 1",
        )
        .expect("damage a tag");
    let err = held
        .resign_history(&audit, "malformed", accept(0, 0))
        .await
        .expect_err("a malformed tag is never accepted");
    assert!(err.to_string().contains("1 with a malformed tag"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// M3.17: the installed schema refuses to replace a history row, by key or by
/// rowid, and `purge` still works.
#[tokio::test]
async fn a_history_row_cannot_be_replaced() {
    let Some((dir, store)) = fresh("history-replace", "r5").await else {
        return;
    };
    let audit = fhir_sqlite_store::Audit::default();
    store.put(&observation(), &audit).await.expect("put");
    let conn = rusqlite::Connection::open(dir.join("fhir-r5.sqlite")).expect("open");
    for (key, sql) in [
        (
            "key",
            "INSERT OR REPLACE INTO observation_history (id, version_id, last_updated, op, actor) \
             VALUES ('obs-1', 1, '2020-01-01 00:00:00.000000', 'C', 'someone else')",
        ),
        (
            "rowid",
            "REPLACE INTO observation_history (rowid, id, version_id, last_updated, op, actor) \
             SELECT rowid, id, 2, last_updated, op, 'someone else' FROM observation_history",
        ),
    ] {
        let err = conn.execute(sql, []).expect_err(key);
        assert!(err.to_string().contains("append-only"), "{key}: {err}");
    }
    let actors: String = conn
        .query_row(
            "SELECT group_concat(actor) FROM observation_history",
            [],
            |r| r.get(0),
        )
        .expect("actors");
    assert_eq!(actors, "unauthenticated");
    drop(conn);
    let report = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert_eq!(report.versions_erased, 1);

    let _ = std::fs::remove_dir_all(&dir);
}
