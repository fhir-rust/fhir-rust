//! The SQL Server store, exercised against a real server (T64).
//!
//! Uses `FHIR_MSSQL_TEST_DSN` or the local test container. Set
//! `FHIR_MSSQL_REQUIRE_DB=1` to fail if neither is available.
//!
//! Run with `--test-threads=1`. Every test installs and drops its own schema
//! against `azure-sql-edge`, and running them concurrently produced a live
//! deadlock (SQL Server error 1205) during schema teardown under the default
//! thread-per-core runner — heavy concurrent DDL against one small container,
//! not a bug in what any single test exercises.

use std::sync::Arc;

use fhir_mssql_map::model::RelMap;
use fhir_mssql_store::mssql::MsSqlStore;

use crate::common;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

fn relmap(version: &str) -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets")
        .join(format!("fhir-mssql-relmap-{version}.json.gz"));
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// A map trimmed to the resource types a test actually uses.
///
/// Creating every table takes a long time — slow enough that the DDL suite
/// samples too. Named rather than counted: taking "the first six" is
/// alphabetical, so it silently excludes `Observation` and every test then
/// fails with `unknown resource type`, which looks like a store bug and is
/// not.
fn sampled(version: &str, schema: &str, want: &[&str]) -> Option<Arc<RelMap>> {
    let mut m = (*relmap(version)?).clone();
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert!(
        !m.resources.is_empty(),
        "none of {want:?} are in the {version} map"
    );
    m.schema = schema.to_string();
    Some(Arc::new(m))
}

async fn fresh(schema: &str) -> Option<MsSqlStore> {
    let dsn = dsn()?;
    let map = sampled("r5", schema, &["Observation", "Patient"]).expect("bundled R5 map");
    let store = MsSqlStore::connect(&dsn, map).await.expect("connect");
    store.drop_schema().await.expect("drop");
    Some(store)
}

#[tokio::test]
async fn connect_fails_loudly_on_a_bad_dsn() {
    if dsn().is_none() {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    }
    let map = relmap("r5").expect("relmap");
    // A store that constructs successfully and only fails at first use is a
    // worse diagnostic than a connection error at startup.
    let err = MsSqlStore::connect(
        "server=tcp:127.0.0.1,1;user=sa;password=x;TrustServerCertificate=true",
        map,
    )
    .await
    .expect_err("connecting to a dead port should fail");
    assert!(
        matches!(
            err,
            fhir_mssql_store::StoreError::Pool(_) | fhir_mssql_store::StoreError::Db(_)
        ),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn init_installs_tables_and_triggers() {
    let Some(store) = fresh("fhir_mssql_store_init").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };

    assert_eq!(
        store.installed_checksum().await.expect("probe"),
        None,
        "a database with no schema must not claim to have one"
    );

    let n = store.init("test-checksum").await.expect("init");
    assert!(n > 50, "only {n} statements applied");

    let tables = store.table_count().await.expect("count");
    assert!(tables > 5, "expected a schema, got {tables} tables");

    // Triggers are the enforcement behind M3.17. A schema with its tables but
    // not its triggers would look healthy while guaranteeing nothing, so they
    // are counted separately rather than assumed to follow.
    let triggers = store.trigger_count().await.expect("triggers");
    assert!(triggers > 0, "no append-only triggers were installed");
    assert_eq!(
        triggers % 2,
        0,
        "triggers come in pairs (UPDATE and DELETE per history table), got {triggers}"
    );

    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("test-checksum".to_string()),
        "init must record the map checksum it installed from"
    );

    store.ping().await.expect("ping");
    store.drop_schema().await.expect("drop");
    assert_eq!(
        store.installed_checksum().await.expect("after drop"),
        None,
        "dropping the schema must clear the installed marker"
    );
}

