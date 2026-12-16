//! Write, history, delete, purge, audit and error contracts, and what a read
//! does when stored rows are corrupt (R4.3, R4.7, H5.x, M3.16 - M3.18, PR12.5).

use std::sync::{Arc, Mutex};

use fhir_mysql_map::model::{RelMap, TableKind};
use fhir_mysql_store::chain::{self, ChainKey, KeyRing};
use fhir_mysql_store::mysql::{MySqlStore, PutKind};
use fhir_mysql_store::ssl::SslMode;
use fhir_mysql_store::{AccessRecord, Audit, StoreError};
use mysql_async::prelude::Queryable;
use serde_json::{Value, json};

use crate::common;
use crate::search_semantics::sampled;

/// A store on a fresh schema, plus a second connection for looking at (and
/// damaging) what is really stored.
async fn fresh(schema: &str, want: &[&str]) -> Option<(MySqlStore, mysql_async::Conn)> {
    let dsn = common::dsn()?;
    let store = MySqlStore::connect(dsn, Arc::new(sampled(schema, want)))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("contract").await.expect("init");
    let mut raw = mysql_async::Conn::from_url(dsn).await.expect("raw");
    raw.query_drop(format!("USE `{schema}`"))
        .await
        .expect("use");
    Some((store, raw))
}

fn audit() -> Audit {
    Audit {
        actor: "dr-who".into(),
        actor_source: Some("header".into()),
        client: Some("10.0.0.1".into()),
        request_id: Some("req-9".into()),
        reason: Some("correction".into()),
    }
}

fn patient(id: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "active": true,
           "name": [{"family": "Quill"}]})
}

type Envelope = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn envelope(raw: &mut mysql_async::Conn, id: &str, version: i64) -> Envelope {
    raw.exec_first(
        "SELECT `op`, `actor`, `actor_source`, `client`, `request_id`, `reason` \
         FROM `patient_history` WHERE `id` = ? AND `version_id` = ?",
        (id, version),
    )
    .await
    .expect("query")
    .expect("history row")
}

fn envelope_of(op: &str) -> Envelope {
    (
        op.into(),
        "dr-who".into(),
        Some("header".into()),
        Some("10.0.0.1".into()),
        Some("req-9".into()),
        Some("correction".into()),
    )
}

