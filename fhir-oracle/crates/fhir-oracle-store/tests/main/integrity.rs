//! History, delete, purge, the audit chain, the access log, and what happens
//! when stored rows or the schema are not what the store wrote.

use fhir_oracle_store::chain::{ChainKey, KeyRing, ResignPolicy};
use fhir_oracle_store::oracle::OracleStore;
use fhir_oracle_store::{AccessRecord, Audit, StoreError};
use serde_json::{Value, json};

use crate::live::{connect, creds, ids, installed, put, raw, sampled, scalar};

fn patient(id: &str, family: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]})
}

fn key(byte: &str) -> KeyRing {
    KeyRing::new(vec![
        ChainKey::from_hex("k1", &byte.repeat(32)).expect("key"),
    ])
}

async fn keyed(byte: &str) -> OracleStore {
    let store = connect(sampled(&["Patient"])).await.expect("creds");
    store.with_chain_keys(key(byte))
}

/// `(id, version, algorithm, detail)` of every break, sorted.
async fn breaks(store: &OracleStore) -> Vec<(String, i64, String, String)> {
    let mut out: Vec<_> = store
        .verify_audit()
        .await
        .expect("verify")
        .into_iter()
        .map(|b| (b.id, b.version_id, b.algorithm.to_string(), b.detail))
        .collect();
    out.sort();
    out
}

fn both(id: &str, version: i64, detail: &str) -> Vec<(String, i64, String, String)> {
    ["sha256", "sha3-256"]
        .map(|a| (id.to_string(), version, a.to_string(), detail.to_string()))
        .to_vec()
}

/// Run `sql` with the append-only trigger off, as someone with the schema
/// owner's password could.
async fn tamper(store: &OracleStore, sql: &str) {
    let trigger =
        scalar("SELECT trigger_name FROM user_triggers WHERE table_name = 'patient_history'");
    let toggle = |state: &str| format!("ALTER TRIGGER \"R5\".\"{trigger}\" {state}");
    store.exec_raw(&toggle("DISABLE")).await.expect("disable");
    store.exec_raw(sql).await.expect(sql);
    store.exec_raw(&toggle("ENABLE")).await.expect("enable");
}

#[tokio::test]
async fn writes_and_reads_that_cannot_apply_say_so() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();

    for (resource, why) in [
        (json!({"id": "x"}), "no resourceType"),
        (json!({"resourceType": "Patient"}), "no id"),
        (
            json!({"resourceType": "Basic", "id": "x"}),
            "unknown resource type",
        ),
    ] {
        let err = store.put(&resource, &audit).await.expect_err(why);
        assert!(err.to_string().contains(why), "{err}");
    }
    let unknown = [
        store.get("Basic", "x").await.map(drop),
        store.history("Basic", "x").await.map(drop),
        store.vread("Basic", "x", 1).await.map(drop),
        store.delete("Basic", "x", &audit).await.map(drop),
        store.purge("Basic", "x", &audit).await.map(drop),
        store.search("Basic", &[], 1, 0).await.map(drop),
    ];
    for r in unknown {
        assert!(
            matches!(&r, Err(StoreError::Unsupported(m)) if m == "unknown resource type"),
            "{r:?}"
        );
    }

    assert_eq!(
        store
            .delete("Patient", "nobody", &audit)
            .await
            .expect("delete"),
        None
    );
    assert!(
        store
            .history("Patient", "nobody")
            .await
            .expect("history")
            .is_empty()
    );
    assert!(
        store
            .vread("Patient", "nobody", 1)
            .await
            .expect("vread")
            .is_none()
    );

    // Delete, delete again, recreate: the version sequence never restarts.
    put(&store, &patient("p", "One")).await;
    assert_eq!(
        store.delete("Patient", "p", &audit).await.expect("delete"),
        Some(2)
    );
    assert_eq!(
        store.delete("Patient", "p", &audit).await.expect("again"),
        None
    );
    let again = store
        .put(&patient("p", "Two"), &audit)
        .await
        .expect("recreate");
    assert_eq!((again.version_id, again.created), (3, true));
    let ops: Vec<(i64, char)> = store
        .history("Patient", "p")
        .await
        .expect("history")
        .iter()
        .map(|h| (h.version_id, h.op))
        .collect();
    assert_eq!(ops, [(3, 'C'), (2, 'D'), (1, 'C')]);
    assert!(breaks(&store).await.is_empty());

    // `G2.5` (**F-166**): the same artifact again is a no-op, and a different
    // one is refused before any statement runs. A second `init` is not an
    // upgrade either way.
    assert_eq!(store.init("sum").await.expect("the same artifact"), 0);
    let err = store.init("other").await.expect_err("a different artifact");
    assert!(err.to_string().contains("different map"), "{err}");
    assert_eq!(
        store.installed_checksum().await.expect("installed"),
        Some("sum".to_string())
    );

    store.drop_schema().await.expect("drop");
    assert_eq!(store.installed_checksum().await.expect("uninstalled"), None);
    let rec = access(None);
    let err = store.log_access(&rec).await.expect_err("no log table");
    assert!(err.to_string().contains("log_access"), "{err}");
    assert!(
        store.access_log_len().await.is_err(),
        "no log is not an empty log"
    );
    let err = store
        .search("Patient", &[], 1, 0)
        .await
        .expect_err("no table");
    assert!(err.to_string().contains("search:"), "{err}");
    let err = store
        .search_full("Patient", &[], 1, 0, &[], true)
        .await
        .expect_err("no table");
    assert!(err.to_string().contains("count:"), "{err}");
    assert!(store.purge("Patient", "p", &audit).await.is_err());
}

