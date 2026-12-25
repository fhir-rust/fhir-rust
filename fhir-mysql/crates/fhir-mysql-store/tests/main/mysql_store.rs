//! The MySQL store, exercised against a real server (T64).
//!
//! Needs `FHIR_MYSQL_TEST_DSN`; `scripts/db.sh up` prints it. Skips silently
//! without one, which is the convention the rest of the suite uses — and the
//! reason `doc/containers.md` warns that a live test finishing in 0.00s did not
//! run.

use std::sync::Arc;

use fhir_mysql_map::model::RelMap;
use fhir_mysql_store::mysql::MySqlStore;

use crate::common;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

fn relmap(version: &str) -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mysql-map/assets")
        .join(format!("fhir-mysql-relmap-{version}.json.gz"));
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// A map trimmed to the resource types a test actually uses.
///
/// Creating every InnoDB table takes tens of minutes — slow enough that the DDL
/// suite samples too. Named rather than counted: taking "the first six" is
/// alphabetical, so it silently excludes `Observation` and every test then fails
/// with `unknown resource type`, which looks like a store bug and is not.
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

async fn fresh(schema: &str) -> Option<MySqlStore> {
    let map = sampled("r5", schema, &["Observation", "Patient"])?;
    let store = MySqlStore::connect(&dsn()?, map).await.expect("connect");
    store.drop_schema().await.expect("drop");
    Some(store)
}