#[tokio::test]
async fn rejected_requests_are_typed_and_write_nothing() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_reject", &["Patient"]).await else {
        return;
    };
    let a = Audit::default();

    let err = store
        .put(&json!({"id": "x"}), &a)
        .await
        .expect_err("no type");
    assert!(
        matches!(&err, StoreError::Other(m) if m.contains("no resourceType")),
        "{err:?}"
    );
    let err = store
        .put(&json!({"resourceType": "Patient"}), &a)
        .await
        .expect_err("no id");
    assert!(
        matches!(&err, StoreError::Other(m) if m.contains("no id")),
        "{err:?}"
    );
    // A bad resource is distinguishable from a failed store (F-23).
    let err = store
        .put(
            &json!({"resourceType": "Patient", "id": "x", "notAThing": 1}),
            &a,
        )
        .await
        .expect_err("unknown element");
    assert!(matches!(err, StoreError::Shred(_)), "{err:?}");
    let written: Option<i64> = raw
        .query_first("SELECT count(*) FROM `patient_history`")
        .await
        .expect("count");
    assert_eq!(written, Some(0));

    let unknown = |e: StoreError| {
        assert!(
            matches!(&e, StoreError::Unsupported(m) if m == "unknown resource type"),
            "{e:?}"
        );
    };
    unknown(
        store
            .put(&json!({"resourceType": "Nope", "id": "x"}), &a)
            .await
            .expect_err("put"),
    );
    unknown(store.get("Nope", "x").await.expect_err("get"));
    unknown(store.history("Nope", "x").await.expect_err("history"));
    unknown(store.vread("Nope", "x", 1).await.expect_err("vread"));
    unknown(store.delete("Nope", "x", &a).await.expect_err("delete"));
    unknown(store.purge("Nope", "x", &a).await.expect_err("purge"));
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn delete_leaves_an_attributed_tombstone_and_the_chain_continues() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_delete", &["Patient"]).await else {
        return;
    };
    // Deleting nothing records nothing.
    assert_eq!(
        store.delete("Patient", "p", &audit()).await.expect("none"),
        None
    );
    assert!(store.history("Patient", "p").await.expect("h").is_empty());

    store.put(&patient("p"), &audit()).await.expect("put");
    assert_eq!(envelope(&mut raw, "p", 1).await, envelope_of("C"));
    assert_eq!(
        store.delete("Patient", "p", &audit()).await.expect("del"),
        Some(2)
    );
    assert_eq!(envelope(&mut raw, "p", 2).await, envelope_of("D"));
    assert!(store.get("Patient", "p").await.expect("get").is_none());
    assert!(
        store
            .search("Patient", &[], 10, 0)
            .await
            .expect("s")
            .is_empty()
    );
    // The children went with the base row.
    let names: Option<i64> = raw
        .query_first("SELECT count(*) FROM `patient_name`")
        .await
        .expect("count");
    assert_eq!(names, Some(0));
    assert_eq!(
        store.delete("Patient", "p", &audit()).await.expect("again"),
        None
    );

    let h = store.history("Patient", "p").await.expect("h");
    let ops: Vec<(i64, char)> = h.iter().map(|e| (e.version_id, e.op)).collect();
    assert_eq!(ops, [(2, 'D'), (1, 'C')]);
    let v1 = store
        .vread("Patient", "p", 1)
        .await
        .expect("vread")
        .expect("v1");
    assert_eq!((v1.version_id, v1.op), (1, 'C'));
    assert_eq!(v1.resource.expect("content")["name"][0]["family"], "Quill");
    let v2 = store
        .vread("Patient", "p", 2)
        .await
        .expect("vread")
        .expect("v2");
    assert_eq!((v2.op, v2.resource), ('D', None));
    assert!(store.vread("Patient", "p", 3).await.expect("v3").is_none());

    // Re-creating continues the numbering rather than restarting it.
    let again = store.put(&patient("p"), &audit()).await.expect("recreate");
    assert_eq!((again.version_id, again.kind), (3, PutKind::Created));
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn purge_is_attributed_scoped_and_closes_the_escape_hatch() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_purge", &["Patient"]).await else {
        return;
    };
    store.put(&patient("gone"), &audit()).await.expect("v1");
    store.put(&patient("gone"), &audit()).await.expect("v2");
    store.put(&patient("kept"), &audit()).await.expect("kept");
    let tip: Option<Vec<u8>> = raw
        .query_first(
            "SELECT `row_hash` FROM `patient_history` WHERE `id`='gone' AND `version_id`=2",
        )
        .await
        .expect("tip");

    let report = store
        .purge("Patient", "gone", &audit())
        .await
        .expect("purge");
    assert_eq!((report.existed, report.versions_erased), (true, 2));
    assert_eq!(envelope(&mut raw, "gone", 3).await, envelope_of("X"));
    let prev: Option<Vec<u8>> = raw
        .query_first("SELECT `prev_hash` FROM `patient_history` WHERE `id`='gone'")
        .await
        .expect("prev");
    assert_eq!(
        prev, tip,
        "the tombstone records where the erased chain ended"
    );
    assert!(store.get("Patient", "kept").await.expect("get").is_some());
    assert_eq!(store.history("Patient", "kept").await.expect("h").len(), 1);

    // History is append-only again once purge returns.
    let err = store
        .exec_raw("DELETE FROM `fhir_mysql_c_purge`.`patient_history` WHERE `id`='kept'")
        .await
        .expect_err("flag must be closed");
    assert!(err.to_string().contains("append-only"), "{err}");
    assert!(store.verify_audit().await.expect("verify").is_empty());

    let none = store
        .purge("Patient", "never", &audit())
        .await
        .expect("none");
    assert_eq!((none.existed, none.versions_erased), (false, 0));
    assert!(
        store
            .history("Patient", "never")
            .await
            .expect("h")
            .is_empty()
    );
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn the_access_log_records_who_read_what() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_access", &["Patient"]).await else {
        return;
    };
    let rec = AccessRecord {
        audit: audit(),
        interaction: "read".into(),
        rtype: Some("Patient".into()),
        id: Some("p".into()),
        version_id: Some(7),
        outcome: "not-found".into(),
        result_count: Some(0),
    };
    store.log_access(&rec).await.expect("log");
    let who: Option<(String, String, String, String, String)> = raw
        .query_first(
            "SELECT `actor`, `interaction`, `rtype`, `id`, `outcome` \
             FROM `fhir_mysql_access_log`",
        )
        .await
        .expect("row");
    assert_eq!(
        who,
        Some((
            "dr-who".into(),
            "read".into(),
            "Patient".into(),
            "p".into(),
            "not-found".into()
        ))
    );
    let rest: Option<(String, String, String, String, i64, i64)> = raw
        .query_first(
            "SELECT `actor_source`, `client`, `request_id`, `reason`, `version_id`, \
             `result_count` FROM `fhir_mysql_access_log`",
        )
        .await
        .expect("row");
    assert_eq!(
        rest,
        Some((
            "header".into(),
            "10.0.0.1".into(),
            "req-9".into(),
            "correction".into(),
            7,
            0
        ))
    );
    store.log_access_batch(&[]).await.expect("empty batch");
    store
        .log_access_batch(&[rec.clone(), rec])
        .await
        .expect("batch");
    assert_eq!(store.access_log_len().await.expect("len"), 3);
    store.drop_schema().await.expect("drop");
}