/// A history row at the last version number leaves no next one: every write
/// is an error, not a panic or a wrap.
#[tokio::test]
async fn an_exhausted_version_number_is_an_error() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(&store, &patient("p", "One")).await;
    store
        .exec_raw(
            "INSERT INTO \"R5\".\"patient_history\" \
             (\"id\", \"version_id\", \"last_updated\", \"op\", \"actor\") \
             VALUES ('p', 9223372036854775807, SYSTIMESTAMP, 'U', 'x')",
        )
        .await
        .expect("seed");
    let audit = Audit::default();
    for err in [
        store.put(&patient("p", "Two"), &audit).await.err(),
        store.delete("Patient", "p", &audit).await.err(),
        store.purge("Patient", "p", &audit).await.err(),
    ] {
        let err = err.expect("no next version").to_string();
        assert!(err.contains("version_id"), "{err}");
    }
}

/// A pool that fails to build leaves Instant Client's session age-out thread
/// behind, and the process dies with SIGSEGV in `kpuspConnAgeOut`, taking the
/// rest of the binary with it; `connect_pool` therefore never builds one for a
/// credential that does not connect. The failure is intermittent, so rerun
/// this alone in a loop after touching `pool.rs`.
#[tokio::test]
async fn an_unknown_account_cannot_connect() {
    let Some((_, password, connect_string)) = creds() else {
        return;
    };
    // A user that does not exist, so no real account accrues failed logins.
    let result = OracleStore::connect(
        "NO_SUCH_FHIR_USER",
        password,
        connect_string,
        std::sync::Arc::new(sampled(&["Patient"])),
    )
    .await;
    let err = match result {
        Err(e) => e,
        Ok(store) => store.ping().await.expect_err("no such account"),
    };
    assert!(err.to_string().contains("ORA-"), "{err}");
}

fn access(rtype: Option<&str>) -> AccessRecord {
    AccessRecord {
        audit: Audit {
            actor: "dr-who".into(),
            actor_source: None,
            client: None,
            request_id: Some("req-7".into()),
            reason: None,
        },
        interaction: "search".into(),
        rtype: rtype.map(str::to_string),
        id: None,
        version_id: None,
        outcome: "denied".into(),
        result_count: Some(0),
    }
}

#[tokio::test]
async fn a_batch_of_disclosures_is_stored_field_for_field() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    store
        .log_access_batch(&[access(Some("Patient")), access(None), access(None)])
        .await
        .expect("batch");
    assert_eq!(store.access_log_len().await.expect("len"), 3);
    let first = scalar(
        "SELECT TO_CHAR(\"actor\") || '|' || \"interaction\" || '|' || \"rtype\" || '|' || \
         \"outcome\" || '|' || \"result_count\" || '|' || TO_CHAR(\"request_id\") || '|' || \
         NVL(TO_CHAR(\"version_id\"), 'null') \
         FROM \"fhir_oracle_access_log\" WHERE \"rtype\" IS NOT NULL",
    );
    assert_eq!(first, "dr-who|search|Patient|denied|0|req-7|null");
}

/// `M3.17`, executed rather than reviewed, and again after a purge has used
/// the erasure declaration on a pooled connection.
#[tokio::test]
async fn history_refuses_update_and_delete_before_and_after_a_purge() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(&store, &patient("keep", "Keep")).await;
    put(&store, &patient("gone", "Gone")).await;
    for round in ["before", "after"] {
        for (sql, why) in [
            (
                "UPDATE \"R5\".\"patient_history\" SET \"actor\" = 'x'",
                "UPDATE forbidden",
            ),
            ("DELETE FROM \"R5\".\"patient_history\"", "DELETE forbidden"),
        ] {
            let err = store.exec_raw(sql).await.expect_err(round);
            assert!(err.to_string().contains(why), "{round}: {err}");
        }
        store
            .purge("Patient", "gone", &Audit::default())
            .await
            .expect("purge");
    }
    assert_eq!(store.history("Patient", "keep").await.expect("h").len(), 1);
}