#[tokio::test]
async fn init_is_a_no_op_for_the_same_artifact_and_refuses_another() {
    // G2.5 (F-166): a recorded checksum answers before any DDL runs.
    let Some(store) = fresh("fhir_mssql_store_partial").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    assert!(store.init("first").await.expect("first install") > 0);
    let before = store.table_count().await.expect("count");

    assert_eq!(store.init("first").await.expect("the same artifact"), 0);

    let err = store
        .init("second")
        .await
        .expect_err("a different artifact must be refused");
    let msg = err.to_string();
    assert!(msg.contains("different map"), "unhelpful error: {msg}");

    assert_eq!(
        store.table_count().await.expect("count"),
        before,
        "table count changed after a refused install"
    );
    assert_eq!(
        store.installed_checksum().await.expect("probe"),
        Some("first".to_string())
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_failed_install_reports_how_far_it_got() {
    let Some(store) = fresh("fhir_mssql_store_incomplete").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let total = store.init("first").await.expect("first install");
    // Simulate an interrupted install before the checksum was recorded.
    // The schema creation is guarded, but statement 2 creates the meta table.
    store
        .exec_raw(
            "DELETE FROM [fhir_mssql_store_incomplete].[fhir_mssql_meta] WHERE [key] = 'checksum'",
        )
        .await
        .expect("remove the checksum");
    assert_eq!(store.installed_checksum().await.expect("probe"), None);

    let err = store.init("retry").await.expect_err("meta table exists");
    let after = store.installed_checksum().await.expect("after retry");
    store.drop_schema().await.expect("drop");
    let msg = err.to_string();
    assert!(
        msg.starts_with(&format!("init: statement 2 of {total} failed:"))
            && msg.contains("CREATE TABLE [fhir_mssql_store_incomplete].[fhir_mssql_meta]"),
        "wrong install diagnostic: {msg}"
    );
    assert_eq!(
        after, None,
        "a failed retry must not mark the schema installed"
    );
}

/// Parsed from text, not built with `serde_json::json!`: the macro turns
/// `9.60` into an `f64` literal at compile time, so the trailing zero would be
/// gone before any store saw it. M3.6 is about preserving what was *parsed*.
fn observation(id: &str, status: &str) -> serde_json::Value {
    serde_json::from_str(&format!(
        r#"{{
            "resourceType": "Observation",
            "id": "{id}",
            "status": "{status}",
            "code": {{ "coding": [
                {{ "system": "http://loinc.org", "code": "2339-0" }},
                {{ "system": "http://example.org", "code": "gluc" }}
            ] }},
            "valueQuantity": {{ "value": 9.60, "unit": "mg/dL" }},
            "note": [ {{ "text": "first" }}, {{ "text": "second" }} ]
        }}"#
    ))
    .expect("fixture parses")
}