/// A resource with a contained resource, plain and modifier extensions, and
/// nesting deeper than the map has tables for.
fn spill_questionnaire() -> Value {
    let mut item = json!({"linkId": "leaf", "type": "boolean",
                          "required": true,
                          "initial": [{"valueBoolean": false}]});
    for depth in (0..3).rev() {
        item = json!({"linkId": format!("g{depth}"), "type": "group", "item": [item]});
    }
    json!({"resourceType": "Questionnaire", "id": "q", "status": "active",
           "contained": [{"resourceType": "ValueSet", "id": "vs", "status": "draft"}],
           "extension": [{"url": "urn:e", "valueBoolean": true}],
           "modifierExtension": [{"url": "urn:m", "valueString": "careful"}],
           // Identifier -> assigner -> identifier -> assigner recurses past the
           // map's tables and spills.
           "identifier": [{"value": "1", "assigner": {"identifier": {"value": "2",
               "assigner": {"display": "d", "identifier": {"value": "3",
                   "assigner": {"display": "deepest"}}}}}}],
           "item": [item]})
}

fn table_of(store: &MySqlStore, rtype: &str, kind: TableKind) -> String {
    let map: &RelMap = store.map();
    map.resources[rtype]
        .find_table(kind)
        .unwrap_or_else(|| panic!("{rtype} has no {kind:?} table"))
        .1
        .name
        .clone()
}

async fn count(raw: &mut mysql_async::Conn, table: &str) -> i64 {
    raw.query_first(format!("SELECT count(*) FROM `{table}`"))
        .await
        .expect("count")
        .expect("row")
}