/// `M3.17`, `M14.16b`: `TRUNCATE` fires no row trigger, so a schema trigger
/// refuses it, also for the owner and also during a declared erasure. `MERGE`
/// reaches the row trigger. Other tables of the schema can still be emptied.
#[tokio::test]
async fn history_refuses_truncate_and_merge_even_for_the_owner() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(&store, &patient("p", "One")).await;
    let h = "\"R5\".\"patient_history\"";
    for (sql, why) in [
        (format!("TRUNCATE TABLE {h}"), "TRUNCATE forbidden"),
        (format!("TRUNCATE TABLE {h} CASCADE"), "TRUNCATE forbidden"),
        (
            format!(
                "BEGIN DBMS_APPLICATION_INFO.SET_CLIENT_INFO('fhir_oracle_erasure=on'); \
                 EXECUTE IMMEDIATE 'TRUNCATE TABLE {h}'; END;"
            ),
            "TRUNCATE forbidden",
        ),
        (
            format!(
                "MERGE INTO {h} h USING (SELECT 'p' AS i FROM DUAL) s ON (h.\"id\" = s.i) \
                 WHEN MATCHED THEN UPDATE SET h.\"actor\" = 'forged'"
            ),
            "UPDATE forbidden",
        ),
    ] {
        let err = store.exec_raw(&sql).await.expect_err(&sql);
        assert!(err.to_string().contains(why), "{sql}: {err}");
    }
    assert_eq!(store.history("Patient", "p").await.expect("h").len(), 1);

    store
        .exec_raw("TRUNCATE TABLE \"R5\".\"fhir_oracle_access_log\"")
        .await
        .expect("only history is guarded");
}

fn truncate_guards() -> String {
    scalar(
        "SELECT TO_CHAR(COUNT(*)) FROM user_triggers \
         WHERE base_object_type LIKE 'SCHEMA%' AND triggering_event LIKE 'TRUNCATE%'",
    )
}

/// An install made before the guard existed gains it from `upgrade`, and
/// `drop_schema` leaves nothing behind.
#[tokio::test]
async fn upgrade_adds_the_truncate_guard_and_drop_schema_removes_it() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    assert_eq!(truncate_guards(), "1", "installed by init");
    store
        .exec_raw("DROP TRIGGER \"R5\".\"fhir_oracle_no_truncate_trg\"")
        .await
        .expect("as before 0.7.1");
    assert_eq!(truncate_guards(), "0");
    store.upgrade("next", false).await.expect("upgrade");
    assert_eq!(truncate_guards(), "1", "added by upgrade");
    store.drop_schema().await.expect("drop");
    assert_eq!(truncate_guards(), "0", "removed with the schema");
}

#[tokio::test]
async fn purging_a_deleted_resource_leaves_one_tombstone_that_the_chain_continues_from() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::principal("eraser", "test").with_reason(Some("art-17".into()));
    put(&store, &patient("p", "One")).await;
    store.delete("Patient", "p", &audit).await.expect("delete");

    let report = store.purge("Patient", "p", &audit).await.expect("purge");
    // Already deleted, but its history was still there to erase.
    assert_eq!((report.existed, report.versions_erased), (true, 2));
    let h = store.history("Patient", "p").await.expect("history");
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].version_id, h[0].op), (3, 'P'));
    assert_eq!(
        scalar("SELECT TO_CHAR(\"actor\") || '|' || TO_CHAR(\"reason\") FROM \"patient_history\""),
        "eraser|art-17",
        "the tombstone names who erased and why (M3.18)"
    );

    let next = store.put(&patient("p", "Back"), &audit).await.expect("put");
    assert_eq!(next.version_id, 4);
    assert!(breaks(&store).await.is_empty());

    // The tombstone's own hashes are checked, not taken on trust.
    tamper(
        &store,
        "UPDATE \"R5\".\"patient_history\" SET \"actor\" = 'someone-else' WHERE \"version_id\" = 3",
    )
    .await;
    assert_eq!(
        breaks(&store).await,
        both("p", 3, "erasure tombstone hash does not match")
    );
}

#[tokio::test]
async fn altered_removed_and_unhashed_history_rows_are_reported() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for id in ["altered", "gap", "nulled"] {
        for family in ["A", "B", "C"] {
            put(&store, &patient(id, family)).await;
        }
    }
    assert!(breaks(&store).await.is_empty());

    let h = "\"R5\".\"patient_history\"";
    tamper(
        &store,
        &format!(
            "UPDATE {h} SET \"actor\" = 'forger' WHERE \"id\" = 'altered' AND \"version_id\" = 2"
        ),
    )
    .await;
    tamper(
        &store,
        &format!("DELETE FROM {h} WHERE \"id\" = 'gap' AND \"version_id\" = 2"),
    )
    .await;
    tamper(
        &store,
        &format!(
            "UPDATE {h} SET \"row_hash\" = NULL, \"row_hash_sha3\" = NULL \
             WHERE \"id\" = 'nulled' AND \"version_id\" = 3"
        ),
    )
    .await;

    let mut want = both("altered", 2, "row contents differ from their hash");
    want.extend(both("gap", 3, "row hash and link both differ"));
    want.extend(both("nulled", 3, "row hash is missing"));
    assert_eq!(breaks(&store).await, want);
}