#[tokio::test]
async fn put_then_get_round_trips_a_resource() {
    let Some(store) = fresh("fhir_mssql_store_rt").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("rt").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    let src = observation("obs-1", "final");
    let put = store.put(&src, &audit).await.expect("put");
    assert_eq!(put.id, "obs-1");
    assert_eq!(put.version_id, 1);
    assert!(put.created);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("present");

    for key in ["resourceType", "id", "status"] {
        assert_eq!(got.get(key), src.get(key), "{key} differs");
    }
    assert_eq!(
        got["code"]["coding"].as_array().map(Vec::len),
        Some(2),
        "repeating coding lost entries"
    );
    assert_eq!(got["code"]["coding"][1]["code"], "gluc");
    assert_eq!(got["note"].as_array().map(Vec::len), Some(2));
    assert_eq!(got["note"][1]["text"], "second");

    // M3.6: 9.60 must not come back as 9.6. NVARCHAR(MAX) storage is what
    // makes this possible; DECIMAL would have padded it and FLOAT would have
    // dropped the trailing zero.
    assert_eq!(
        got["valueQuantity"]["value"].to_string(),
        "9.60",
        "decimal precision lost"
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn rewrite_replaces_children_and_bumps_the_version() {
    let Some(store) = fresh("fhir_mssql_store_rw").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("rw").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");

    // One fewer note: the removed child row must be gone, not shadowed. That
    // is what `ON DELETE CASCADE` buys, and it only works because the foreign
    // keys are real.
    let mut v2 = observation("obs-1", "amended");
    v2["note"] = serde_json::from_str(r#"[{"text":"only"}]"#).expect("json");
    let put = store.put(&v2, &audit).await.expect("v2");
    assert_eq!(put.version_id, 2);
    assert!(!put.created);

    let got = store
        .get("Observation", "obs-1")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        got["note"].as_array().map(Vec::len),
        Some(1),
        "stale child rows survived the rewrite"
    );
    assert_eq!(got["note"][0]["text"], "only");
    assert_eq!(got["status"], "amended");

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn extensions_get_distinct_surrogate_keys() {
    // The surrogate is the primary key on Ext/Deep (M14.12). If two rows
    // hashed alike the second would be rejected as a duplicate, and the loss
    // would look like a shredding bug rather than a key collision — so this
    // checks that a resource with several extensions round-trips whole.
    let Some(store) = fresh("fhir_mssql_store_ext").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("ext").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    let src: serde_json::Value = serde_json::from_str(
        r#"{
            "resourceType": "Observation",
            "id": "ext-1",
            "status": "final",
            "code": { "text": "extension fixture" },
            "extension": [
                { "url": "http://example.org/a", "valueString": "one" },
                { "url": "http://example.org/b", "valueString": "two" },
                { "url": "http://example.org/c", "valueInteger": 3 }
            ]
        }"#,
    )
    .expect("fixture parses");

    store.put(&src, &audit).await.expect("put");
    let got = store
        .get("Observation", "ext-1")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        got["extension"].as_array().map(Vec::len),
        Some(3),
        "an extension was lost — likely a surrogate-key collision"
    );
    assert_eq!(got["extension"][0]["valueString"], "one");
    assert_eq!(got["extension"][2]["valueInteger"], 3);

    store.drop_schema().await.expect("drop");
}

/// A throwaway key, deliberately constant: it protects nothing in a test, and
/// a generated one would make failures unreproducible.
fn test_keys(id: &str) -> fhir_mssql_store::chain::KeyRing {
    let k = fhir_mssql_store::chain::ChainKey::from_hex(
        id,
        "4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f",
    )
    .expect("key parses");
    fhir_mssql_store::chain::KeyRing::new(vec![k])
}

async fn fresh_keyed(schema: &str, keys: fhir_mssql_store::chain::KeyRing) -> Option<MsSqlStore> {
    let map = sampled("r5", schema, &["Observation", "Patient"])?;
    let store = MsSqlStore::connect(&dsn()?, map)
        .await
        .expect("connect")
        .with_chain_keys(keys);
    store.drop_schema().await.expect("drop");
    Some(store)
}

#[tokio::test]
async fn history_and_vread_distinguish_a_deletion() {
    let Some(store) = fresh("fhir_mssql_store_hist").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("hist").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    let tomb = store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete")
        .expect("something was deleted");
    assert_eq!(tomb, 3);

    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 3, "expected create, update, delete");
    assert_eq!(h[0].version_id, 3);
    assert_eq!(h[0].op, 'D');
    assert!(h[0].resource.is_none(), "a tombstone carries no content");
    // 'C' and 'U' are distinct, and the op is part of the hashed preimage, so
    // it cannot be corrected after the fact.
    assert_eq!(h[2].op, 'C');
    assert_eq!(h[1].op, 'U');
    assert_eq!(h[2].resource.as_ref().unwrap()["status"], "final");

    // Gone from the live view, still reachable by version.
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none()
    );
    let v1 = store
        .vread("Observation", "obs-1", 1)
        .await
        .expect("vread")
        .expect("v1");
    assert_eq!(v1.resource.as_ref().unwrap()["status"], "final");
    let v3 = store
        .vread("Observation", "obs-1", 3)
        .await
        .expect("vread")
        .expect("v3 is the deletion");
    assert_eq!(v3.op, 'D');
    assert!(v3.resource.is_none());
    assert!(
        store
            .vread("Observation", "obs-1", 9)
            .await
            .expect("vread")
            .is_none(),
        "a version never written must not be invented"
    );

    // Deleting again is a no-op, not an error.
    assert!(
        store
            .delete("Observation", "obs-1", &audit)
            .await
            .expect("again")
            .is_none()
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn verify_audit_accepts_a_clean_chain_and_catches_tampering() {
    let Some(store) = fresh_keyed("fhir_mssql_store_verify", test_keys("ci")).await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("verify").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "a chain nobody touched reported breaks: {breaks:?}"
    );

    // Now tamper. The append-only trigger forbids UPDATE on history, so a
    // tamperer has to drop it first — which is exactly the deliberate act
    // M3.17 is designed to make visible.
    store
        .exec_raw(
            "DROP TRIGGER [fhir_mssql_store_verify].[observation_history_append_only_upd_trg_ix]",
        )
        .await
        .expect("drop trigger");
    store
        .exec_raw(
            "UPDATE [fhir_mssql_store_verify].[observation_history] \
             SET [actor] = N'not-me' WHERE [version_id] = 1",
        )
        .await
        .expect("tamper");

    let breaks = store.verify_audit().await.expect("verify");
    assert!(!breaks.is_empty(), "tampering went undetected");
    let algs: std::collections::BTreeSet<&str> = breaks.iter().map(|b| b.algorithm).collect();
    assert!(
        algs.contains("sha256") && algs.contains("sha3-256"),
        "both hash chains should object; saw {algs:?}"
    );
    assert!(
        algs.contains("hmac-sha256"),
        "the keyed tag should object too; saw {algs:?}"
    );

    store.drop_schema().await.expect("drop");
}

/// An Observation with a given status, LOINC code, and numeric value.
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