#[tokio::test]
async fn contained_extension_and_deep_content_round_trips() {
    let want = ["Questionnaire", "ValueSet"];
    let Some((store, mut raw)) = fresh("fhir_mysql_c_spill", &want).await else {
        return;
    };
    let doc = spill_questionnaire();
    store.put(&doc, &audit()).await.expect("put");
    for kind in [TableKind::Contained, TableKind::Ext, TableKind::Deep] {
        let t = table_of(&store, "Questionnaire", kind);
        assert!(count(&mut raw, &t).await > 0, "{kind:?} was not exercised");
    }
    let got = store
        .get("Questionnaire", "q")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        fhir_mysql_map::canon::canonicalize(&got),
        fhir_mysql_map::canon::canonicalize(&doc)
    );
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// Damage one stored cell, require the read to fail naming the problem, then
/// require it to work again once the damage is undone.
#[tokio::test]
async fn corrupt_stored_rows_fail_the_read_rather_than_dropping_content() {
    let want = ["Questionnaire", "ValueSet"];
    let Some((store, mut raw)) = fresh("fhir_mysql_c_corrupt", &want).await else {
        return;
    };
    let doc = spill_questionnaire();
    store.put(&doc, &audit()).await.expect("put");
    let ext = table_of(&store, "Questionnaire", TableKind::Ext);
    let deep = table_of(&store, "Questionnaire", TableKind::Deep);
    let contained = table_of(&store, "Questionnaire", TableKind::Contained);
    let elem = "questionnaire_item".to_string();
    assert!(
        count(&mut raw, &elem).await > 0,
        "no element rows to damage"
    );

    for (table, column, bad, says) in [
        (&ext, "ords", "'{x}'", "bad ords image"),
        (&ext, "v_kind", "'q'", "unknown leaf kind"),
        (&ext, "modifier", "7", "bad modifier"),
        (&ext, "v_bool", "9", "bad v_bool"),
        (&deep, "v_kind", "'q'", "unknown leaf kind"),
        (&deep, "ords", "'{x}'", "bad ords image"),
        (&contained, "resource", "'{'", "contained:"),
        (&elem, "ords", "'{x}'", "bad ords image"),
    ] {
        for sql in [
            format!("CREATE TABLE `backup` LIKE `{table}`"),
            format!("INSERT INTO `backup` SELECT * FROM `{table}`"),
            format!("UPDATE `{table}` SET `{column}` = {bad} LIMIT 1"),
        ] {
            raw.query_drop(sql).await.expect("damage");
        }
        let err = store
            .get("Questionnaire", "q")
            .await
            .expect_err(&format!("{table}.{column}={bad} was read as valid"));
        assert!(err.to_string().contains(says), "{table}.{column}: {err}");
        // Restore by copying back (foreign keys point only upwards).
        for sql in [
            format!("DELETE FROM `{table}`"),
            format!("INSERT INTO `{table}` SELECT * FROM `backup`"),
            "DROP TABLE `backup`".to_string(),
        ] {
            raw.query_drop(sql).await.expect("restore");
        }
        assert!(
            store
                .get("Questionnaire", "q")
                .await
                .expect("get")
                .is_some()
        );
    }

    // R4.7: a row the reconstruction cannot place is an integrity error.
    raw.query_drop(format!(
        "UPDATE `{ext}` SET `path` = 'Questionnaire.nowhere'"
    ))
    .await
    .expect("orphan");
    let err = store
        .get("Questionnaire", "q")
        .await
        .expect_err("unplaceable rows must not be ignored");
    assert!(matches!(err, StoreError::Shred(_)), "{err:?}");
    store.drop_schema().await.expect("drop");
}