#[tokio::test]
async fn keyed_tags_are_written_on_every_operation_and_checked() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let signed = keyed("11").await;
    let audit = Audit::default();
    put(&signed, &patient("a", "A")).await;
    signed.delete("Patient", "a", &audit).await.expect("delete");
    put(&signed, &patient("b", "B")).await;
    signed.purge("Patient", "b", &audit).await.expect("purge");
    assert_eq!(
        scalar("SELECT COUNT(*) FROM \"patient_history\" WHERE \"row_mac\" LIKE 'k1:%'"),
        "3",
        "create, delete and tombstone are all signed"
    );
    assert!(breaks(&signed).await.is_empty());
    // A process without the key cannot check the tags, which is not a break.
    assert!(breaks(&store).await.is_empty());

    // The same key id with another secret: every tag is wrong.
    let wrong = keyed("22").await;
    let got = breaks(&wrong).await;
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.iter().all(|b| b.2 == "hmac-sha256"), "{got:?}");

    // A tag that is not `<key-id>:<hex>` is logged, not reported.
    tamper(
        &store,
        "UPDATE \"R5\".\"patient_history\" SET \"row_mac\" = 'garbage' WHERE \"id\" = 'a'",
    )
    .await;
    assert!(breaks(&signed).await.is_empty());

    // An untagged row is judged by its counter-signature (`M3.16d`).
    tamper(
        &store,
        "UPDATE \"R5\".\"patient_history\" SET \"row_mac\" = NULL \
         WHERE \"id\" = 'a' AND \"version_id\" = 1",
    )
    .await;
    store
        .exec_raw(
            "INSERT INTO \"R5\".\"fhir_oracle_countersign\" \
             (\"rtype\", \"id\", \"version_id\", \"row_mac\", \"actor\", \"reason\") \
             VALUES ('Patient', 'a', 1, 'k1:00', 'op', 'rotation')",
        )
        .await
        .expect("countersign");
    assert_eq!(
        breaks(&signed).await,
        [(
            "a".to_string(),
            1,
            "hmac-sha256".to_string(),
            "keyed tag does not match".to_string()
        )]
    );

    // A schema older than the countersign table still verifies.
    store
        .exec_raw("DROP TABLE \"R5\".\"fhir_oracle_countersign\"")
        .await
        .expect("drop countersign");
    assert!(breaks(&signed).await.is_empty());
}

/// Contained resources, values past the recursion limit (the deep spill),
/// integers, extensions of several kinds, and text longer than the folded
/// column can hold all come back as written.
#[tokio::test]
async fn spilled_and_contained_content_round_trips_and_long_text_stays_searchable() {
    let Some(store) = installed(&["Patient", "Observation"]).await else {
        return;
    };
    let ext = |v: &str, value: Value| {
        let mut e = json!({"url": "http://x.example/e"});
        e[v] = value;
        e
    };
    // `Identifier.assigner.identifier` recurses, so it spills to the deep
    // table, here with a string, a boolean, a number and a null.
    let spilled = json!({"value": "inner", "assigner": {"display": "registry"},
        "extension": [ext("valueBoolean", json!(false)), ext("valueDecimal", json!(2.5))],
        "use": "official"});
    let long = "é".repeat(600);
    let docs = [
        json!({"resourceType": "Patient", "id": "q",
               "identifier": [{"value": "outer", "assigner": {"identifier": spilled}}]}),
        json!({"resourceType": "Observation", "id": "o", "status": "final",
               "code": {"text": "count"}, "valueInteger": 42,
               "contained": [{"resourceType": "Patient", "id": "c1"},
                             {"resourceType": "Patient", "id": "c2", "active": true}],
               "subject": {"reference": "#c1"}}),
        json!({"resourceType": "Patient", "id": "p",
               "extension": [ext("valueInteger", json!(7)), ext("valueBoolean", json!(true)),
                             ext("valueString", json!("s")), ext("valueDecimal", json!(1.5))],
               "name": [{"family": long, "given": ["a", null],
                         "_given": [null, {"extension": [ext("valueCode", json!("x"))]}]}]}),
    ];
    for doc in &docs {
        put(&store, doc).await;
        let rtype = doc["resourceType"].as_str().expect("type");
        let id = doc["id"].as_str().expect("id");
        let got = store.get(rtype, id).await.expect("get").expect("stored");
        assert_eq!(&got, doc, "{rtype} did not round trip");
    }
    assert!(
        scalar("SELECT COUNT(*) FROM \"patient_deep\"") != "0",
        "the fixture must reach the deep table"
    );
    assert_eq!(
        ids(&store, "Patient", &[("family", &"e".repeat(449))]).await,
        ["p"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("family:exact", &long)]).await,
        ["p"]
    );
    assert_eq!(
        ids(&store, "Observation", &[("subject", "#c1")]).await,
        ["o"]
    );
}