#[tokio::test]
async fn search_by_token_number_and_paging() {
    let Some(store) = fresh("fhir_mssql_store_search").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("search").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();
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

    let p = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];

    let r = store
        .search_full("Observation", &p("status", "final"), 10, 0, &[], true)
        .await
        .expect("token search");
    assert_eq!(r.ids, vec!["a", "b"]);
    assert_eq!(r.total, Some(2));

    // A token with a system qualifier.
    let r = store
        .search("Observation", &p("code", "http://loinc.org|1234-5"), 10, 0)
        .await
        .expect("qualified token");
    assert_eq!(r, vec!["c"]);

    // The case that makes numeric search worth testing: values are stored in
    // their exact lexical form because M3.6 demands it, and compared as text
    // "9" > "10", so gt9 would miss both larger values without the FLOAT
    // cast (M14.8).
    let mut got = store
        .search("Observation", &p("value-quantity", "gt9"), 10, 0)
        .await
        .expect("numeric search");
    got.sort();
    assert_eq!(
        got,
        vec!["b", "c"],
        "gt9 should match 10 and 100 — this is the lexicographic trap"
    );

    let mut got = store
        .search("Observation", &p("value-quantity", "lt50"), 10, 0)
        .await
        .expect("numeric search");
    got.sort();
    assert_eq!(got, vec!["a", "b"]);

    // _total counts every match; the page is bounded separately, or a client
    // cannot tell how far it has to page.
    let r = store
        .search_full("Observation", &[], 2, 0, &[], true)
        .await
        .expect("page 1");
    assert_eq!(r.ids.len(), 2);
    assert_eq!(r.total, Some(3), "_total must ignore paging");
    let r2 = store
        .search_full("Observation", &[], 2, 2, &[], true)
        .await
        .expect("page 2");
    assert_eq!(r2.ids.len(), 1);
    assert_eq!(r2.total, Some(3));
    let mut all: Vec<String> = r.ids.into_iter().chain(r2.ids).collect();
    all.sort();
    assert_eq!(all, vec!["a", "b", "c"], "pages must cover the set once");

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn search_values_are_bound_never_interpolated() {
    // The invariant the PostgreSQL fuzz target protects: an attacker-supplied
    // value must reach the database as a parameter, never as SQL text.
    let Some(map) = sampled("r5", "unused", &["Observation"]) else {
        return;
    };
    let rm = map.resources.get("Observation").expect("Observation");
    let nasty = "'; DROP TABLE patient; --";
    let q = fhir_mssql_store::mssql_search::build_search_sql(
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
        q.binds
            .iter()
            .any(|b| b.as_str().is_some_and(|s| s.contains("DROP TABLE"))),
        "attacker value did not reach the binds"
    );
    // And the emitted SQL is this port's own dialect, not the one it was
    // forked from.
    assert!(!q.sql.contains("ILIKE"), "ILIKE survived: {}", q.sql);
    assert!(
        !q.sql.contains('`'),
        "backquoted identifier survived: {}",
        q.sql
    );
    assert!(
        !q.sql.contains('"'),
        "double-quoted identifier survived: {}",
        q.sql
    );
    assert!(
        q.sql.contains('['),
        "identifiers are not bracketed: {}",
        q.sql
    );
    assert!(q.sql.contains("@P1"), "no numbered placeholder: {}", q.sql);
    assert!(
        !q.sql.contains('?'),
        "MySQL-style placeholder survived: {}",
        q.sql
    );
}

