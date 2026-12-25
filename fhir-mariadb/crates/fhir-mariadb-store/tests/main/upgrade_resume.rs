//! An upgrade that stopped part-way finishes when it is run again, and a schema
//! whose search values are not current is not served (`L13`, `M14.38`).
//!
//! MariaDB cannot roll DDL back, so each test stops a real upgrade at one phase,
//! by putting something in its way, and then runs it again. "Finished" means
//! the live schema is the one an uninterrupted run gives.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use fhir_mariadb_map::fold::FOLD_VERSION;
use fhir_mariadb_map::model::RelMap;
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::ssl::SslMode;
use fhir_mariadb_store::{Audit, UpgradeOpts};
use mysql_async::prelude::Queryable;
use serde_json::json;

use crate::support::{connect, ids, installed, one_connection_dsn, put, raw, sampled};
use crate::upgrade::{pre_folding, with_multiple_birth_moved};

const EVERYTHING: UpgradeOpts = UpgradeOpts {
    allow_destructive: true,
    reshred_moved: true,
};

/// Every column, index, constraint and trigger of a schema.
async fn shape(schema: &str) -> BTreeSet<String> {
    let mut conn = raw().await;
    let mut out = BTreeSet::new();
    for sql in [
        "SELECT CONCAT_WS('|', 'column', table_name, column_name, column_type, is_nullable, \
                          IFNULL(collation_name, '')) \
         FROM information_schema.columns WHERE table_schema = ?",
        "SELECT CONCAT_WS('|', 'index', table_name, index_name, seq_in_index, column_name, \
                          IFNULL(sub_part, '')) \
         FROM information_schema.statistics WHERE table_schema = ?",
        "SELECT CONCAT_WS('|', 'constraint', table_name, constraint_name, constraint_type) \
         FROM information_schema.table_constraints WHERE table_schema = ?",
        "SELECT CONCAT_WS('|', 'trigger', trigger_name, event_object_table, event_manipulation) \
         FROM information_schema.triggers WHERE trigger_schema = ?",
    ] {
        let rows: Vec<String> = conn.exec(sql, (schema,)).await.expect(sql);
        assert!(!rows.is_empty(), "{sql}");
        out.extend(rows);
    }
    out
}

/// The live schema of `map` is the one an uninterrupted upgrade from `old` gives.
async fn assert_like_an_uninterrupted_upgrade(old: &RelMap, map: &RelMap) {
    let (mut before, mut reference) = (old.clone(), map.clone());
    reference.schema = format!("{}_ref", map.schema);
    before.schema.clone_from(&reference.schema);
    installed(&before).await.expect("reference");
    let fresh = connect(&reference).await;
    fresh
        .upgrade_with("new-sum", EVERYTHING)
        .await
        .expect("uninterrupted");
    let (want, got) = (shape(&reference.schema).await, shape(&map.schema).await);
    let missing: Vec<_> = want.difference(&got).collect();
    let extra: Vec<_> = got.difference(&want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:?}, extra {extra:?}"
    );
    fresh.drop_schema().await.expect("drop reference");
}

/// `Patient` before folding existed and without `Basic`, and the map that adds
/// both: new tables, new columns and new indexes.
fn growing(schema: &str) -> (RelMap, RelMap) {
    let new = sampled(schema, &["Patient", "Basic"]);
    let mut old = pre_folding(&new);
    old.resources.remove("Basic");
    (old, new)
}

fn twin(id: &str) -> serde_json::Value {
    json!({"resourceType": "Patient", "id": id, "multipleBirthBoolean": true,
           "name": [{"family": "Ámélie"}]})
}

/// The table and column that hold the folded family name.
fn family_norm(map: &RelMap) -> (String, String) {
    let mut tables = map.resources["Patient"].tables.iter();
    tables
        .find_map(|t| {
            let (_, dst) = t.norm_cols.iter().find(|(src, _)| src == "family")?;
            Some((t.name.clone(), dst.clone()))
        })
        .expect("a folded family name")
}