/// A stored value the store could not have written fails the read (RCA-IN-6);
/// it is never replaced by a default or silently dropped.
#[tokio::test]
async fn corrupt_rows_fail_the_read() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(
        &store,
        &json!({"resourceType": "Patient", "id": "p",
                "contained": [{"resourceType": "Patient", "id": "c"}],
                "extension": [{"url": "http://x.example/e", "valueString": "v"}]}),
    )
    .await;
    let conn = raw();
    // (table, column, corrupt value, what the error says)
    let cases = [
        ("patient_ext", "v_kind", "'q'", "unknown leaf kind"),
        ("patient_ext", "ords", "HEXTORAW('FF')", "ords not utf8"),
        ("patient_ext", "ords", "HEXTORAW('7B787D')", "bad ords"),
        ("patient_ext", "ext_ord", "99999", "ext_ord out of range"),
        (
            "patient_contained",
            "ord",
            "99999",
            "contained ord out of range",
        ),
        ("patient_contained", "resource", "'{'", "contained:"),
    ];
    for (table, column, bad, why) in cases {
        let keep = format!("{table}_keep");
        let exec = |sql: String| {
            conn.execute(&sql, &[])
                .unwrap_or_else(|e| panic!("{e}: {sql}"));
            conn.commit().expect("commit");
        };
        exec(format!(
            "CREATE TABLE \"{keep}\" AS SELECT * FROM \"{table}\""
        ));
        exec(format!("UPDATE \"{table}\" SET \"{column}\" = {bad}"));
        let err = store.get("Patient", "p").await.expect_err(why);
        assert!(err.to_string().contains(why), "{column}={bad}: {err}");
        exec(format!(
            "UPDATE \"{table}\" t SET \"{column}\" = (SELECT k.\"{column}\" FROM \"{keep}\" k \
             WHERE k.\"rid\" = t.\"rid\")"
        ));
        exec(format!("DROP TABLE \"{keep}\" PURGE"));
        assert!(store.get("Patient", "p").await.expect(column).is_some());
    }

    // History content that is not JSON fails both ways of reading it.
    store
        .exec_raw(
            "INSERT INTO \"R5\".\"patient_history\" \
             (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \"actor\") \
             VALUES ('bad', 8, SYSTIMESTAMP, 'U', 'not json', 'x')",
        )
        .await
        .expect("plant");
    let err = store.history("Patient", "bad").await.expect_err("history");
    assert!(err.to_string().contains("history 8"), "{err}");
    let err = store.vread("Patient", "bad", 8).await.expect_err("vread");
    assert!(err.to_string().contains("history 8"), "{err}");
}

/// `M14.14` / `M3.4a` (**F-177**): a 255-byte ordinal path (`RAW(255)`) stores
/// and reconstructs intact, while 256 bytes fails before SQL with no rows
/// written.
#[tokio::test]
async fn ordinal_path_255_fits_and_256_fails_before_sql() {
    let Some(store) = installed(&["QuestionnaireResponse"]).await else {
        return;
    };
    let build_qr = |id: &str, leaf_siblings: usize| {
        let children: Vec<Value> = (1..=leaf_siblings)
            .map(|n| json!({"linkId": format!("child-{n}")}))
            .collect();
        let mut item = json!({"linkId": "parent", "item": children});
        for lvl in (1..84).rev() {
            item = json!({"linkId": format!("lvl-{lvl}"), "item": [item]});
        }
        json!({
            "resourceType": "QuestionnaireResponse",
            "id": id,
            "status": "completed",
            "questionnaire": "http://example.test/q",
            "item": [item]
        })
    };

    let fit = build_qr("ords-255", 9);
    put(&store, &fit).await;
    let back = store
        .get("QuestionnaireResponse", "ords-255")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        fhir_oracle_map::canon::canonicalize(&back),
        fhir_oracle_map::canon::canonicalize(&fit)
    );

    let err = store
        .put(&build_qr("ords-256", 10), &Audit::default())
        .await
        .expect_err("256 bytes must fail before SQL");
    assert!(
        matches!(&err, StoreError::Shred(e) if e.to_string().contains("256 bytes")),
        "{err:?}"
    );
    assert!(
        store
            .history("QuestionnaireResponse", "ords-256")
            .await
            .expect("history")
            .is_empty()
    );
}