#[tokio::test]
async fn purge_erases_history_and_leaves_a_verifiable_hole() {
    let Some(store) = fresh_keyed("fhir_mssql_store_purge", test_keys("ci")).await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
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
    assert_eq!(report.versions_erased, 2);

    // Unreadable and unrecoverable...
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

    // ...but the erasure left evidence that it happened. A hole you can see
    // is the point: silence would be indistinguishable from never existing.
    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 1, "expected exactly the tombstone");
    assert_eq!(h[0].op, 'P');
    assert!(h[0].resource.is_none());

    // A lawful erasure is not tampering.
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

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn history_cannot_be_deleted_without_the_erasure_flag() {
    // The session context value is what separates a sanctioned erasure from a
    // stray DELETE. It is per-connection (`SESSION_CONTEXT`, not `SET LOCAL`),
    // which is exactly why `purge` holds one connection for the whole
    // operation — a flag set on a pooled connection and a delete issued on
    // another would look like a broken trigger.
    let Some(store) = fresh("fhir_mssql_store_flag").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("flag").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("put");

    let err = store
        .exec_raw("DELETE FROM [fhir_mssql_store_flag].[observation_history] WHERE [id] = N'obs-1'")
        .await
        .expect_err("history delete should be refused without the flag");
    assert!(
        err.to_string().contains("append-only"),
        "unexpected error: {err}"
    );

    // The resource and its history are untouched.
    assert_eq!(
        store
            .history("Observation", "obs-1")
            .await
            .expect("h")
            .len(),
        1
    );

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn disclosures_are_recorded() {
    let Some(store) = fresh("fhir_mssql_store_log").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store.init("log").await.expect("init");
    assert_eq!(store.access_log_len().await.expect("len"), 0);

    let rec = fhir_mssql_store::AccessRecord {
        audit: fhir_mssql_store::Audit {
            actor: "dr-who".into(),
            actor_source: Some("header:X-Fhir-Mssql-Principal".into()),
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
    // A read that found nothing is still a disclosure attempt worth
    // recording.
    let mut miss = rec.clone();
    miss.outcome = "not-found".into();
    miss.result_count = Some(0);
    store.log_access_batch(&[miss]).await.expect("batch");

    assert_eq!(store.access_log_len().await.expect("len"), 2);

    store.drop_schema().await.expect("drop");
}

/// A read that fails must not be reported as "not installed".
#[tokio::test]
async fn a_failed_checksum_read_is_an_error_not_an_absence() {
    let Some(store) = fresh("failed_reads").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    assert_eq!(
        store.installed_checksum().await.expect("nothing installed"),
        None
    );
    store.init("failed-reads").await.expect("init");

    store
        .exec_raw("EXEC sp_rename 'failed_reads.fhir_mssql_meta.value', 'moved', 'COLUMN'")
        .await
        .expect("rename");
    let checksum = store.installed_checksum().await;
    assert!(checksum.is_err(), "installed_checksum: {checksum:?}");

    store.drop_schema().await.expect("drop");
}

/// M3.18a: a tombstone records who erased what and why, so a later purge of
/// the same id must not erase it.
#[tokio::test]
async fn a_second_purge_keeps_the_first_tombstone() {
    let Some(store) = fresh_keyed("fhir_mssql_store_purge_twice", test_keys("ci")).await else {
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();
    let read = || async {
        store
            .history("Observation", "obs-1")
            .await
            .expect("history")
            .into_iter()
            .map(|h| (h.version_id, h.op, h.last_updated))
            .collect::<Vec<_>>()
    };

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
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
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("reused");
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
    store.drop_schema().await.expect("drop");
}

/// `X15.11` + `T11.8`: a foreign verifier reading only the raw history table
/// over `mssql_driver` recomputes SHA-256, SHA3-256, and HMAC-SHA-256, and
/// single-column tampering on `row_hash`, `row_hash_sha3`, or `row_mac` is
/// isolated by algorithm.
#[tokio::test]
async fn foreign_verifier_recomputes_chain_and_isolates_each_algorithm() {
    use tokio_util::compat::TokioAsyncWriteCompatExt as _;

    let Some(store) = fresh_keyed("fhir_mssql_store_foreign", test_keys("ci")).await else {
        return;
    };
    store.init("foreign").await.expect("init");
    let mut audit = fhir_mssql_store::Audit::principal("clinician-1", "test");
    audit.client = Some("10.0.0.9".into());
    audit.request_id = Some("req-7".into());
    audit.reason = Some("annual review".into());
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    store
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    store
        .put(&observation("obs-2", "final"), &audit)
        .await
        .expect("obs-2 v1");

    let cfg = mssql_driver::Config::from_ado_string(&dsn().expect("dsn")).expect("ado");
    let tcp = tokio::net::TcpStream::connect(cfg.get_addr())
        .await
        .expect("tcp");
    tcp.set_nodelay(true).expect("nodelay");
    let mut raw = mssql_driver::Client::connect(cfg, tcp.compat_write())
        .await
        .expect("raw connect");
    let rows = raw
        .query(
            "SELECT [id], [version_id], [last_updated], [op], [resource], [actor], \
                    [row_hash], [row_hash_sha3], [row_mac] \
             FROM [fhir_mssql_store_foreign].[observation_history] ORDER BY [id], [version_id]",
            &[],
        )
        .await
        .expect("query raw history")
        .into_first_result()
        .await
        .expect("rows");
    assert_eq!(rows.len(), 3);

    let key = fhir_mssql_store::chain::ChainKey::from_hex("ci", &"4f".repeat(32)).expect("key");
    let (mut prev_id, mut prior_256, mut prior_3) =
        (String::new(), None::<Vec<u8>>, None::<Vec<u8>>);
    let mut v2_saved: Option<(Vec<u8>, Vec<u8>, String)> = None;
    for r in &rows {
        let id = r.get::<&str, _>(0).expect("id").to_string();
        let version_id = r.get::<i64, _>(1).expect("version_id");
        let d = r.get::<jiff::civil::DateTime, _>(2).expect("last_updated");
        let ts = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}",
            d.year(),
            d.month(),
            d.day(),
            d.hour(),
            d.minute(),
            d.second(),
            d.subsec_nanosecond() / 1_000
        );
        let op = r.get::<&str, _>(3).expect("op");
        let resource = r.get::<&str, _>(4);
        let actor = r.get::<&str, _>(5).expect("actor");
        let row_hash = r.get::<&[u8], _>(6);
        let row_sha3 = r.get::<&[u8], _>(7);
        let row_mac = r.get::<&str, _>(8);

        if id != prev_id {
            prev_id.clone_from(&id);
            prior_256 = None;
            prior_3 = None;
        }
        let canon = resource.map(|stored| {
            let v: serde_json::Value = serde_json::from_str(stored).expect("history json");
            fhir_mssql_map::canon::canonicalize(&v)
        });
        let by = fhir_mssql_store::chain::Envelope {
            actor,
            ..fhir_mssql_store::chain::Envelope::from(&audit)
        };
        let pre = fhir_mssql_store::chain::preimage(&id, version_id, &ts, op, canon.as_deref(), by);
        let (want_256, want_3) =
            fhir_mssql_store::chain::link(prior_256.as_deref(), prior_3.as_deref(), &pre);
        let want_mac = fhir_mssql_store::chain::mac(&key, prior_256.as_deref(), &pre);
        assert_eq!(row_hash, Some(want_256.as_slice()));
        assert_eq!(row_sha3, Some(want_3.as_slice()));
        assert_eq!(row_mac, Some(want_mac.as_str()));
        if id == "obs-1" && version_id == 2 {
            v2_saved = Some((want_256.clone(), want_3.clone(), want_mac));
        }
        prior_256 = Some(want_256);
        prior_3 = Some(want_3);
    }
    let (orig_256, orig_3, orig_mac) = v2_saved.expect("obs-1 v2");

    store
        .exec_raw(
            "DROP TRIGGER [fhir_mssql_store_foreign].[observation_history_append_only_upd_trg_ix]",
        )
        .await
        .expect("drop update trigger");

    let zero_hex = "00".repeat(32);
    let bad_mac = format!("ci:{zero_hex}");
    for (alg, set_clause) in [
        ("sha256", format!("[row_hash] = 0x{zero_hex}")),
        ("sha3-256", format!("[row_hash_sha3] = 0x{zero_hex}")),
        ("hmac-sha256", format!("[row_mac] = N'{bad_mac}'")),
    ] {
        store
            .exec_raw(&format!(
                "UPDATE [fhir_mssql_store_foreign].[observation_history] \
                 SET {set_clause} WHERE [id] = N'obs-1' AND [version_id] = 2"
            ))
            .await
            .expect("corrupt single column");
        let breaks = store.verify_audit().await.expect("verify");
        assert_eq!(breaks.len(), 1, "{alg}: {breaks:?}");
        assert_eq!(breaks[0].id, "obs-1");
        assert_eq!(breaks[0].version_id, 2);
        assert_eq!(breaks[0].algorithm, alg);

        store
            .exec_raw(&format!(
                "UPDATE [fhir_mssql_store_foreign].[observation_history] \
                 SET [row_hash] = 0x{}, [row_hash_sha3] = 0x{}, [row_mac] = N'{}' \
                 WHERE [id] = N'obs-1' AND [version_id] = 2",
                fhir_mssql_store::chain::hex_encode(&orig_256),
                fhir_mssql_store::chain::hex_encode(&orig_3),
                orig_mac
            ))
            .await
            .expect("restore row");
    }
    assert!(
        store
            .verify_audit()
            .await
            .expect("clean after restore")
            .is_empty()
    );

    drop(raw);
    store.drop_schema().await.expect("drop");
}

/// M3.16c / T11.8: `chain_witness` is deterministic across reads, keyed when
/// configured, detects tail truncation that per-row chain verification alone
/// cannot see, and updates cleanly after `purge`.
#[tokio::test]
async fn chain_witness_is_deterministic_keyed_and_detects_truncation() {
    let schema = "fhir_mssql_store_witness";
    let Some(unkeyed) = fresh(schema).await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    unkeyed.init("witness").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();
    unkeyed
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    unkeyed
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");

    let unkeyed_a = unkeyed.chain_witness().await.expect("witness a");
    let unkeyed_b = unkeyed.chain_witness().await.expect("witness b");
    assert_eq!(unkeyed_a, unkeyed_b, "witness must be deterministic");
    assert!(unkeyed_a.starts_with("1:"), "{unkeyed_a}");
    unkeyed.emit_checkpoint("test").await;

    let map = sampled("r5", schema, &["Observation", "Patient"]).expect("map");
    let keyed = MsSqlStore::connect(&dsn().expect("dsn"), map)
        .await
        .expect("connect keyed")
        .with_chain_keys(test_keys("ci"));
    let keyed_before = keyed.chain_witness().await.expect("keyed witness");
    assert!(keyed_before.starts_with("ci:"), "{keyed_before}");
    assert_ne!(keyed_before, unkeyed_a);
    keyed.emit_checkpoint("test-keyed").await;

    keyed
        .exec_raw(&format!(
            "DROP TRIGGER [{schema}].[observation_history_append_only_del_trg_ix]"
        ))
        .await
        .expect("drop delete trigger");
    keyed
        .exec_raw(&format!(
            "DELETE FROM [{schema}].[observation_history] WHERE [id] = N'obs-1' AND [version_id] = 2"
        ))
        .await
        .expect("truncate tail row");

    assert!(
        keyed.verify_audit().await.expect("verify").is_empty(),
        "truncated v1 chain still verifies internally"
    );
    let keyed_after_trunc = keyed.chain_witness().await.expect("witness after trunc");
    assert_ne!(keyed_after_trunc, keyed_before);

    let report = keyed
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(report.existed);
    assert!(
        keyed
            .verify_audit()
            .await
            .expect("verify after purge")
            .is_empty()
    );
    assert_ne!(
        keyed.chain_witness().await.expect("witness after purge"),
        keyed_after_trunc
    );

    keyed.drop_schema().await.expect("drop");
}

/// M3.16d / T11.8: `resign_history` counter-signs every row atomically so a
/// retired key can be dropped safely, catches tampered counter-signs, and
/// refuses unkeyed or broken chains.
#[tokio::test]
async fn resign_history_retires_a_compromised_key_and_refuses_unkeyed_or_tampered_chains() {
    use fhir_mssql_store::chain::{ChainKey, KeyRing, ResignPolicy};
    use tokio_util::compat::TokioAsyncWriteCompatExt as _;

    let schema = "fhir_mssql_store_resign";
    let Some(unkeyed) = fresh(schema).await else {
        return;
    };
    unkeyed.init("resign").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();

    let err = unkeyed
        .resign_history(&audit, "no signer", ResignPolicy::Strict)
        .await
        .expect_err("unkeyed resign must fail");
    assert!(err.to_string().contains("signing key"), "{err}");

    let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).expect("k1");
    let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).expect("k2");
    let k3 = ChainKey::from_hex("k3", &"33".repeat(32)).expect("k3");
    let map = sampled("r5", schema, &["Observation", "Patient"]).expect("map");
    let dsn_str = dsn().expect("dsn");

    let s1 = MsSqlStore::connect(&dsn_str, map.clone())
        .await
        .expect("connect k1")
        .with_chain_keys(KeyRing::new(vec![k1.clone()]));
    s1.put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    s1.put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    s1.delete("Observation", "obs-1", &audit)
        .await
        .expect("v3 delete");

    let both = MsSqlStore::connect(&dsn_str, map.clone())
        .await
        .expect("connect k2+k1")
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

    let cfg = mssql_driver::Config::from_ado_string(&dsn_str).expect("ado");
    let tcp = tokio::net::TcpStream::connect(cfg.get_addr())
        .await
        .expect("tcp");
    tcp.set_nodelay(true).expect("nodelay");
    let mut raw = mssql_driver::Client::connect(cfg, tcp.compat_write())
        .await
        .expect("raw connect");
    let cs_count: i32 = raw
        .query(
            format!("SELECT COUNT(*) FROM [{schema}].[fhir_mssql_countersign]"),
            &[],
        )
        .await
        .expect("count cs")
        .into_row()
        .await
        .expect("row")
        .expect("present")
        .get::<i32, _>(0)
        .expect("i32");
    assert_eq!(cs_count, 3, "repeat resign must not duplicate rows");
    let orig_hist_macs: i32 = raw
        .query(
            format!(
                "SELECT COUNT(*) FROM [{schema}].[observation_history] WHERE [row_mac] LIKE N'k1:%'"
            ),
            &[],
        )
        .await
        .expect("count hist")
        .into_row()
        .await
        .expect("row")
        .expect("present")
        .get::<i32, _>(0)
        .expect("i32");
    assert_eq!(orig_hist_macs, 3, "historical row_mac tags stay intact");

    let only_k2 = MsSqlStore::connect(&dsn_str, map.clone())
        .await
        .expect("connect k2")
        .with_chain_keys(KeyRing::new(vec![k2.clone()]));
    assert!(
        only_k2
            .verify_audit()
            .await
            .expect("verify under k2 only")
            .is_empty()
    );

    let orig_cs: String = raw
        .query(
            format!(
                "SELECT [row_mac] FROM [{schema}].[fhir_mssql_countersign] WHERE [id] = N'obs-1' AND [version_id] = 2"
            ),
            &[],
        )
        .await
        .expect("read cs")
        .into_row()
        .await
        .expect("row")
        .expect("present")
        .get::<&str, _>(0)
        .expect("str")
        .to_string();
    only_k2
        .exec_raw(&format!(
            "UPDATE [{schema}].[fhir_mssql_countersign] SET [row_mac] = N'k2:00' WHERE [id] = N'obs-1' AND [version_id] = 2"
        ))
        .await
        .expect("corrupt cs");
    let cs_breaks = only_k2.verify_audit().await.expect("verify bad cs");
    assert_eq!(cs_breaks.len(), 1, "{cs_breaks:?}");
    assert_eq!(cs_breaks[0].algorithm, "hmac-sha256");

    only_k2
        .exec_raw(&format!(
            "UPDATE [{schema}].[fhir_mssql_countersign] SET [row_mac] = N'{orig_cs}' WHERE [id] = N'obs-1' AND [version_id] = 2"
        ))
        .await
        .expect("restore cs");
    only_k2
        .exec_raw(&format!(
            "DROP TRIGGER [{schema}].[observation_history_append_only_upd_trg_ix]"
        ))
        .await
        .expect("drop upd trigger");
    only_k2
        .exec_raw(&format!(
            "UPDATE [{schema}].[observation_history] SET [actor] = N'forger' WHERE [id] = N'obs-1' AND [version_id] = 2"
        ))
        .await
        .expect("tamper history");

    let k3_store = MsSqlStore::connect(&dsn_str, map)
        .await
        .expect("connect k3+k2")
        .with_chain_keys(KeyRing::new(vec![k3, k2]));
    let err = k3_store
        .resign_history(&audit, "laundering test", ResignPolicy::Strict)
        .await
        .expect_err("must refuse broken chain");
    assert!(err.to_string().contains("refusing to re-sign"), "{err}");
    let k3_cs: i32 = raw
        .query(
            format!(
                "SELECT COUNT(*) FROM [{schema}].[fhir_mssql_countersign] WHERE [row_mac] LIKE N'k3:%'"
            ),
            &[],
        )
        .await
        .expect("count k3")
        .into_row()
        .await
        .expect("row")
        .expect("present")
        .get::<i32, _>(0)
        .expect("i32");
    assert_eq!(k3_cs, 0, "aborted resign must write zero k3 countersigns");
    k3_store.emit_checkpoint("after-tamper").await;

    drop(raw);
    k3_store.drop_schema().await.expect("drop");
}

