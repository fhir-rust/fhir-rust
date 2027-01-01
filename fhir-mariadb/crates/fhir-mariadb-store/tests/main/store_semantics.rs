//! History, deletion, erasure, audit, upgrade and the refusal paths of the
//! store, asserted on what is left in the database afterwards.

use std::sync::{Arc, Mutex};

use fhir_mariadb_map::model::{RelMap, Table, TableKind};
use fhir_mariadb_store::chain::{ChainKey, KeyRing};
use fhir_mariadb_store::mariadb::{MariaDbStore, PutKind};
use fhir_mariadb_store::ssl::SslMode;
use fhir_mariadb_store::{AccessRecord, Audit, StoreError};
use serde_json::{Value, json};

use crate::common;
use crate::support::{connect, installed, params, put, sampled, scalar};

fn keys(id: &str) -> KeyRing {
    KeyRing::new(vec![ChainKey::from_hex(id, &"4f".repeat(32)).expect("key")])
}

fn who() -> Audit {
    Audit {
        actor: "dr-who".into(),
        actor_source: Some("header".into()),
        client: Some("10.0.0.1".into()),
        request_id: Some("req-7".into()),
        reason: Some("correction".into()),
    }
}

fn patient(id: &str, family: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]})
}

async fn sql(s: &MariaDbStore, statement: String) {
    s.exec_raw(&statement)
        .await
        .unwrap_or_else(|e| panic!("{statement}: {e}"));
}

/// Remove the append-only UPDATE trigger, as a tamperer would have to.
async fn allow_history_updates(s: &MariaDbStore, schema: &str, table: &str) {
    sql(
        s,
        format!("DROP TRIGGER `{schema}`.`{table}_history_append_only_upd_trg_ix`"),
    )
    .await;
}

fn message<T: std::fmt::Debug>(r: Result<T, StoreError>) -> String {
    r.expect_err("must fail").to_string()
}