/// A `BOOLEAN` column that has drifted to text still reads the text images the
/// engine accepts, and refuses anything else instead of guessing.
#[tokio::test]
async fn a_boolean_column_read_as_text_is_decoded_strictly() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_bool", &["Patient"]).await else {
        return;
    };
    store.put(&patient("p"), &audit()).await.expect("put");
    raw.query_drop("ALTER TABLE `patient` MODIFY `active` VARCHAR(10)")
        .await
        .expect("alter");
    for (stored, want) in [("1", true), ("0", false), ("t", true), ("false", false)] {
        raw.exec_drop("UPDATE `patient` SET `active` = ?", (stored,))
            .await
            .expect("set");
        let got = store.get("Patient", "p").await.expect("get").expect("p");
        assert_eq!(got["active"], json!(want), "stored {stored:?}");
    }
    raw.query_drop("UPDATE `patient` SET `active` = 'maybe'")
        .await
        .expect("set");
    let err = store.get("Patient", "p").await.expect_err("not a boolean");
    assert!(
        err.to_string().contains("column active: cannot render"),
        "{err}"
    );
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn unreadable_history_content_is_an_error_not_a_deletion() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_badhist", &["Patient"]).await else {
        return;
    };
    store.put(&patient("p"), &audit()).await.expect("put");
    raw.query_drop("DROP TRIGGER `patient_history_append_only_upd_trg_ix`")
        .await
        .expect("drop trigger");
    raw.query_drop("UPDATE `patient_history` SET `resource` = '{'")
        .await
        .expect("damage");
    let err = store.history("Patient", "p").await.expect_err("history");
    assert!(err.to_string().starts_with("history 1:"), "{err}");
    let err = store.vread("Patient", "p", 1).await.expect_err("vread");
    assert!(err.to_string().starts_with("version 1:"), "{err}");
    let breaks = store.verify_audit().await.expect("verify");
    assert!(breaks.iter().any(|b| b.algorithm == "sha256"), "{breaks:?}");
    store.drop_schema().await.expect("drop");
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Verify while capturing this thread's warnings.
async fn verify_logged(store: &MySqlStore) -> (Vec<fhir_mysql_store::ChainBreak>, String) {
    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let breaks = store.verify_audit().await.expect("verify");
    drop(guard);
    let log = String::from_utf8_lossy(&sink.0.lock().expect("lock")).into_owned();
    (breaks, log)
}

fn key(id: &str, byte: &str) -> ChainKey {
    ChainKey::from_hex(id, &byte.repeat(32)).expect("key")
}