/// M3.16d: a row no held key vouches for is signed only when the caller has
/// accepted exactly that many, and a refusal signs nothing.
#[tokio::test]
async fn resign_history_signs_rows_nobody_vouches_for_only_when_their_count_is_accepted() {
    use fhir_mssql_store::chain::{ChainKey, KeyRing, ResignPolicy};

    let schema = "fhir_mssql_store_resign_policy";
    let Some(unkeyed) = fresh(schema).await else {
        return;
    };
    unkeyed.init("resign").await.expect("init");
    let audit = fhir_mssql_store::Audit::default();
    let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).expect("k1");
    let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).expect("k2");
    let with = |key: ChainKey| async {
        fresh_handle(schema)
            .await
            .with_chain_keys(KeyRing::new(vec![key]))
    };
    // Two rows without a tag, and one signed by a key that is then not held.
    unkeyed
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");
    unkeyed
        .put(&observation("obs-1", "amended"), &audit)
        .await
        .expect("v2");
    with(k1)
        .await
        .put(&observation("obs-2", "final"), &audit)
        .await
        .expect("signed by k1");

    let store = with(k2).await;
    let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
        absent,
        unverifiable,
    };
    for policy in [
        ResignPolicy::Strict,
        accept(2, 0),
        accept(1, 1),
        accept(3, 1),
    ] {
        let err = store
            .resign_history(&audit, "first signing", policy)
            .await
            .expect_err("the counts were not accepted")
            .to_string();
        assert!(
            err.contains("2 row(s) without a tag") && err.contains("1 signed by a key not held"),
            "{err}"
        );
    }
    let signed = format!("(SELECT COUNT(*) FROM [{schema}].[fhir_mssql_countersign])");
    holds(&store, &format!("{signed} = 0")).await;

    assert_eq!(
        store
            .resign_history(&audit, "first signing", accept(2, 1))
            .await
            .expect("accepted"),
        3
    );
    // Every row is now vouched for by the held key.
    assert_eq!(
        store
            .resign_history(&audit, "again", ResignPolicy::Strict)
            .await
            .expect("strict"),
        3
    );
    holds(&store, &format!("{signed} = 3")).await;
    store.drop_schema().await.expect("drop");
}