#[tokio::test]
async fn an_upgrade_stopped_among_the_new_tables_can_be_run_again() {
    let (old, new) = growing("fhir_mariadb_res_adds");
    let Some(s) = installed(&old).await else {
        return;
    };
    put(&s, twin("keep")).await;
    let sc = &new.schema;
    let last = &new.resources["Basic"].tables.last().expect("tables").name;
    s.exec_raw(&format!("CREATE TABLE `{sc}`.`{last}` (`x` INT)"))
        .await
        .expect("obstacle");

    let store = connect(&new).await;
    let msg = store
        .upgrade("new-sum", false)
        .await
        .expect_err("stopped")
        .to_string();
    assert!(msg.contains("M14.35"), "{msg}");
    let tables = store.table_count().await.expect("count");
    s.exec_raw(&format!("DROP TABLE `{sc}`.`{last}`"))
        .await
        .expect("clear");
    assert!(
        tables > s.map().resources["Patient"].tables.len() + 4,
        "the first run created nothing, so there was nothing to resume"
    );

    let report = store.upgrade("new-sum", false).await.expect("resumed");
    assert!(report.additive > 0 && report.folded > 0, "{report:?}");
    assert_like_an_uninterrupted_upgrade(&old, &new).await;
    assert_eq!(
        ids(&store, "Patient", &[("family", "amel")]).await,
        ["keep"]
    );
    store.search_ready().await.expect("ready");
    store.drop_schema().await.expect("drop");
}