/// M3.16: a tag this process cannot check is said to be unchecked, a
/// counter-signature under a held key stands in for it, and a bad
/// counter-signature is a break.
#[tokio::test]
async fn signatures_under_other_keys_are_reported_unchecked_or_countersigned() {
    let schema = "fhir_mysql_c_keys";
    let Some((store, mut raw)) = fresh(schema, &["Patient"]).await else {
        return;
    };
    assert_eq!(store.schema(), schema);
    assert_eq!(store.chain_key_id(), None);
    let signer = store.with_chain_keys(KeyRing::new(vec![key("old", "11")]));
    assert_eq!(signer.chain_key_id().as_deref(), Some("old"));
    signer.put(&patient("p"), &audit()).await.expect("put");
    let (breaks, log) = verify_logged(&signer).await;
    assert!(breaks.is_empty() && !log.contains("not checked"), "{log}");

    let verifier = signer.with_chain_keys(KeyRing::new(vec![key("new", "22")]));
    let (breaks, log) = verify_logged(&verifier).await;
    assert!(breaks.is_empty(), "{breaks:?}");
    assert!(log.contains("a key this process does not hold"), "{log}");
    assert!(log.contains("old"), "{log}");

    let (ts, canon): (String, String) = raw
        .query_first(
            "SELECT DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'), `resource` \
             FROM `patient_history`",
        )
        .await
        .expect("query")
        .expect("row");
    let pre = chain::preimage("p", 1, &ts, "C", Some(&canon), "dr-who");
    let tag = chain::mac(&key("new", "22"), None, &pre);
    raw.exec_drop(
        "INSERT INTO `fhir_mysql_countersign` \
         (`rtype`,`id`,`version_id`,`row_mac`,`actor`,`reason`) \
         VALUES ('Patient','p',1,?,'auditor','rotation')",
        (tag,),
    )
    .await
    .expect("countersign");
    let (breaks, log) = verify_logged(&verifier).await;
    assert!(breaks.is_empty(), "{breaks:?}");
    assert!(!log.contains("not checked"), "{log}");

    // The newest counter-signature wins; a wrong one under a held key breaks.
    raw.query_drop(
        "INSERT INTO `fhir_mysql_countersign` \
         (`rtype`,`id`,`version_id`,`row_mac`,`actor`,`reason`) \
         VALUES ('Patient','p',1,'new:00','auditor','bad')",
    )
    .await
    .expect("bad countersign");
    let (breaks, _) = verify_logged(&verifier).await;
    let algs: Vec<&str> = breaks.iter().map(|b| b.algorithm).collect();
    assert_eq!(algs, ["hmac-sha256"]);

    // A tag that is not `<key-id>:<hex>` at all.
    raw.query_drop("DELETE FROM `fhir_mysql_countersign`")
        .await
        .expect("clear");
    raw.query_drop("DROP TRIGGER `patient_history_append_only_upd_trg_ix`")
        .await
        .expect("drop trigger");
    raw.query_drop("UPDATE `patient_history` SET `row_mac` = 'garbage'")
        .await
        .expect("damage");
    let (_, log) = verify_logged(&verifier).await;
    assert!(log.contains("not <key-id>:<hex>"), "{log}");
    verifier.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn connecting_fails_for_a_malformed_dsn_or_an_absent_server() {
    let map = Arc::new(sampled("fhir_mysql_c_conn", &["Patient"]));
    let err = MySqlStore::connect_with("not a url", Arc::clone(&map), SslMode::Disabled)
        .await
        .expect_err("malformed");
    assert!(
        matches!(&err, StoreError::Db(m) if m.starts_with("bad DSN")),
        "{err:?}"
    );
    // Port 1 is reserved and unused: construction itself must fail.
    let err = MySqlStore::connect_with("mysql://root@127.0.0.1:1", map, SslMode::Disabled)
        .await
        .expect_err("nobody listening");
    assert!(matches!(err, StoreError::Db(_)), "{err:?}");
}

/// O10.7: each mode turns on exactly the checks it names, and a private CA
/// reaches the driver.
#[test]
fn tls_modes_configure_the_driver_as_named() {
    let opts = |mode: SslMode, ca: Option<&str>| {
        let b = mode.apply(mysql_async::OptsBuilder::default(), ca);
        mysql_async::Opts::from(b).ssl_opts().cloned()
    };
    assert!(opts(SslMode::Disabled, Some("/ca.pem")).is_none());
    for (mode, any_cert, any_name) in [
        (SslMode::Required, true, true),
        (SslMode::VerifyCa, false, true),
        (SslMode::VerifyIdentity, false, false),
    ] {
        let o = opts(mode, None).expect("tls on");
        assert_eq!(o.accept_invalid_certs(), any_cert, "{mode:?}");
        assert_eq!(o.skip_domain_validation(), any_name, "{mode:?}");
        assert!(o.root_certs().is_empty());
        let o = opts(mode, Some("/ca.pem")).expect("tls on");
        assert_eq!(o.root_certs().len(), 1, "{mode:?}");
    }
}

/// `M14.11` / `M3.4a` (**F-177**): a 255-byte ordinal path (`VARBINARY(255)`)
/// stores and reconstructs intact, while 256 bytes fails before SQL with no
/// rows written.
#[tokio::test]
async fn ordinal_path_255_fits_and_256_fails_before_sql() {
    let Some((store, mut raw)) = fresh("fhir_mysql_c_ords", &["QuestionnaireResponse"]).await
    else {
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
    store.put(&fit, &audit()).await.expect("255 bytes must fit");
    let back = store
        .get("QuestionnaireResponse", "ords-255")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(back, fit);

    let over = build_qr("ords-256", 10);
    let err = store
        .put(&over, &audit())
        .await
        .expect_err("256 bytes must fail before SQL");
    assert!(
        matches!(&err, StoreError::Shred(e) if e.to_string().contains("256 bytes")),
        "{err:?}"
    );
    let hist = table_of(&store, "QuestionnaireResponse", TableKind::History);
    assert_eq!(count(&mut raw, &hist).await, 1);
    store.drop_schema().await.expect("drop");
}