/// `X15.11` + `T11.8`: a foreign verifier reading only the raw history table
/// over `oracle::Connection` recomputes SHA-256, SHA3-256, and HMAC-SHA-256,
/// and single-column tampering on `row_hash`, `row_hash_sha3`, or `row_mac` is
/// isolated by algorithm.
#[tokio::test]
async fn foreign_verifier_recomputes_chain_and_isolates_each_algorithm() {
    let Some(_base) = installed(&["Patient"]).await else {
        return;
    };
    let signed = keyed("11").await;
    let mut audit = fhir_oracle_store::Audit::principal("clinician-1", "test");
    audit.client = Some("10.0.0.9".into());
    audit.request_id = Some("req-7".into());
    audit.reason = Some("annual review".into());
    for (id, name) in [("p1", "Ámélie"), ("p1", "Zoë"), ("p2", "Plain")] {
        signed.put(&patient(id, name), &audit).await.expect("put");
    }

    let conn = raw();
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
    let rows: Vec<HistRow> = conn
        .query_as::<HistRow>(
            "SELECT \"id\", \"version_id\", \
                    TO_CHAR(\"last_updated\", 'YYYY-MM-DD\"T\"HH24:MI:SS.FF6'), \
                    \"op\", \"resource\", \"actor\", \"row_hash\", \"row_hash_sha3\", \"row_mac\" \
             FROM \"R5\".\"patient_history\" ORDER BY \"id\", \"version_id\"",
            &[],
        )
        .expect("query raw history")
        .collect::<Result<_, _>>()
        .expect("collect raw history");
    assert_eq!(rows.len(), 3);

    let key = ChainKey::from_hex("k1", &"11".repeat(32)).expect("key");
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
            let v: Value = serde_json::from_str(stored).expect("history json");
            fhir_oracle_map::canon::canonicalize(&v)
        });
        let by = fhir_oracle_store::chain::Envelope {
            actor,
            ..fhir_oracle_store::chain::Envelope::from(&audit)
        };
        let pre = fhir_oracle_store::chain::preimage(id, *version_id, ts, op, canon.as_deref(), by);
        let (want_256, want_3) =
            fhir_oracle_store::chain::link(prior_256.as_deref(), prior_3.as_deref(), &pre);
        let want_mac = fhir_oracle_store::chain::mac(&key, prior_256.as_deref(), &pre);
        assert_eq!(row_hash.as_deref(), Some(want_256.as_slice()));
        assert_eq!(row_sha3.as_deref(), Some(want_3.as_slice()));
        assert_eq!(row_mac.as_deref(), Some(want_mac.as_str()));
        if id == "p1" && *version_id == 2 {
            v2_saved = Some((want_256.clone(), want_3.clone(), want_mac));
        }
        prior_256 = Some(want_256);
        prior_3 = Some(want_3);
    }
    let (orig_256, orig_3, orig_mac) = v2_saved.expect("p1 v2");

    let zero_hex = "00".repeat(32);
    let bad_mac = format!("k1:{zero_hex}");
    for (alg, set_clause) in [
        ("sha256", format!("\"row_hash\" = HEXTORAW('{zero_hex}')")),
        (
            "sha3-256",
            format!("\"row_hash_sha3\" = HEXTORAW('{zero_hex}')"),
        ),
        ("hmac-sha256", format!("\"row_mac\" = '{bad_mac}'")),
    ] {
        tamper(
            &signed,
            &format!(
                "UPDATE \"R5\".\"patient_history\" SET {set_clause} \
                 WHERE \"id\" = 'p1' AND \"version_id\" = 2"
            ),
        )
        .await;
        let got = breaks(&signed).await;
        assert_eq!(got.len(), 1, "{alg}: {got:?}");
        assert_eq!(got[0].0, "p1");
        assert_eq!(got[0].1, 2);
        assert_eq!(got[0].2, alg);

        tamper(
            &signed,
            &format!(
                "UPDATE \"R5\".\"patient_history\" \
                 SET \"row_hash\" = HEXTORAW('{}'), \"row_hash_sha3\" = HEXTORAW('{}'), \"row_mac\" = '{}' \
                 WHERE \"id\" = 'p1' AND \"version_id\" = 2",
                fhir_oracle_store::chain::hex_encode(&orig_256),
                fhir_oracle_store::chain::hex_encode(&orig_3),
                orig_mac
            ),
        )
        .await;
    }
    assert!(breaks(&signed).await.is_empty());

    signed.drop_schema().await.expect("drop");
}

/// M3.16c / T11.8: `chain_witness` is deterministic across reads, keyed when
/// configured, detects tail truncation that per-row chain verification alone
/// cannot see, and updates cleanly after `purge`.
#[tokio::test]
async fn chain_witness_is_deterministic_keyed_and_detects_truncation() {
    let Some(unkeyed) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();
    put(&unkeyed, &patient("p1", "One")).await;
    put(&unkeyed, &patient("p1", "Two")).await;

    let unkeyed_a = unkeyed.chain_witness().await.expect("witness a");
    let unkeyed_b = unkeyed.chain_witness().await.expect("witness b");
    assert_eq!(unkeyed_a, unkeyed_b, "witness must be deterministic");
    assert!(unkeyed_a.starts_with("1:"), "{unkeyed_a}");
    unkeyed.emit_checkpoint("test").await;

    let signed = keyed("11").await;
    let keyed_before = signed.chain_witness().await.expect("keyed witness");
    assert!(keyed_before.starts_with("k1:"), "{keyed_before}");
    assert_ne!(keyed_before, unkeyed_a);
    signed.emit_checkpoint("test-keyed").await;

    tamper(
        &signed,
        "DELETE FROM \"R5\".\"patient_history\" WHERE \"id\" = 'p1' AND \"version_id\" = 2",
    )
    .await;
    assert!(
        breaks(&signed).await.is_empty(),
        "truncated v1 chain still verifies internally"
    );
    let keyed_after_trunc = signed.chain_witness().await.expect("witness after trunc");
    assert_ne!(keyed_after_trunc, keyed_before);

    let report = signed.purge("Patient", "p1", &audit).await.expect("purge");
    assert!(report.existed);
    assert!(breaks(&signed).await.is_empty());
    assert_ne!(
        signed.chain_witness().await.expect("witness after purge"),
        keyed_after_trunc
    );

    signed.drop_schema().await.expect("drop");
}