/// The client goes away at arbitrary moments, each time later than the last,
/// while the server may still be running its statement.
#[tokio::test]
async fn an_upgrade_cut_off_at_any_moment_can_be_run_again() {
    let (old, new) = growing("fhir_mariadb_res_cut");
    let Some(s) = installed(&old).await else {
        return;
    };
    put(&s, twin("keep")).await;
    let (mut cut, mut wait) = (0, Duration::from_millis(20));
    loop {
        // A store of its own, as a restarted process would have.
        let store = connect(&new).await;
        match tokio::time::timeout(wait, store.upgrade("new-sum", false)).await {
            Ok(done) => {
                done.unwrap_or_else(|e| panic!("after {cut} interruptions: {e}"));
                break;
            }
            Err(_) => cut += 1,
        }
        wait += wait / 4;
    }
    assert!(cut > 2, "only {cut} interruptions");
    assert_like_an_uninterrupted_upgrade(&old, &new).await;
    let store = connect(&new).await;
    store.search_ready().await.expect("ready");
    assert_eq!(
        ids(&store, "Patient", &[("family", "amel")]).await,
        ["keep"]
    );
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn an_upgrade_stopped_in_the_reshred_can_be_run_again() {
    let old = sampled("fhir_mariadb_res_shred", &["Patient"]);
    let Some(s) = installed(&old).await else {
        return;
    };
    for id in ["a", "b", "zz"] {
        put(&s, twin(id)).await;
    }
    let sc = &old.schema;
    s.exec_raw(&format!(
        "CREATE TRIGGER `{sc}`.`obstacle` BEFORE DELETE ON `{sc}`.`patient` FOR EACH ROW \
         BEGIN IF OLD.id = 'zz' THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'obstacle'; \
         END IF; END"
    ))
    .await
    .expect("obstacle");

    let new = with_multiple_birth_moved(&old);
    let store = connect(&new).await;
    let msg = store
        .upgrade_with("new-sum", EVERYTHING)
        .await
        .expect_err("stopped")
        .to_string();
    assert!(msg.contains("obstacle"), "{msg}");
    s.exec_raw(&format!("DROP TRIGGER `{sc}`.`obstacle`"))
        .await
        .expect("clear");

    let report = store
        .upgrade_with("new-sum", EVERYTHING)
        .await
        .expect("resumed");
    assert_eq!(report.reshredded, 1, "the first run carried the other two");
    for id in ["a", "b", "zz"] {
        let got = store.get("Patient", id).await.expect("get").expect(id);
        assert_eq!(got, twin(id));
    }
    assert_like_an_uninterrupted_upgrade(&old, &new).await;
    store.drop_schema().await.expect("drop");
}

/// Stopped once one of two moved columns is gone. A resource saved in the old
/// shape in the meantime is still carried, read through what is left of it.
#[tokio::test]
async fn an_upgrade_stopped_between_two_drops_can_be_run_again() {
    let full = sampled("fhir_mariadb_res_drops", &["Patient", "Basic"]);
    let Some(s) = installed(&full).await else {
        return;
    };
    put(&s, twin("a")).await;
    put(&s, json!({"resourceType": "Patient", "id": "late"})).await;
    let sc = &full.schema;
    // The server refuses to drop a column that a generated one is built on.
    s.exec_raw(&format!(
        "ALTER TABLE `{sc}`.`patient` ADD COLUMN `obstacle` INT \
         AS (`multiple_birth_integer`) VIRTUAL"
    ))
    .await
    .expect("obstacle");

    let mut new = with_multiple_birth_moved(&full);
    new.resources.remove("Basic");
    let store = connect(&new).await;
    store
        .upgrade_with("new-sum", EVERYTHING)
        .await
        .expect_err("stopped");
    let left = shape(sc).await;
    let holds = |column: &str| {
        let row = format!("column|patient|{column}|");
        left.iter().any(|l| l.starts_with(&row))
    };
    assert!(!holds("multiple_birth_boolean") && holds("multiple_birth_integer"));

    s.exec_raw(&format!(
        "ALTER TABLE `{sc}`.`patient` DROP COLUMN `obstacle`"
    ))
    .await
    .expect("clear");
    s.exec_raw(&format!(
        "UPDATE `{sc}`.`patient` SET `multiple_birth_integer` = 2 WHERE `id` = 'late'"
    ))
    .await
    .expect("a write in the old shape");

    let report = store
        .upgrade_with("new-sum", EVERYTHING)
        .await
        .expect("resumed");
    assert_eq!(report.reshredded, 1);
    let late = store
        .get("Patient", "late")
        .await
        .expect("get")
        .expect("late");
    assert_eq!(late["multipleBirthInteger"], 2);
    let a = store.get("Patient", "a").await.expect("get").expect("a");
    assert_eq!(a, twin("a"));
    assert_like_an_uninterrupted_upgrade(&full, &new).await;
    store.drop_schema().await.expect("drop");
}

/// Resuming skips only what is really there: a column of that name with
/// another type is not this upgrade's work.
#[tokio::test]
async fn a_left_over_column_of_another_type_is_refused() {
    let full = sampled("fhir_mariadb_res_type", &["Patient"]);
    let mut old = full.clone();
    let patient = old.resources.get_mut("Patient").expect("Patient");
    patient.tables[0].cols.retain(|c| c.name != "gender");
    patient.search.retain(|d| d.code != "gender");
    let Some(s) = installed(&old).await else {
        return;
    };
    s.exec_raw("ALTER TABLE `fhir_mariadb_res_type`.`patient` ADD COLUMN `gender` INT")
        .await
        .expect("left over");
    let store = connect(&full).await;
    let msg = store
        .upgrade("new-sum", false)
        .await
        .expect_err("refused")
        .to_string();
    assert!(
        msg.contains("patient.gender") && msg.contains("manual migration"),
        "{msg}"
    );
    store.drop_schema().await.expect("drop");
}

/// `L13`: once the new map is recorded and until the backfill is done, the
/// schema says it is not ready, and a second run finishes the job.
#[tokio::test]
async fn a_schema_whose_backfill_failed_is_refused_until_the_upgrade_finishes() {
    let (old, new) = growing("fhir_mariadb_res_fill");
    let Some(s) = installed(&old).await else {
        return;
    };
    put(&s, twin("keep")).await;
    let (table, _) = family_norm(&new);
    let sc = &new.schema;
    s.exec_raw(&format!(
        "CREATE TRIGGER `{sc}`.`obstacle` BEFORE UPDATE ON `{sc}`.`{table}` FOR EACH ROW \
         SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'obstacle'"
    ))
    .await
    .expect("obstacle");

    let store = connect(&new).await;
    let msg = store
        .upgrade("new-sum", false)
        .await
        .expect_err("the backfill fails")
        .to_string();
    assert!(msg.contains("obstacle"), "{msg}");
    assert_eq!(
        store.installed_checksum().await.expect("sum").as_deref(),
        Some("new-sum")
    );
    assert!(
        ids(&store, "Patient", &[("family", "amel")])
            .await
            .is_empty()
    );
    for refusal in [
        store.search_ready().await.expect_err("not ready"),
        store.init("new-sum").await.expect_err("not ready"),
    ] {
        assert!(refusal.to_string().contains("run upgrade"), "{refusal}");
    }

    s.exec_raw(&format!("DROP TRIGGER `{sc}`.`obstacle`"))
        .await
        .expect("clear");
    let report = store.upgrade("new-sum", false).await.expect("resumed");
    assert!(report.folded > 0, "{report:?}");
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("new-sum").await.expect("same map"), 0);
    assert_eq!(
        ids(&store, "Patient", &[("family", "amel")]).await,
        ["keep"]
    );
    store.drop_schema().await.expect("drop");
}