/// Another handle on a schema that is already installed.
async fn fresh_handle(schema: &str) -> MsSqlStore {
    MsSqlStore::connect(
        &dsn().expect("dsn"),
        sampled("r5", schema, &["Observation", "Patient"]).expect("map"),
    )
    .await
    .expect("connect")
}

/// Assert a SQL condition on the server.
async fn holds(store: &MsSqlStore, condition: &str) {
    store
        .exec_raw(&format!(
            "IF NOT ({condition}) THROW 50001, 'the condition does not hold', 1"
        ))
        .await
        .unwrap_or_else(|e| panic!("{condition}: {e}"));
}

/// M3.16c, M3.18: purge and re-sign finish on a pool that opens a single
/// connection, the witness included, and a resource already deleted counts as
/// one that existed.
#[tokio::test]
async fn purge_and_resign_complete_and_log_a_witness_on_a_pool_of_one() {
    use fhir_mssql_store::chain::ResignPolicy;

    let schema = "fhir_mssql_store_pool_of_one";
    let Some(setup) = fresh(schema).await else {
        return;
    };
    setup.init("one").await.expect("init");
    let store = MsSqlStore::connect_with_max(
        &dsn().expect("dsn"),
        sampled("r5", schema, &["Observation", "Patient"]).expect("map"),
        std::num::NonZeroU32::MIN,
    )
    .await
    .expect("connect")
    .with_chain_keys(test_keys("ci"));
    let audit = fhir_mssql_store::Audit::default();
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("put");

    let sink = crate::redaction::Captured::default();
    let writer = sink.clone();
    let _guard = crate::redaction::capture_log(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::INFO)
            .finish(),
    );
    store
        .resign_history(&audit, "rotation", ResignPolicy::Strict)
        .await
        .expect("resign");
    store
        .delete("Observation", "obs-1", &audit)
        .await
        .expect("delete");
    let report = store
        .purge("Observation", "obs-1", &audit)
        .await
        .expect("purge");
    assert!(report.existed, "its history was still there to erase");
    assert_eq!(report.versions_erased, 2);

    let logged = sink.text();
    let line = |reason: &str| {
        logged
            .lines()
            .find(|l| l.contains("audit_checkpoint") && l.contains(reason))
            .unwrap_or_else(|| panic!("no checkpoint for {reason}:\n{logged}"))
    };
    for reason in ["after-resign", "after-purge"] {
        assert!(line(reason).contains("witness="), "{logged}");
    }
    assert!(
        line("after-purge").contains("history not verified"),
        "a purge must not claim a verification it did not make: {logged}"
    );
    setup.drop_schema().await.expect("drop");
}