#[tokio::test]
async fn connect_fails_loudly_on_a_bad_dsn() {
    if dsn().is_none() {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    }
    let map = relmap("r5").expect("relmap");
    // A store that constructs successfully and only fails at first use is a
    // worse diagnostic than a connection error at startup.
    let err = MySqlStore::connect("mysql://root@127.0.0.1:1/", map)
        .await
        .expect_err("connecting to a dead port should fail");
    assert!(
        matches!(err, fhir_mysql_store::StoreError::Pool(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn init_installs_tables_and_triggers() {
    let Some(store) = fresh("fhir_mysql_store_init").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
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
    assert!(tables > 20, "expected a schema, got {tables} tables");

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
    store.close().await.expect("close");
}

/// `G2.5`: `init` no-ops when the installed checksum matches and refuses a
/// schema installed from a different artifact (**F-166**).
#[tokio::test]
async fn init_is_a_no_op_for_the_same_artifact_and_refuses_another() {
    let Some(store) = fresh("fhir_mysql_store_idem").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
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
    assert!(!msg.contains("partial"), "no statement ran: {msg}");

    assert_eq!(store.table_count().await.expect("count"), before);
    assert_eq!(
        store.installed_checksum().await.expect("probe"),
        Some("first".to_string())
    );

    store.drop_schema().await.expect("drop");
    store.close().await.expect("close");
}

#[tokio::test]
async fn a_failed_install_reports_how_far_it_got() {
    // MySQL commits DDL implicitly, so a failed install leaves a partial schema
    // (M14.22). That is a real regression from PostgreSQL, and the error has to
    // say so — an operator cleaning up needs to know whether the database is
    // empty or half-built.
    let Some(store) = fresh("fhir_mysql_store_partial").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("first").await.expect("first install");
    let before = store.table_count().await.expect("count");
    // Make the schema look like an install that stopped before it recorded
    // its checksum: with one recorded, a second `init` is answered before any
    // statement runs (G2.5). Over a separate connection, because the store
    // deliberately exposes no raw exec.
    {
        use mysql_async::prelude::Queryable;
        let pool = mysql_async::Pool::new(dsn().expect("dsn").as_str());
        let mut c = pool.get_conn().await.expect("conn");
        c.query_drop(
            "DELETE FROM `fhir_mysql_store_partial`.`fhir_mysql_meta` WHERE `key` = 'map_checksum'",
        )
        .await
        .expect("forget the checksum");
        drop(c);
        pool.disconnect().await.expect("disconnect");
    }
    assert_eq!(store.installed_checksum().await.expect("probe"), None);

    let err = store
        .init("second")
        .await
        .expect_err("installing over existing tables must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("already exists") || msg.contains("installing schema"),
        "unhelpful error: {msg}"
    );
    assert!(
        msg.contains("partial") && msg.contains("M14.22"),
        "the error must say the schema is left partial and cite why:\n{msg}"
    );

    // And the tables really are still there — the claim in the message is true.
    assert_eq!(
        store.table_count().await.expect("count"),
        before,
        "table count changed after a failed install"
    );

    store.drop_schema().await.expect("drop");
    store.close().await.expect("close");
}

/// Parsed from text, not built with `serde_json::json!`: the macro turns `9.60`
/// into an `f64` literal at compile time, so the trailing zero would be gone
/// before any store saw it. M3.6 is about preserving what was *parsed*.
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
    let Some(store) = fresh("fhir_mysql_store_rt").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("rt").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

    let src = observation("obs-1", "final");
    let put = store.put(&src, &audit).await.expect("put");
    assert_eq!(put.id, "obs-1");
    assert_eq!(put.version_id, 1);
    assert_eq!(put.kind, fhir_mysql_store::mysql::PutKind::Created);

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

    // M3.6: 9.60 must not come back as 9.6. TEXT storage is what makes this
    // possible; DECIMAL would have padded it and DOUBLE would have rounded it.
    assert_eq!(
        got["valueQuantity"]["value"].to_string(),
        "9.60",
        "decimal precision lost"
    );

    store.drop_schema().await.expect("drop");
    store.close().await.expect("close");
}

#[tokio::test]
async fn rewrite_replaces_children_and_bumps_the_version() {
    let Some(store) = fresh("fhir_mysql_store_rw").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("rw").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("v1");

    // One fewer note: the removed child row must be gone, not shadowed. That is
    // what ON DELETE CASCADE buys, and it only works because the foreign keys
    // are real.
    let mut v2 = observation("obs-1", "amended");
    v2["note"] = serde_json::from_str(r#"[{"text":"only"}]"#).expect("json");
    let put = store.put(&v2, &audit).await.expect("v2");
    assert_eq!(put.version_id, 2);
    assert_eq!(put.kind, fhir_mysql_store::mysql::PutKind::Updated);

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
    store.close().await.expect("close");
}

#[tokio::test]
async fn extensions_get_distinct_surrogate_keys() {
    // The surrogate is the primary key on Ext/Deep (M14.12). If two rows hashed
    // alike the second would be rejected as a duplicate, and the loss would look
    // like a shredding bug rather than a key collision — so this checks that a
    // resource with several extensions round-trips whole.
    let Some(store) = fresh("fhir_mysql_store_ext").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("ext").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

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
    store.close().await.expect("close");
}

/// A throwaway key, deliberately constant: it protects nothing in a test, and a
/// generated one would make failures unreproducible.
fn test_keys(id: &str) -> fhir_mysql_store::chain::KeyRing {
    let k = fhir_mysql_store::chain::ChainKey::from_hex(
        id,
        "4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f",
    )
    .expect("key parses");
    fhir_mysql_store::chain::KeyRing::new(vec![k])
}

async fn fresh_keyed(schema: &str, keys: fhir_mysql_store::chain::KeyRing) -> Option<MySqlStore> {
    let map = sampled("r5", schema, &["Observation", "Patient"])?;
    let store = MySqlStore::connect(&dsn()?, map)
        .await
        .expect("connect")
        .with_chain_keys(keys);
    store.drop_schema().await.expect("drop");
    Some(store)
}

#[tokio::test]
async fn history_and_vread_distinguish_a_deletion() {
    let Some(store) = fresh("fhir_mysql_store_hist").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("hist").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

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
    // 'C' and 'U' are distinct, and the op is part of the hashed preimage, so it
    // cannot be corrected after the fact.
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
    store.close().await.expect("close");
}

#[tokio::test]
async fn verify_audit_accepts_a_clean_chain_and_catches_tampering() {
    let Some(store) = fresh_keyed("fhir_mysql_store_verify", test_keys("ci")).await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("verify").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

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
    // tamperer has to drop it first — which is exactly the deliberate act M3.17
    // is designed to make visible.
    let dsn = dsn().expect("dsn");
    let raw = MySqlStore::connect(
        &dsn,
        sampled("r5", "fhir_mysql_store_verify", &["Observation"]).expect("map"),
    )
    .await
    .expect("connect");
    raw.exec_raw(
        "DROP TRIGGER `fhir_mysql_store_verify`.`observation_history_append_only_upd_trg_ix`",
    )
    .await
    .expect("drop trigger");
    raw.exec_raw(
        "UPDATE `fhir_mysql_store_verify`.`observation_history` \
         SET `actor` = 'not-me' WHERE `version_id` = 1",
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
    raw.close().await.expect("close raw");
    store.close().await.expect("close");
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
    let Some(store) = fresh("fhir_mysql_store_search").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("search").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();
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
    // "9" > "10", so gt9 would miss both larger values.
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
    store.close().await.expect("close");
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
    let q = fhir_mysql_store::mysql_search::build_search_sql(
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
    // And the emitted SQL is MySQL's dialect, not the one it was forked from.
    assert!(
        !q.sql.contains("::text"),
        "PostgreSQL cast survived: {}",
        q.sql
    );
    assert!(!q.sql.contains("ILIKE"), "ILIKE survived: {}", q.sql);
    assert!(
        !q.sql.contains('"'),
        "double-quoted identifier survived: {}",
        q.sql
    );
    assert!(
        q.sql.contains('`'),
        "identifiers are not backquoted: {}",
        q.sql
    );
    assert!(q.sql.contains('?'), "no bound placeholders: {}", q.sql);
}

#[tokio::test]
async fn purge_erases_history_and_leaves_a_verifiable_hole() {
    let Some(store) = fresh_keyed("fhir_mysql_store_purge", test_keys("ci")).await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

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

    // ...but the erasure left evidence that it happened. A hole you can see is
    // the point: silence would be indistinguishable from never existing.
    let h = store
        .history("Observation", "obs-1")
        .await
        .expect("history");
    assert_eq!(h.len(), 1, "expected exactly the tombstone");
    assert_eq!(h[0].op, 'X');
    assert!(h[0].resource.is_none());
    assert_eq!(h[0].version_id, 3, "the tombstone continues the numbering");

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
    store.close().await.expect("close");
}

#[tokio::test]
async fn a_put_past_the_last_version_number_is_refused() {
    let Some(store) = fresh("fhir_mysql_store_vmax").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("vmax").await.expect("init");
    store
        .exec_raw(
            "INSERT INTO `fhir_mysql_store_vmax`.`observation_history` \
             (`id`, `version_id`, `last_updated`, `op`, `actor`) \
             VALUES ('obs-1', 9223372036854775807, '2020-01-01', 'C', 'seed')",
        )
        .await
        .expect("seed the last version");
    let err = store
        .put(
            &observation("obs-1", "final"),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect_err("no version number is left");
    assert!(
        matches!(&err, fhir_mysql_store::StoreError::Unsupported(m) if m.contains("overflow")),
        "{err:?}"
    );
    assert!(
        store
            .get("Observation", "obs-1")
            .await
            .expect("get")
            .is_none(),
        "a refused put must write nothing"
    );
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn history_cannot_be_deleted_without_the_erasure_flag() {
    // The session variable is what separates a sanctioned erasure from a stray
    // DELETE. It is per-connection, which is exactly why `purge` holds one
    // connection for the whole operation — a flag set on a pooled connection and
    // a delete issued on another would look like a broken trigger.
    let Some(store) = fresh("fhir_mysql_store_flag").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("flag").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();
    store
        .put(&observation("obs-1", "final"), &audit)
        .await
        .expect("put");

    let err = store
        .exec_raw("DELETE FROM `fhir_mysql_store_flag`.`observation_history` WHERE `id` = 'obs-1'")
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
    store.close().await.expect("close");
}

#[tokio::test]
async fn disclosures_are_recorded() {
    let Some(store) = fresh("fhir_mysql_store_log").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.init("log").await.expect("init");
    assert_eq!(store.access_log_len().await.expect("len"), 0);

    let rec = fhir_mysql_store::AccessRecord {
        audit: fhir_mysql_store::Audit {
            actor: "dr-who".into(),
            actor_source: Some("header:X-Fhir-Mysql-Principal".into()),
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
    store.log_access_batch(&[miss]).await.expect("batch");

    assert_eq!(store.access_log_len().await.expect("len"), 2);

    store.drop_schema().await.expect("drop");
    store.close().await.expect("close");
}

/// M3.18a: a tombstone records who erased what and why, so a later purge of
/// the same id must not erase it.
#[tokio::test]
async fn a_second_purge_keeps_the_first_tombstone() {
    let Some(store) = fresh_keyed("fhir_mysql_store_purge_twice", test_keys("ci")).await else {
        return;
    };
    store.init("purge").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();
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
    store.close().await.expect("close");
}

/// `X15.11` + `T11.8`: a foreign verifier reading only the raw history table
/// over `mysql_async` recomputes SHA-256, SHA3-256, and HMAC-SHA-256, and
/// single-column tampering on `row_hash`, `row_hash_sha3`, or `row_mac` is
/// isolated by algorithm.
#[tokio::test]
async fn foreign_verifier_recomputes_chain_and_isolates_each_algorithm() {
    use mysql_async::prelude::Queryable;

    let Some(store) = fresh_keyed("fhir_mysql_store_foreign", test_keys("ci")).await else {
        return;
    };
    store.init("foreign").await.expect("init");
    let audit = fhir_mysql_store::Audit::principal("clinician-1", "test");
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

    let raw_pool = mysql_async::Pool::new(dsn().expect("dsn").as_str());
    let mut raw = raw_pool.get_conn().await.expect("raw conn");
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
    let rows: Vec<HistRow> = raw
        .query(
            "SELECT `id`, `version_id`, DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'), \
                    `op`, `resource`, `actor`, `row_hash`, `row_hash_sha3`, `row_mac` \
             FROM `fhir_mysql_store_foreign`.`observation_history` ORDER BY `id`, `version_id`",
        )
        .await
        .expect("query raw history");
    assert_eq!(rows.len(), 3);

    let key = fhir_mysql_store::chain::ChainKey::from_hex("ci", &"4f".repeat(32)).expect("key");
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
            fhir_mysql_map::canon::canonicalize(&v)
        });
        let pre =
            fhir_mysql_store::chain::preimage(id, *version_id, ts, op, canon.as_deref(), actor);
        let (want_256, want_3) =
            fhir_mysql_store::chain::link(prior_256.as_deref(), prior_3.as_deref(), &pre);
        let want_mac = fhir_mysql_store::chain::mac(&key, prior_256.as_deref(), &pre);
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

    raw.query_drop(
        "DROP TRIGGER `fhir_mysql_store_foreign`.`observation_history_append_only_upd_trg_ix`",
    )
    .await
    .expect("drop update trigger");

    let zero_hex = "00".repeat(32);
    let bad_mac = format!("ci:{zero_hex}");
    for (alg, set_clause) in [
        ("sha256", format!("`row_hash` = UNHEX('{zero_hex}')")),
        ("sha3-256", format!("`row_hash_sha3` = UNHEX('{zero_hex}')")),
        ("hmac-sha256", format!("`row_mac` = '{bad_mac}'")),
    ] {
        raw.query_drop(format!(
            "UPDATE `fhir_mysql_store_foreign`.`observation_history` \
             SET {set_clause} WHERE `id` = 'obs-1' AND `version_id` = 2"
        ))
        .await
        .expect("corrupt single column");
        let breaks = store.verify_audit().await.expect("verify");
        assert_eq!(breaks.len(), 1, "{alg}: {breaks:?}");
        assert_eq!(breaks[0].id, "obs-1");
        assert_eq!(breaks[0].version_id, 2);
        assert_eq!(breaks[0].algorithm, alg);

        raw.query_drop(format!(
            "UPDATE `fhir_mysql_store_foreign`.`observation_history` \
             SET `row_hash` = UNHEX('{}'), `row_hash_sha3` = UNHEX('{}'), `row_mac` = '{}' \
             WHERE `id` = 'obs-1' AND `version_id` = 2",
            fhir_mysql_store::chain::hex_encode(&orig_256),
            fhir_mysql_store::chain::hex_encode(&orig_3),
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
    raw_pool.disconnect().await.expect("disconnect raw");
    store.drop_schema().await.expect("drop");
    store.close().await.expect("close");
}

/// M3.16c / T11.8: `chain_witness` is deterministic across reads, keyed when
/// configured, detects tail truncation that per-row chain verification alone
/// cannot see, and updates cleanly after `purge`.
#[tokio::test]
async fn chain_witness_is_deterministic_keyed_and_detects_truncation() {
    let schema = "fhir_mysql_store_witness";
    let Some(unkeyed) = fresh(schema).await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    unkeyed.init("witness").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();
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
    unkeyed.close().await.expect("close unkeyed");

    let map = sampled("r5", schema, &["Observation", "Patient"]).expect("map");
    let keyed = MySqlStore::connect(&dsn().expect("dsn"), map.clone())
        .await
        .expect("connect keyed")
        .with_chain_keys(test_keys("ci"));
    let keyed_before = keyed.chain_witness().await.expect("keyed witness");
    assert!(keyed_before.starts_with("ci:"), "{keyed_before}");
    assert_ne!(keyed_before, unkeyed_a);
    keyed.emit_checkpoint("test-keyed").await;

    // Tail truncation: drop delete trigger and remove v2; per-row `verify_audit`
    // sees an intact v1 chain while `chain_witness` notices immediately.
    keyed
        .exec_raw(&format!(
            "DROP TRIGGER `{schema}`.`observation_history_append_only_del_trg_ix`"
        ))
        .await
        .expect("drop delete trigger");
    keyed
        .exec_raw(&format!(
            "DELETE FROM `{schema}`.`observation_history` WHERE `id` = 'obs-1' AND `version_id` = 2"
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
    keyed.close().await.expect("close");
}

/// M3.16d / T11.8: `resign_history` counter-signs every row atomically so a
/// retired key can be dropped safely, catches tampered counter-signs, and
/// refuses unkeyed or broken chains.
#[tokio::test]
async fn resign_history_retires_a_compromised_key_and_refuses_unkeyed_or_tampered_chains() {
    use fhir_mysql_store::chain::{ChainKey, KeyRing, ResignPolicy};
    use mysql_async::prelude::Queryable;

    let schema = "fhir_mysql_store_resign";
    let Some(unkeyed) = fresh(schema).await else {
        return;
    };
    unkeyed.init("resign").await.expect("init");
    let audit = fhir_mysql_store::Audit::default();

    let err = unkeyed
        .resign_history(&audit, "no signer", ResignPolicy::Strict)
        .await
        .expect_err("unkeyed resign must fail");
    assert!(err.to_string().contains("signing key"), "{err}");
    unkeyed.close().await.expect("close unkeyed");

    let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).expect("k1");
    let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).expect("k2");
    let k3 = ChainKey::from_hex("k3", &"33".repeat(32)).expect("k3");
    let map = sampled("r5", schema, &["Observation", "Patient"]).expect("map");
    let dsn_str = dsn().expect("dsn");

    let s1 = MySqlStore::connect(&dsn_str, map.clone())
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
    s1.close().await.expect("close k1");

    // Re-sign under k2 while k1 verifies the original tags, then retire k1.
    let both = MySqlStore::connect(&dsn_str, map.clone())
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
    both.close().await.expect("close both");

    let raw_pool = mysql_async::Pool::new(dsn_str.as_str());
    let mut raw = raw_pool.get_conn().await.expect("raw conn");
    let cs_count: i64 = raw
        .query_first(format!(
            "SELECT COUNT(*) FROM `{schema}`.`fhir_mysql_countersign`"
        ))
        .await
        .expect("count countersign")
        .expect("row");
    assert_eq!(cs_count, 3, "repeat resign must not duplicate rows");
    let orig_hist_macs: i64 = raw
        .query_first(format!(
            "SELECT COUNT(*) FROM `{schema}`.`observation_history` WHERE `row_mac` LIKE 'k1:%'"
        ))
        .await
        .expect("count hist macs")
        .expect("row");
    assert_eq!(orig_hist_macs, 3, "historical row_mac tags stay intact");

    // Holding k2 alone verifies cleanly.
    let only_k2 = MySqlStore::connect(&dsn_str, map.clone())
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

    // Tampered counter-signature is reported as `hmac-sha256`.
    let orig_cs: String = raw
        .query_first(format!(
            "SELECT `row_mac` FROM `{schema}`.`fhir_mysql_countersign` WHERE `id` = 'obs-1' AND `version_id` = 2"
        ))
        .await
        .expect("read cs")
        .expect("row");
    raw.query_drop(format!(
        "UPDATE `{schema}`.`fhir_mysql_countersign` SET `row_mac` = 'k2:00' WHERE `id` = 'obs-1' AND `version_id` = 2"
    ))
    .await
    .expect("corrupt cs");
    let cs_breaks = only_k2.verify_audit().await.expect("verify bad cs");
    assert_eq!(cs_breaks.len(), 1, "{cs_breaks:?}");
    assert_eq!(cs_breaks[0].algorithm, "hmac-sha256");

    // Restore valid counter-signature, then tamper with history itself and verify
    // `resign_history` refuses rather than laundering forged rows under k3.
    raw.query_drop(format!(
        "UPDATE `{schema}`.`fhir_mysql_countersign` SET `row_mac` = '{orig_cs}' WHERE `id` = 'obs-1' AND `version_id` = 2"
    ))
    .await
    .expect("restore cs");
    raw.query_drop(format!(
        "DROP TRIGGER `{schema}`.`observation_history_append_only_upd_trg_ix`"
    ))
    .await
    .expect("drop upd trigger");
    raw.query_drop(format!(
        "UPDATE `{schema}`.`observation_history` SET `actor` = 'forger' WHERE `id` = 'obs-1' AND `version_id` = 2"
    ))
    .await
    .expect("tamper history");
    only_k2.close().await.expect("close k2");

    let k3_store = MySqlStore::connect(&dsn_str, map)
        .await
        .expect("connect k3+k2")
        .with_chain_keys(KeyRing::new(vec![k3, k2]));
    let err = k3_store
        .resign_history(&audit, "laundering test", ResignPolicy::Strict)
        .await
        .expect_err("must refuse broken chain");
    assert!(err.to_string().contains("refusing to re-sign"), "{err}");
    let k3_cs: i64 = raw
        .query_first(format!(
            "SELECT COUNT(*) FROM `{schema}`.`fhir_mysql_countersign` WHERE `row_mac` LIKE 'k3:%'"
        ))
        .await
        .expect("count k3")
        .expect("row");
    assert_eq!(k3_cs, 0, "aborted resign must write zero k3 countersigns");
    k3_store.emit_checkpoint("after-tamper").await;

    drop(raw);
    raw_pool.disconnect().await.expect("disconnect raw");
    k3_store.drop_schema().await.expect("drop");
    k3_store.close().await.expect("close");
}