/// M3.16d / T11.8: `resign_history` counter-signs every row atomically so a
/// retired key can be dropped safely, catches tampered counter-signs, and
/// refuses unkeyed or broken chains.
#[tokio::test]
async fn resign_history_retires_a_compromised_key_and_refuses_unkeyed_or_tampered_chains() {
    let Some(unkeyed) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();

    let err = unkeyed
        .resign_history(&audit, "no signer", ResignPolicy::Strict)
        .await
        .expect_err("unkeyed resign must fail");
    assert!(err.to_string().contains("signing key"), "{err}");

    let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).expect("k1");
    let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).expect("k2");
    let k3 = ChainKey::from_hex("k3", &"33".repeat(32)).expect("k3");

    let s1 = connect(sampled(&["Patient"]))
        .await
        .expect("connect k1")
        .with_chain_keys(KeyRing::new(vec![k1.clone()]));
    put(&s1, &patient("p1", "One")).await;
    put(&s1, &patient("p1", "Two")).await;
    s1.delete("Patient", "p1", &audit).await.expect("v3 delete");

    let both = connect(sampled(&["Patient"]))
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
    assert_eq!(
        scalar("SELECT TO_CHAR(COUNT(*)) FROM \"R5\".\"fhir_oracle_countersign\""),
        "3",
        "repeat resign must not duplicate rows"
    );
    assert_eq!(
        scalar(
            "SELECT TO_CHAR(COUNT(*)) FROM \"R5\".\"patient_history\" WHERE \"row_mac\" LIKE 'k1:%'"
        ),
        "3",
        "historical row_mac tags stay intact"
    );

    let only_k2 = connect(sampled(&["Patient"]))
        .await
        .expect("connect k2")
        .with_chain_keys(KeyRing::new(vec![k2.clone()]));
    assert!(breaks(&only_k2).await.is_empty());

    let orig_cs = scalar(
        "SELECT \"row_mac\" FROM \"R5\".\"fhir_oracle_countersign\" WHERE \"id\" = 'p1' AND \"version_id\" = 2",
    );
    only_k2
        .exec_raw(
            "UPDATE \"R5\".\"fhir_oracle_countersign\" SET \"row_mac\" = 'k2:00' WHERE \"id\" = 'p1' AND \"version_id\" = 2",
        )
        .await
        .expect("corrupt cs");
    let cs_breaks = breaks(&only_k2).await;
    assert_eq!(cs_breaks.len(), 1, "{cs_breaks:?}");
    assert_eq!(cs_breaks[0].2, "hmac-sha256");

    only_k2
        .exec_raw(&format!(
            "UPDATE \"R5\".\"fhir_oracle_countersign\" SET \"row_mac\" = '{orig_cs}' WHERE \"id\" = 'p1' AND \"version_id\" = 2"
        ))
        .await
        .expect("restore cs");
    tamper(
        &only_k2,
        "UPDATE \"R5\".\"patient_history\" SET \"actor\" = 'forger' WHERE \"id\" = 'p1' AND \"version_id\" = 2",
    )
    .await;

    let k3_store = connect(sampled(&["Patient"]))
        .await
        .expect("connect k3+k2")
        .with_chain_keys(KeyRing::new(vec![k3, k2]));
    let err = k3_store
        .resign_history(&audit, "laundering test", ResignPolicy::Strict)
        .await
        .expect_err("must refuse broken chain");
    assert!(err.to_string().contains("refusing to re-sign"), "{err}");
    assert_eq!(
        scalar(
            "SELECT TO_CHAR(COUNT(*)) FROM \"R5\".\"fhir_oracle_countersign\" WHERE \"row_mac\" LIKE 'k3:%'"
        ),
        "0",
        "aborted resign must write zero k3 countersigns"
    );
    k3_store.emit_checkpoint("after-tamper").await;

    k3_store.drop_schema().await.expect("drop");
}

/// M3.16d: a row no held key vouches for is signed only when the caller has
/// accepted exactly that many, and a refusal signs nothing.
#[tokio::test]
async fn resign_history_signs_rows_nobody_vouches_for_only_when_their_count_is_accepted() {
    let Some(unkeyed) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();
    // Two rows without a tag, and one signed by a key that is then not held.
    put(&unkeyed, &patient("p1", "One")).await;
    put(&unkeyed, &patient("p1", "Two")).await;
    let with = |id: &'static str, byte: &'static str| async move {
        connect(sampled(&["Patient"]))
            .await
            .expect("credentials")
            .with_chain_keys(KeyRing::new(vec![
                ChainKey::from_hex(id, &byte.repeat(32)).expect("key"),
            ]))
    };
    put(&with("k1", "11").await, &patient("p2", "One")).await;

    let store = with("k2", "22").await;
    let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
        absent,
        unverifiable,
    };
    let signed = || scalar("SELECT TO_CHAR(COUNT(*)) FROM \"R5\".\"fhir_oracle_countersign\"");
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
    assert_eq!(signed(), "0");
    for policy in [accept(2, 1), ResignPolicy::Strict] {
        // The second time, every row is vouched for by the held key.
        assert_eq!(
            store
                .resign_history(&audit, "first signing", policy)
                .await
                .expect("accepted"),
            3
        );
    }
    assert_eq!(signed(), "3");
}