/// `L12`, `L13`: values folded under version 1 are found again after an upgrade,
/// although the map and its checksum have not changed, and even when the first
/// attempt stops in the middle.
#[tokio::test]
async fn values_folded_by_the_older_fold_are_refolded() {
    let map = sampled("fhir_mariadb_res_fold", &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let (table, dst) = family_norm(&map);
    let sc = &map.schema;
    for (id, family) in [("greek", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ"), ("other", "Müller")] {
        put(
            &store,
            json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
        )
        .await;
    }
    // As version 1 left them. The second value is a stand-in that a refold of
    // everything would overwrite.
    for sql in [
        format!("UPDATE `{sc}`.`{table}` SET `{dst}` = 'στασινοπουλος' WHERE `rid` = 'greek'"),
        format!("UPDATE `{sc}`.`{table}` SET `{dst}` = 'untouched' WHERE `rid` = 'other'"),
        format!("DELETE FROM `{sc}`.`fhir_mariadb_meta` WHERE `key` = 'fold_version'"),
        format!(
            "CREATE TRIGGER `{sc}`.`obstacle` BEFORE UPDATE ON `{sc}`.`{table}` FOR EACH ROW \
             BEGIN IF NEW.`{dst}` IS NOT NULL THEN SIGNAL SQLSTATE '45000' \
             SET MESSAGE_TEXT = 'obstacle'; END IF; END"
        ),
    ] {
        store.exec_raw(&sql).await.expect(&sql);
    }
    let whole = [("family", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ")];
    assert!(ids(&store, "Patient", &whole).await.is_empty());
    for refusal in [
        store.search_ready().await.expect_err("stale"),
        store.init("sum").await.expect_err("stale"),
    ] {
        let msg = refusal.to_string();
        assert!(
            msg.contains("fold version 1") && msg.contains("run upgrade"),
            "{msg}"
        );
    }

    store
        .upgrade("sum", false)
        .await
        .expect_err("stopped in the backfill");
    let refusal = store.search_ready().await.expect_err("unfinished");
    assert!(refusal.to_string().contains("not finished"), "{refusal}");

    store
        .exec_raw(&format!("DROP TRIGGER `{sc}`.`obstacle`"))
        .await
        .expect("clear");
    let report = store.upgrade("sum", false).await.expect("resumed");
    assert_eq!(report.folded, 1);
    store.search_ready().await.expect("ready");
    for (name, value) in [
        ("family", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ"),
        ("family", "Στασινόπουλος"),
        ("family:contains", "ΠΟΥΛΟΣ"),
    ] {
        assert_eq!(ids(&store, "Patient", &[(name, value)]).await, ["greek"]);
    }
    assert_eq!(
        ids(&store, "Patient", &[("family", "unt")]).await,
        ["other"]
    );
    store.drop_schema().await.expect("drop");
}

/// A fold this build cannot reproduce is refused before anything changes.
#[tokio::test]
async fn an_unknown_fold_version_is_refused() {
    let map = sampled("fhir_mariadb_res_unknown", &["Basic"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let next = (FOLD_VERSION + 1).to_string();
    for (version, says) in [
        (next.as_str(), "fold version"),
        ("0", "fold version 0"),
        ("two", "not a number"),
    ] {
        store
            .exec_raw(&format!(
                "UPDATE `{}`.`fhir_mariadb_meta` SET `value` = '{version}' \
                 WHERE `key` = 'fold_version'",
                map.schema
            ))
            .await
            .expect("record");
        for refusal in [
            store.search_ready().await.expect_err("unknown"),
            store.init("sum").await.expect_err("unknown"),
            store.upgrade("next", true).await.expect_err("unknown"),
        ] {
            assert!(refusal.to_string().contains(says), "{version}: {refusal}");
        }
        assert_eq!(
            store.installed_checksum().await.expect("sum").as_deref(),
            Some("sum")
        );
    }
    store.drop_schema().await.expect("drop");
}

/// Writers change each resource as soon as its lock is free, so they land right
/// after the re-shred commits it. That is not a failed re-shred.
#[tokio::test]
async fn ordinary_writes_during_a_reshred_do_not_stop_it() {
    let old = sampled("fhir_mariadb_res_busy", &["Patient"]);
    let Some(s) = installed(&old).await else {
        return;
    };
    let all: Vec<String> = (0..40).map(|i| format!("p{i:02}")).collect();
    for id in &all {
        put(&s, twin(id)).await;
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let (all, stop) = (all.clone(), stop.clone());
            tokio::spawn(async move {
                let mut conn = raw().await;
                let genders = ["male", "female", "other", "unknown"];
                for round in 0usize.. {
                    for id in all.iter().skip(w).step_by(4) {
                        if stop.load(std::sync::atomic::Ordering::SeqCst) {
                            return;
                        }
                        // A victim of a deadlock just tries the next one.
                        let _ = conn
                            .exec_drop(
                                "UPDATE `fhir_mariadb_res_busy`.`patient` SET `gender` = ? \
                                 WHERE `id` = ?",
                                (genders[round % 4], id),
                            )
                            .await;
                    }
                }
            })
        })
        .collect();

    let store = connect(&with_multiple_birth_moved(&old)).await;
    let result = store.upgrade_with("new-sum", EVERYTHING).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for w in writers {
        w.await.expect("writer");
    }
    assert_eq!(result.expect("upgrade").reshredded, all.len());
    store.drop_schema().await.expect("drop");
}

/// Nothing in an upgrade waits for a second connection.
#[tokio::test]
async fn an_upgrade_needs_only_one_connection() {
    let old = sampled("fhir_mariadb_res_one", &["Patient"]);
    let Some(s) = installed(&old).await else {
        return;
    };
    s.put(&twin("a"), &Audit::default()).await.expect("seed");
    let map = Arc::new(with_multiple_birth_moved(&old));
    let store = MariaDbStore::connect_with(&one_connection_dsn(), map, SslMode::Disabled)
        .await
        .expect("connect");
    let work = store.upgrade_with("new-sum", EVERYTHING);
    let report = tokio::time::timeout(Duration::from_secs(120), work)
        .await
        .expect("waited for a second connection")
        .expect("upgrade");
    assert_eq!(report.reshredded, 1);
    store.drop_schema().await.expect("drop");
}

/// `P6.4`, M14.40: a schema that an earlier release installed from the same map
/// gets this release's indexes and loses the ones they replace.
#[tokio::test]
async fn an_upgrade_from_the_same_map_brings_the_indexes_up_to_date() {
    let map = sampled("fhir_mariadb_up_index", &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let s = &map.schema;
    let fresh = shape(s).await;
    for sql in [
        format!("DROP INDEX patient_identifier_value_system_ix ON {s}.patient_identifier"),
        format!("DROP INDEX patient_last_updated_ix ON {s}.patient"),
        format!("DROP INDEX patient_history_last_updated_version_id_id_ix ON {s}.patient_history"),
        format!(
            "CREATE INDEX patient_identifier_system_value_ix \
             ON {s}.patient_identifier (`system`(255), `value`(255))"
        ),
    ] {
        store.exec_raw(&sql).await.expect(&sql);
    }
    assert_ne!(shape(s).await, fresh);

    let report = store.upgrade("sum", false).await.expect("upgrade");
    assert_eq!(report.additive, 3, "the three missing indexes");
    assert_eq!(shape(s).await, fresh);
    let again = store.upgrade("sum", false).await.expect("again");
    assert_eq!(again.additive, 0);
    store.drop_schema().await.expect("drop");
}