#[tokio::test]
async fn deletion_leaves_a_tombstone_and_numbering_continues() {
    let sc = "fm_st_delete";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    // Deleting what never existed writes nothing.
    assert_eq!(
        s.delete("Patient", "p", &who()).await.expect("delete"),
        None
    );
    assert!(s.history("Patient", "p").await.expect("history").is_empty());

    put(&s, patient("p", "One")).await;
    assert_eq!(
        s.delete("Patient", "p", &who()).await.expect("delete"),
        Some(2)
    );
    assert!(s.get("Patient", "p").await.expect("get").is_none());
    // A second delete is not a second tombstone.
    assert_eq!(s.delete("Patient", "p", &who()).await.expect("again"), None);

    let tomb = s
        .vread("Patient", "p", 2)
        .await
        .expect("vread")
        .expect("v2");
    assert_eq!((tomb.version_id, tomb.op), (2, 'D'));
    assert!(tomb.resource.is_none());
    let v1 = s
        .vread("Patient", "p", 1)
        .await
        .expect("vread")
        .expect("v1");
    assert_eq!(v1.op, 'C');
    assert_eq!(v1.resource.expect("body")["name"][0]["family"], "One");
    assert!(s.vread("Patient", "p", 3).await.expect("vread").is_none());

    // The tombstone records who and why.
    assert_eq!(
        scalar(&format!(
            "SELECT count(*) FROM {sc}.patient_history WHERE version_id=2 AND op='D' \
             AND actor='dr-who' AND actor_source='header' AND client='10.0.0.1' \
             AND request_id='req-7' AND reason='correction'"
        ))
        .await,
        1
    );

    let back = s.put(&patient("p", "Two"), &who()).await.expect("recreate");
    assert_eq!((back.version_id, back.kind), (3, PutKind::Created));
    let ops: Vec<(i64, char)> = s
        .history("Patient", "p")
        .await
        .expect("history")
        .iter()
        .map(|h| (h.version_id, h.op))
        .collect();
    assert_eq!(ops, [(3, 'C'), (2, 'D'), (1, 'C')]);
    assert!(s.verify_audit().await.expect("verify").is_empty());
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn purge_removes_a_deleted_resource_and_closes_the_erasure_hatch() {
    let sc = "fm_st_purge";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    put(&s, patient("gone", "A")).await;
    s.delete("Patient", "gone", &who()).await.expect("delete");
    put(&s, patient("kept", "B")).await;

    let report = s.purge("Patient", "gone", &who()).await.expect("purge");
    assert!(report.existed);
    assert_eq!(report.versions_erased, 2);
    let h = s.history("Patient", "gone").await.expect("history");
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].version_id, h[0].op), (3, 'X'));
    assert_eq!(s.history("Patient", "kept").await.expect("kept").len(), 1);
    assert_eq!(
        scalar(&format!(
            "SELECT count(*) FROM {sc}.patient_history WHERE op='X' AND actor='dr-who' \
             AND reason='correction' AND prev_hash IS NOT NULL"
        ))
        .await,
        1
    );

    // The connection that erased must not keep the flag. A single connection
    // that the pool does not reset makes purge's own clean-up the only thing
    // that can clear it.
    let one = MariaDbStore::connect(
        &format!(
            "{}?pool_min=1&pool_max=1&reset_connection=false",
            common::dsn().expect("dsn").trim_end_matches('/')
        ),
        Arc::new(map.clone()),
    )
    .await
    .expect("single-connection store");
    one.purge("Patient", "nobody", &who())
        .await
        .expect("no-op purge");
    let m = message(
        one.exec_raw(&format!("DELETE FROM {sc}.patient_history WHERE id='kept'"))
            .await,
    );
    assert!(m.contains("append-only"), "{m}");
    one.close().await.expect("close");
    assert!(s.verify_audit().await.expect("verify").is_empty());

    // The tombstone's own digests are still checked.
    allow_history_updates(&s, sc, "patient").await;
    sql(
        &s,
        format!("UPDATE {sc}.patient_history SET actor='someone-else' WHERE op='X'"),
    )
    .await;
    let breaks = s.verify_audit().await.expect("verify");
    assert!(
        breaks.iter().any(|b| b.id == "gone" && b.version_id == 3),
        "{breaks:?}"
    );
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn an_exhausted_version_counter_refuses_delete_and_purge_without_erasing() {
    let sc = "fm_st_overflow";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    put(&s, patient("p", "A")).await;
    sql(
        &s,
        format!(
            "INSERT INTO {sc}.patient_history (id, version_id, last_updated, op, actor) \
             VALUES ('p', 9223372036854775807, NOW(6), 'U', 'x')"
        ),
    )
    .await;
    let m = message(s.delete("Patient", "p", &who()).await);
    assert!(m.contains("version_id overflow"), "{m}");
    let m = message(s.purge("Patient", "p", &who()).await);
    assert!(m.contains("version_id overflow"), "{m}");
    // Both rolled back whole.
    assert!(s.get("Patient", "p").await.expect("get").is_some());
    assert_eq!(s.history("Patient", "p").await.expect("history").len(), 2);
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn an_exhausted_version_counter_refuses_put() {
    let sc = "fm_def_overflow";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    sql(
        &s,
        format!(
            "INSERT INTO {sc}.patient_history (id, version_id, last_updated, op, actor) \
             VALUES ('p', 9223372036854775807, NOW(6), 'U', 'x')"
        ),
    )
    .await;
    let m = message(s.put(&patient("p", "A"), &who()).await);
    assert!(m.contains("version_id overflow"), "{m}");
    assert!(s.get("Patient", "p").await.expect("get").is_none());
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn disclosures_keep_every_field() {
    let sc = "fm_st_access";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    let rec = AccessRecord {
        audit: who(),
        interaction: "search".into(),
        rtype: Some("Patient".into()),
        id: None,
        version_id: None,
        outcome: "ok".into(),
        result_count: Some(4),
    };
    s.log_access_batch(&[rec.clone(), rec])
        .await
        .expect("batch");
    assert_eq!(s.access_log_len().await.expect("len"), 2);
    assert_eq!(
        scalar(&format!(
            "SELECT count(*) FROM {sc}.fhir_mariadb_access_log WHERE actor='dr-who' \
             AND actor_source='header' AND client='10.0.0.1' AND request_id='req-7' \
             AND reason='correction' AND interaction='search' AND rtype='Patient' \
             AND id IS NULL AND version_id IS NULL AND outcome='ok' AND result_count=4"
        ))
        .await,
        2
    );
    s.drop_schema().await.expect("drop");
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

#[tokio::test]
async fn tags_that_cannot_be_checked_are_warned_about_and_countersigns_count() {
    let sc = "fm_st_mac";
    let map = sampled(sc, &["Patient"]);
    let Some(unkeyed) = installed(&map).await else {
        return;
    };
    assert_eq!(unkeyed.chain_key_id(), None);
    assert_eq!(unkeyed.schema(), sc);
    assert!(unkeyed.map().resources.contains_key("Patient"));

    let signer = connect(&map).await.with_chain_keys(keys("old"));
    assert_eq!(signer.chain_key_id().as_deref(), Some("old"));
    put(&signer, patient("signed", "A")).await;

    let sink = Captured::default();
    let writer = sink.clone();
    let _guard = crate::redaction::capture_log(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish(),
    );
    let logged = |sink: &Captured| {
        String::from_utf8_lossy(&std::mem::take(&mut *sink.0.lock().expect("lock"))).into_owned()
    };

    // Signed by a key this verifier lacks: not a break, but not silent.
    let verifier = connect(&map).await.with_chain_keys(keys("new"));
    assert!(verifier.verify_audit().await.expect("verify").is_empty());
    let out = logged(&sink);
    assert!(
        out.contains("does not hold") && out.contains("old"),
        "{out}"
    );

    allow_history_updates(&signer, sc, "patient").await;
    sql(
        &signer,
        format!("UPDATE {sc}.patient_history SET row_mac='junk'"),
    )
    .await;
    assert!(signer.verify_audit().await.expect("verify").is_empty());
    let out = logged(&sink);
    assert!(out.contains("row_mac is not"), "{out}");

    // An unsigned row is vouched for, or contradicted, by a counter-signature.
    let body = patient("late", "B");
    put(&unkeyed, body.clone()).await;
    sql(
        &signer,
        format!(
            "INSERT INTO {sc}.fhir_mariadb_countersign (rtype, id, version_id, row_mac, actor, reason) \
             VALUES ('Patient', 'late', 1, 'old:00', 'ops', 'rotation')"
        ),
    )
    .await;
    let breaks = signer.verify_audit().await.expect("verify");
    assert_eq!(breaks.len(), 1, "{breaks:?}");
    assert_eq!(
        (breaks[0].id.as_str(), breaks[0].algorithm),
        ("late", "hmac-sha256")
    );

    let row = &unkeyed.history("Patient", "late").await.expect("history")[0];
    let pre = fhir_mariadb_store::chain::preimage(
        "late",
        1,
        &row.last_updated,
        "C",
        Some(&fhir_mariadb_map::canon::canonicalize(&body)),
        fhir_mariadb_store::chain::Envelope::from(&Audit::default()),
    );
    let ring = keys("old");
    let tag = fhir_mariadb_store::chain::mac(ring.signing().expect("key"), None, &pre);
    sql(
        &signer,
        format!("UPDATE {sc}.fhir_mariadb_countersign SET row_mac='{tag}'"),
    )
    .await;
    assert!(signer.verify_audit().await.expect("verify").is_empty());
    unkeyed.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn requests_the_store_cannot_serve_are_refused_by_name() {
    let map = sampled("fm_st_refuse", &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    let unknown = |e: StoreError| match e {
        StoreError::Unsupported(m) => assert_eq!(m, "unknown resource type"),
        other => panic!("{other:?}"),
    };
    let a = who();
    unknown(s.get("Basic", "x").await.expect_err("get"));
    unknown(s.history("Basic", "x").await.expect_err("history"));
    unknown(s.vread("Basic", "x", 1).await.expect_err("vread"));
    unknown(s.delete("Basic", "x", &a).await.expect_err("delete"));
    unknown(s.purge("Basic", "x", &a).await.expect_err("purge"));
    unknown(s.search("Basic", &[], 1, 0).await.expect_err("search"));
    unknown(
        s.put(&json!({"resourceType": "Basic", "id": "x"}), &a)
            .await
            .expect_err("put"),
    );
    let m = message(s.put(&json!({"id": "x"}), &a).await);
    assert!(m.contains("no resourceType"), "{m}");
    let m = message(s.put(&json!({"resourceType": "Patient"}), &a).await);
    assert!(m.contains("id"), "{m}");

    let bad =
        MariaDbStore::connect_with("not a dsn", Arc::new(map.clone()), SslMode::Disabled).await;
    match bad {
        Err(StoreError::Db(m)) => assert!(m.contains("bad DSN"), "{m}"),
        other => panic!("{other:?}"),
    }

    // A map with no history table can neither write nor claim a history.
    let mut bare = map.clone();
    bare.resources
        .get_mut("Patient")
        .expect("Patient")
        .tables
        .retain(|t| t.kind != TableKind::History);
    let bare = connect(&bare).await;
    let m = message(bare.put(&patient("p", "A"), &a).await);
    assert!(m.contains("no history table"), "{m}");
    let m = message(bare.history("Patient", "p").await);
    assert!(m.contains("no history table"), "{m}");
    assert!(bare.verify_audit().await.expect("verify").is_empty());
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_failed_child_insert_rolls_the_whole_write_back() {
    let sc = "fm_st_atomic";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    sql(&s, format!("DROP TABLE {sc}.patient_name")).await;
    let m = message(s.put(&patient("p", "A"), &who()).await);
    assert!(m.contains("inserting into `patient_name`"), "{m}");
    for table in ["patient", "patient_history"] {
        assert_eq!(
            scalar(&format!("SELECT count(*) FROM {sc}.{table}")).await,
            0,
            "{table}"
        );
    }
    // A search over the missing table reports which statement failed.
    let q = params(&[("family", "a")]);
    let m = message(s.search_full("Patient", &q, 10, 0, &[], true).await);
    assert!(m.starts_with("count: "), "{m}");
    let m = message(s.search("Patient", &q, 10, 0).await);
    assert!(m.starts_with("search: "), "{m}");
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn contained_deep_and_extension_content_round_trips_and_corruption_is_loud() {
    let sc = "fm_st_spill";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    let p = json!({"resourceType": "Patient", "id": "p",
        "contained": [
            {"resourceType": "Organization", "id": "c1", "name": "First"},
            {"resourceType": "Organization", "id": "c2", "name": "Second"}
        ],
        "extension": [{"url": "http://example.org/e", "valueString": "x"}],
        // Identifier -> assigner -> identifier recurses by type, so it spills.
        "identifier": [
            {"value": "1", "assigner": {"identifier": {"value": "2",
                "assigner": {"display": "root authority"}}}},
            {"value": "3", "assigner": {"identifier": {"value": "4"}}}
        ],
        "managingOrganization": {"reference": "#c1"}});
    put(&s, p.clone()).await;
    let got = s.get("Patient", "p").await.expect("get").expect("present");
    assert_eq!(
        fhir_mariadb_map::canon::canonicalize(&got),
        fhir_mariadb_map::canon::canonicalize(&p)
    );
    assert!(scalar(&format!("SELECT count(*) FROM {sc}.patient_deep")).await > 0);
    assert_eq!(
        scalar(&format!("SELECT count(*) FROM {sc}.patient_contained")).await,
        2
    );

    // Stored data that cannot be read back is an error, never a partial resource.
    for (column, bad, needle) in [
        ("modifier", "2", "bad modifier 2"),
        ("v_kind", "'q'", "unknown leaf kind"),
        ("ords", "'{x}'", "bad ords image"),
    ] {
        let keep = format!("{sc}.patient_ext");
        sql(
            &s,
            format!("CREATE TABLE {sc}.keep_ext AS SELECT * FROM {keep}"),
        )
        .await;
        sql(&s, format!("UPDATE {keep} SET {column}={bad}")).await;
        let m = message(s.get("Patient", "p").await);
        assert!(m.contains(needle), "{column}={bad}: {m}");
        sql(&s, format!("DELETE FROM {keep}")).await;
        sql(
            &s,
            format!("INSERT INTO {keep} SELECT * FROM {sc}.keep_ext"),
        )
        .await;
        sql(&s, format!("DROP TABLE {sc}.keep_ext")).await;
        assert!(s.get("Patient", "p").await.expect("restored").is_some());
    }
    sql(
        &s,
        format!("UPDATE {sc}.patient_contained SET resource='{{'"),
    )
    .await;
    let m = message(s.get("Patient", "p").await);
    assert!(m.contains("contained:"), "{m}");

    allow_history_updates(&s, sc, "patient").await;
    sql(&s, format!("UPDATE {sc}.patient_history SET resource='{{'")).await;
    let m = message(s.history("Patient", "p").await);
    assert!(m.contains("history 1"), "{m}");
    let m = message(s.vread("Patient", "p", 1).await);
    assert!(m.contains("version 1"), "{m}");
    s.drop_schema().await.expect("drop");
}

/// A column retyped behind the store's back must be read faithfully or refused,
/// never dropped (`R4.3`, F-20).
#[tokio::test]
async fn drifted_column_types_are_rendered_or_refused() {
    let sc = "fm_st_drift";
    let map = sampled(sc, &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    put(
        &s,
        json!({"resourceType": "Patient", "id": "p", "active": true,
        "multipleBirthInteger": 3, "name": [{"family": "A"}]}),
    )
    .await;
    let read = || async { s.get("Patient", "p").await };

    sql(
        &s,
        format!("ALTER TABLE {sc}.patient MODIFY active VARCHAR(8)"),
    )
    .await;
    for (stored, want) in [("1", true), ("0", false), ("true", true), ("false", false)] {
        sql(&s, format!("UPDATE {sc}.patient SET active='{stored}'")).await;
        let got = read().await.expect("get").expect("present");
        assert_eq!(got["active"], json!(want), "{stored}");
    }
    sql(&s, format!("UPDATE {sc}.patient SET active='maybe'")).await;
    let m = message(read().await);
    assert!(m.contains("column active"), "{m}");
    sql(&s, format!("UPDATE {sc}.patient SET active='1'")).await;

    for ty in ["DOUBLE", "FLOAT", "BIGINT UNSIGNED"] {
        sql(
            &s,
            format!("ALTER TABLE {sc}.patient MODIFY multiple_birth_integer {ty}"),
        )
        .await;
        let got = read().await.expect("get").expect("present");
        assert_eq!(got["multipleBirthInteger"], json!(3), "{ty}");
    }

    sql(
        &s,
        format!("ALTER TABLE {sc}.patient_name MODIFY family VARBINARY(16)"),
    )
    .await;
    sql(&s, format!("UPDATE {sc}.patient_name SET family=x'ff'")).await;
    let m = message(read().await);
    assert!(m.contains("column family"), "{m}");
    s.drop_schema().await.expect("drop");
}

fn without_gender(full: &RelMap) -> RelMap {
    let mut m = full.clone();
    let rm = m.resources.get_mut("Patient").expect("Patient");
    rm.tables[0].cols.retain(|c| c.name != "gender");
    rm.search.retain(|d| d.code != "gender");
    m
}

/// `full` plus a child table that a later artifact no longer has.
fn with_legacy_table(full: &RelMap) -> RelMap {
    let mut m = full.clone();
    m.resources
        .get_mut("Patient")
        .expect("Patient")
        .tables
        .push(Table {
            norm_cols: Vec::new(),
            adjunct_cols: Vec::new(),
            name: "patient_legacy".into(),
            kind: TableKind::Elem,
            path: "Patient.legacy".into(),
            cols: Vec::new(),
        });
    m
}

#[tokio::test]
async fn destructive_upgrades_drop_only_when_allowed() {
    let sc = "fm_st_drop";
    let full = sampled(sc, &["Patient"]);
    let Some(s) = installed(&with_legacy_table(&full)).await else {
        return;
    };
    let columns = format!(
        "SELECT count(*) FROM information_schema.columns \
         WHERE table_schema='{sc}' AND table_name='patient' AND column_name='gender'"
    );
    let tables = s.table_count().await.expect("count");
    let new = connect(&without_gender(&full)).await;

    let m = message(new.upgrade("next", false).await);
    assert!(
        m.contains("destructive change") && m.contains("DROP"),
        "{m}"
    );
    assert_eq!(new.table_count().await.expect("count"), tables);
    assert_eq!(scalar(&columns).await, 1);
    assert_eq!(
        new.installed_checksum().await.expect("sum").as_deref(),
        Some("sum")
    );

    let report = new.upgrade("next", true).await.expect("allowed");
    assert_eq!(report.destructive, 2, "one table and the gender column");
    assert_eq!(report.additive, 0);
    assert_eq!(new.table_count().await.expect("count"), tables - 1);
    assert_eq!(scalar(&columns).await, 0);
    assert_eq!(
        new.installed_checksum().await.expect("sum").as_deref(),
        Some("next")
    );

    // The stored map was replaced, so there is nothing left to do.
    let again = new.upgrade("next", false).await.expect("idempotent");
    assert_eq!((again.additive, again.destructive), (0, 0));

    // A damaged stored map is reported, not guessed around.
    let meta = format!("UPDATE {sc}.fhir_mariadb_meta SET `value`=");
    sql(&new, format!("{meta}'zz' WHERE `key`='map_asset'")).await;
    let m = message(new.upgrade("x", true).await);
    assert!(m.contains("bad hex asset"), "{m}");
    sql(&new, format!("{meta}'00ff' WHERE `key`='map_asset'")).await;
    let m = message(new.upgrade("x", true).await);
    assert!(m.contains("stored map asset unreadable"), "{m}");
    new.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_failed_upgrade_says_it_is_partial_and_keeps_the_old_checksum() {
    let sc = "fm_st_partial";
    let full = sampled(sc, &["Patient", "Basic"]);
    let mut old = full.clone();
    old.resources.remove("Basic");
    let Some(s) = installed(&old).await else {
        return;
    };
    sql(&s, format!("CREATE TABLE {sc}.basic (squatter INT)")).await;
    let new = connect(&full).await;
    let m = message(new.upgrade("next", false).await);
    assert!(
        m.contains("partial") && m.contains("already been applied") && m.contains("M14.35"),
        "{m}"
    );
    assert_eq!(
        new.installed_checksum().await.expect("sum").as_deref(),
        Some("sum")
    );
    new.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn backfill_continues_past_one_batch() {
    let sc = "fm_st_batch";
    let map = sampled(sc, &["Organization"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    sql(
        &s,
        format!(
            "INSERT INTO {sc}.organization (id, version_id, last_updated, name) \
             SELECT CONCAT('o', seq), 1, NOW(6), CONCAT('Ünit', seq) FROM {sc}.seq_1_to_2500"
        ),
    )
    .await;
    assert_eq!(s.backfill_norm().await.expect("backfill"), 2500);
    assert_eq!(
        scalar(&format!(
            "SELECT count(*) FROM {sc}.organization WHERE name_norm IS NULL"
        ))
        .await,
        0
    );
    let found = s
        .search(
            "Organization",
            &params(&[("name:contains", "unit2500")]),
            5,
            0,
        )
        .await
        .expect("search");
    assert_eq!(found, ["o2500"]);
    assert_eq!(s.backfill_norm().await.expect("again"), 0);

    // A map with no folded columns has nothing to do.
    let mut plain = map.clone();
    for rm in plain.resources.values_mut() {
        for t in &mut rm.tables {
            t.norm_cols.clear();
        }
    }
    assert_eq!(
        connect(&plain).await.backfill_norm().await.expect("none"),
        0
    );
    s.drop_schema().await.expect("drop");
}

/// Children are dropped before their parent, or the foreign key refuses the
/// `DROP TABLE` and leaves a partial schema that a rerun cannot finish.
#[tokio::test]
async fn dropping_a_resource_type_removes_all_its_tables() {
    let full = sampled("fm_def_droptype", &["Patient", "Basic"]);
    let Some(s) = installed(&full).await else {
        return;
    };
    let mut fewer = full.clone();
    fewer.resources.remove("Basic");
    let new = connect(&fewer).await;
    new.upgrade("next", true).await.expect("drop Basic");
    s.drop_schema().await.expect("drop");
}

/// `M14.11` / `M3.4a` (**F-177**): a 255-byte ordinal path (`VARBINARY(255)`)
/// stores and reconstructs intact, while 256 bytes fails before SQL with no
/// rows written.
#[tokio::test]
async fn ordinal_path_255_fits_and_256_fails_before_sql() {
    let sc = "fm_st_ords";
    let map = sampled(sc, &["QuestionnaireResponse"]);
    let Some(s) = installed(&map).await else {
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
    put(&s, fit.clone()).await;
    let got = s
        .get("QuestionnaireResponse", "ords-255")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        fhir_mariadb_map::canon::canonicalize(&got),
        fhir_mariadb_map::canon::canonicalize(&fit)
    );

    let over = build_qr("ords-256", 10);
    let err = s
        .put(&over, &fhir_mariadb_store::Audit::default())
        .await
        .expect_err("256 bytes must fail before SQL");
    assert!(
        matches!(&err, StoreError::Shred(e) if e.to_string().contains("256 bytes")),
        "{err:?}"
    );
    assert_eq!(
        scalar(&format!(
            "SELECT count(*) FROM {sc}.questionnaire_response_history"
        ))
        .await,
        1
    );
    s.drop_schema().await.expect("drop");
}