/// M3.16c: erasing a resource that was already deleted leaves a witness in the
/// log too, and it does not claim a verification that was not made.
#[tokio::test]
async fn erasing_a_deleted_resource_logs_a_witness() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();
    put(&store, &patient("p", "One")).await;
    store.delete("Patient", "p", &audit).await.expect("delete");

    let sink = crate::redaction::Captured::default();
    let writer = sink.clone();
    let _guard = crate::redaction::capture_log(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::INFO)
            .finish(),
    );
    store.purge("Patient", "p", &audit).await.expect("purge");
    let logged = sink.text();
    assert!(
        logged.lines().any(|l| l.contains("audit_checkpoint")
            && l.contains("after-purge")
            && l.contains("witness=")
            && l.contains("history not verified")),
        "{logged}"
    );
}

/// H5.4b, M3.18: an erasure of an id with no current row waits for a create of
/// it that is under way, and then erases that version too.
#[tokio::test]
async fn an_erasure_waits_for_a_create_of_the_same_id() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let audit = Audit::default();
    put(&store, &patient("p", "One")).await;
    store.delete("Patient", "p", &audit).await.expect("v2");
    // Version 3 stays uncommitted for a while after its last row is written,
    // and says so from a transaction of its own.
    for sql in [
        "BEGIN EXECUTE IMMEDIATE 'DROP TABLE \"R5\".\"reached\"'; \
         EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -942 THEN RAISE; END IF; END;",
        "CREATE TABLE \"R5\".\"reached\" (n NUMBER)",
        "CREATE OR REPLACE PROCEDURE \"R5\".\"say_reached\" AS PRAGMA AUTONOMOUS_TRANSACTION; \
         BEGIN INSERT INTO \"R5\".\"reached\" VALUES (1); COMMIT; END;",
        "CREATE OR REPLACE TRIGGER \"R5\".\"slow_v3\" \
         AFTER INSERT ON \"R5\".\"patient_history\" FOR EACH ROW \
         WHEN (NEW.\"version_id\" = 3 AND NEW.\"op\" = 'C') \
         BEGIN \"R5\".\"say_reached\"; DBMS_SESSION.SLEEP(5); END;",
    ] {
        store.exec_raw(sql).await.expect(sql);
    }
    let writer = connect(sampled(&["Patient"])).await.expect("credentials");
    let create =
        tokio::spawn(async move { writer.put(&patient("p", "Back"), &Audit::default()).await });
    while scalar("SELECT TO_CHAR(COUNT(*)) FROM \"R5\".\"reached\"") == "0" {
        assert!(!create.is_finished(), "the create ended unobserved");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let report = store.purge("Patient", "p", &audit).await;
    let created = create.await.expect("join");
    for sql in [
        "DROP PROCEDURE \"R5\".\"say_reached\"",
        "DROP TABLE \"R5\".\"reached\"",
    ] {
        store.exec_raw(sql).await.expect(sql);
    }
    assert_eq!(created.expect("create").version_id, 3);
    let report = report.expect("purge");

    assert_eq!((report.existed, report.versions_erased), (true, 3));
    assert!(store.get("Patient", "p").await.expect("get").is_none());
    let left: Vec<char> = store
        .history("Patient", "p")
        .await
        .expect("history")
        .iter()
        .map(|h| h.op)
        .collect();
    assert_eq!(left, ['P']);
}

/// M14.44: Oracle stores `''` as NULL, so an empty string would be lost. It is
/// refused by path, wherever it stands.
#[tokio::test]
async fn an_empty_string_is_refused_by_path() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let refused = [
        ("address", json!([{"district": ""}]), "address.district"),
        ("name", json!([{"given": ["Ada", ""]}]), "name.given"),
        (
            "extension",
            json!([{"url": "", "valueCode": "a"}]),
            "extension.url",
        ),
        (
            "contained",
            json!([{"resourceType": "Basic", "id": ""}]),
            "contained.id",
        ),
    ];
    for (field, value, path) in refused {
        let mut patient = json!({"resourceType": "Patient", "id": "empty"});
        patient[field] = value;
        match store.put(&patient, &Audit::default()).await {
            Err(StoreError::Shred(fhir_oracle_map::ShredError::At { path: at, msg })) => {
                assert_eq!(at, path);
                assert!(msg.contains("(M14.44)"), "{msg}");
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    assert!(store.get("Patient", "empty").await.expect("get").is_none());
}
