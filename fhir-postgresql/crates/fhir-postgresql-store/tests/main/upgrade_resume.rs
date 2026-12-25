//! An upgrade that stops part-way finishes when it is run again (M14.29), and
//! until then the store says its searches cannot be trusted (L13).

use std::collections::BTreeSet;

use fhir_postgresql_map::RelMap;
use fhir_postgresql_map::ddl::search_index_defs;
use fhir_postgresql_store::{Store, UpgradeOpts};
use serde_json::{Value, json};

use crate::support::{connect, fresh, noise, params, raw, reduced_map};
use crate::upgrade::with_multiple_birth_moved;

const CARRY: UpgradeOpts = UpgradeOpts {
    allow_destructive: true,
    reshred_moved: true,
};

/// Every column, index, constraint and trigger of a schema, by definition.
async fn shape(schema: &str) -> BTreeSet<String> {
    raw()
        .await
        .query(
            "WITH rel AS (SELECT c.oid, c.relname::text AS name FROM pg_class c \
                          JOIN pg_namespace n ON n.oid = c.relnamespace \
                          WHERE n.nspname = $1 AND c.relkind = 'r') \
             SELECT 'column ' || rel.name || '.' || a.attname || ' ' \
                    || format_type(a.atttypid, a.atttypmod) || ' ' \
                    || a.attcollation::regcollation::text || ' ' || a.attnotnull::text \
             FROM rel JOIN pg_attribute a ON a.attrelid = rel.oid \
             WHERE a.attnum > 0 AND NOT a.attisdropped \
             UNION ALL \
             SELECT pg_get_indexdef(i.indexrelid) FROM rel JOIN pg_index i ON i.indrelid = rel.oid \
             UNION ALL \
             SELECT rel.name || ' ' || pg_get_constraintdef(k.oid) \
             FROM rel JOIN pg_constraint k ON k.conrelid = rel.oid \
             UNION ALL \
             SELECT pg_get_triggerdef(t.oid) FROM rel JOIN pg_trigger t ON t.tgrelid = rel.oid \
             WHERE NOT t.tgisinternal",
            &[&schema],
        )
        .await
        .expect("catalogue")
        .iter()
        .map(|r| r.get::<_, String>(0).replace(&format!("{schema}."), ""))
        .collect()
}

fn assert_same_shape(got: &BTreeSet<String>, want: &BTreeSet<String>) {
    let missing: Vec<_> = want.difference(got).collect();
    let extra: Vec<_> = got.difference(want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "not the schema a fresh install makes\nmissing: {missing:#?}\nextra: {extra:#?}"
    );
}

/// Make `event` on `table` fail while `condition` holds, until [`repair`].
async fn break_on(store: &Store, table: &str, event: &str, condition: &str) {
    store
        .execute_raw_for_test(&format!(
            "CREATE FUNCTION stop_here() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'stopped here'; END $$;
             CREATE TRIGGER stop_here BEFORE {event} ON {table} \
             FOR EACH ROW WHEN ({condition}) EXECUTE FUNCTION stop_here();"
        ))
        .await
        .expect("break");
}

async fn repair(store: &Store) {
    store
        .execute_raw_for_test("DROP FUNCTION stop_here CASCADE")
        .await
        .expect("repair");
}

async fn stops(store: &Store, why: &str) {
    let err = store
        .upgrade_with("new", CARRY)
        .await
        .expect_err("the upgrade must stop");
    assert!(err.to_string().contains(why), "expected {why:?}: {err}");
    // Stopped before the new map was recorded: neither map can be mounted.
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("old")
    );
}

#[tokio::test]
async fn an_upgrade_stopped_in_each_phase_finishes_when_rerun() {
    const TYPES: &[&str] = &["Basic", "Patient"];
    let Some(full) = reduced_map("cov_resume", TYPES) else {
        return;
    };
    let mut old = full.clone();
    old.resources.remove("Basic").expect("Basic");
    old.resources.get_mut("Patient").expect("Patient").tables[0]
        .cols
        .pop()
        .expect("a column to add back");
    let store = connect(old).await;
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("init");
    let twins = ["a", "b"]
        .map(|id| json!({"resourceType": "Patient", "id": id, "multipleBirthInteger": 2}));
    for twin in &twins {
        store.put(twin).await.expect("seed");
    }
    let new = connect(with_multiple_birth_moved(&full)).await;

    // After the additions, with one of two resources carried.
    break_on(&new, "patient", "INSERT", "NEW.id = 'b'").await;
    stops(&new, "stopped here").await;
    repair(&new).await;

    // A table the stopped run made, short of a column it should have.
    let basic = &full.resources["Basic"].tables[0];
    let last = &basic.cols.last().expect("a column").name;
    new.execute_raw_for_test(&format!(
        "ALTER TABLE \"{}\" DROP COLUMN \"{last}\"",
        basic.name
    ))
    .await
    .expect("half made");

    // At the first drop, with the other resource carried.
    new.execute_raw_for_test("CREATE VIEW in_use AS SELECT multiple_birth_integer FROM patient")
        .await
        .expect("view");
    stops(&new, "in_use").await;
    new.execute_raw_for_test(
        "DROP VIEW in_use; ALTER TABLE patient DROP COLUMN multiple_birth_boolean",
    )
    .await
    .expect("one of two drops");

    // After the last drop, before the new map is recorded.
    break_on(&new, "fhir_postgresql_meta", "INSERT", "true").await;
    stops(&new, "stopped here").await;
    repair(&new).await;

    let report = new.upgrade_with("new", CARRY).await.expect("resume");
    assert_eq!(
        (report.additive, report.destructive, report.reshredded),
        (0, 0, 0),
        "everything had already been applied"
    );
    new.search_ready().await.expect("ready");
    for twin in &twins {
        let id = twin["id"].as_str().expect("id");
        let got = new.get("Patient", id).await.expect("get").expect("kept");
        assert_eq!((&got.resource, got.version_id), (twin, 1));
    }

    let mut other = reduced_map("cov_resume_fresh", TYPES).expect("map");
    other = with_multiple_birth_moved(&other);
    let other = connect(other).await;
    other.drop_schema().await.expect("drop");
    other.init("new").await.expect("init");
    assert_same_shape(&shape("cov_resume").await, &shape("cov_resume_fresh").await);
}

/// An index build outlasts a limit meant for requests, so an upgrade has none,
/// and the connections the store serves from keep theirs (M14.18).
#[tokio::test]
async fn an_upgrade_has_no_statement_timeout_and_leaves_none_behind() {
    let Some(store) = fresh("cov_uplimit", &["Patient"]).await else {
        return;
    };
    let limit_is = |want: &str| {
        format!(
            "IF current_setting('statement_timeout') <> '{want}' THEN \
             RAISE EXCEPTION 'limit is %', current_setting('statement_timeout'); END IF;"
        )
    };
    store
        .execute_raw_for_test(&format!(
            "CREATE FUNCTION stop_here() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN {} RETURN NEW; END $$;
             CREATE TRIGGER stop_here BEFORE INSERT ON fhir_postgresql_meta \
             FOR EACH ROW EXECUTE FUNCTION stop_here();",
            limit_is("0")
        ))
        .await
        .expect("trigger");
    store.upgrade("next", false).await.expect("upgrade");
    for _ in 0..3 {
        store
            .execute_raw_for_test(&format!("DO $$ BEGIN {} END $$", limit_is("30s")))
            .await
            .expect("an ordinary connection");
    }
}

async fn refuses_to_serve(store: &Store, checksum: &str, why: &str) {
    for err in [
        store.search_ready().await.expect_err("search_ready"),
        store.init(checksum).await.expect_err("init"),
    ] {
        assert!(err.to_string().contains(why), "expected {why:?}: {err}");
    }
}

async fn found(store: &Store, family: &str) -> Vec<String> {
    store
        .search("Patient", &params(&[("family", family)]), 10, 0)
        .await
        .expect("search")
}

fn named(id: &str, family: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]})
}

/// L12a, L13: values folded under version 1 are refolded, though the map and
/// its checksum have not changed.
#[tokio::test]
async fn values_from_an_older_fold_are_refolded() {
    let Some(store) = fresh("cov_refold", &["Patient"]).await else {
        return;
    };
    store
        .put(&named("greek", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ"))
        .await
        .expect("put");
    store.put(&named("other", "Muñoz")).await.expect("put");
    assert_eq!(found(&store, "ΣΤΑΣ").await, ["greek"]);
    store
        .init("reduced-checksum")
        .await
        .expect("a new install is current");

    // As version 1 left it: a final sigma, and no record of the version.
    store
        .execute_raw_for_test(
            "UPDATE patient_name SET family_norm = 'στασινοπουλος' WHERE rid = 'greek';
             DELETE FROM fhir_postgresql_meta WHERE key = 'fold_version'",
        )
        .await
        .expect("age");
    assert!(found(&store, "ΣΤΑΣΙΝΟΠΟΥΛΟΣ").await.is_empty());
    refuses_to_serve(&store, "reduced-checksum", "run upgrade").await;

    let report = store
        .upgrade("reduced-checksum", false)
        .await
        .expect("upgrade");
    assert_eq!((report.additive, report.folded), (0, 1));
    assert_eq!(found(&store, "ΣΤΑΣΙΝΟΠΟΥΛΟΣ").await, ["greek"]);
    assert_eq!(found(&store, "munoz").await, ["other"]);
    store.search_ready().await.expect("ready");
    assert!(!store.init("reduced-checksum").await.expect("init"));

    // A version this build does not know, or cannot read, is refused by all.
    for (version, why) in [("99", "fold version 99"), ("two", "not a number")] {
        store
            .execute_raw_for_test(&format!(
                "UPDATE fhir_postgresql_meta SET value = '{version}' WHERE key = 'fold_version'"
            ))
            .await
            .expect("set");
        refuses_to_serve(&store, "reduced-checksum", why).await;
        let err = store
            .upgrade("reduced-checksum", false)
            .await
            .expect_err("upgrade");
        assert!(err.to_string().contains(why), "{err}");
    }
}

/// L13: the new map is on record before the backfill ends, so the store must
/// not serve searches until a rerun has finished it.
#[tokio::test]
async fn an_unfinished_backfill_is_not_served() {
    let Some(store) = fresh("cov_pending", &["Patient"]).await else {
        return;
    };
    store.put(&named("p", "Müller")).await.expect("put");
    store
        .execute_raw_for_test("UPDATE patient_name SET family_norm = NULL")
        .await
        .expect("an unfilled column");
    break_on(&store, "patient_name", "UPDATE", "true").await;
    store
        .upgrade("next", false)
        .await
        .expect_err("the backfill must stop");
    repair(&store).await;

    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("next")
    );
    assert!(found(&store, "muller").await.is_empty());
    refuses_to_serve(&store, "next", "run upgrade").await;

    let report = store.upgrade("next", false).await.expect("resume");
    assert_eq!(report.folded, 1);
    assert_eq!(found(&store, "muller").await, ["p"]);
    store.search_ready().await.expect("ready");
}

#[tokio::test]
async fn a_schema_that_is_not_installed_is_not_ready() {
    let Some(map) = reduced_map("cov_notready", &["Patient"]) else {
        return;
    };
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    let err = store.search_ready().await.expect_err("not installed");
    assert!(err.to_string().contains("not installed"), "{err}");
}

/// The schema as releases before M14.23a made it: whole text columns in the
/// search indexes, none on `last_updated`, no `TRUNCATE` trigger, no recorded
/// fold version.
async fn age(store: &Store, map: &RelMap) {
    let mut sql = vec!["DELETE FROM fhir_postgresql_meta WHERE key = 'fold_version'".to_string()];
    for rm in map.resources.values() {
        for ix in search_index_defs(&map.schema, rm) {
            let Some(old) = ix.supersedes else {
                if ix.sql.contains("\"last_updated\"") {
                    sql.push(format!("DROP INDEX \"{}\"", ix.name));
                }
                continue;
            };
            let (_, cols) = ix
                .sql
                .rsplit_once(&format!("\"{}\" (", ix.table))
                .expect("cols");
            let whole = cols.replace("left(", "").replace(", 256)", "");
            sql.push(format!("DROP INDEX \"{}\"", ix.name));
            sql.push(format!(
                "CREATE INDEX \"{old}\" ON \"{}\" ({whole}",
                ix.table
            ));
        }
    }
    sql.push("DROP TRIGGER value_set_history_no_truncate_trg_ix ON value_set_history".to_string());
    store
        .execute_raw_for_test(&sql.join(";\n"))
        .await
        .expect("age");
}

/// M14.23a: an existing schema gets the prefix indexes, and loses the ones that
/// refuse long values, though the map and its checksum have not changed.
#[tokio::test]
async fn an_upgrade_replaces_whole_column_indexes() {
    let Some(store) = fresh("cov_reindex", &["ValueSet"]).await else {
        return;
    };
    let fresh_shape = shape("cov_reindex").await;
    age(&store, store.map()).await;
    let long = json!({"resourceType": "ValueSet", "id": "v", "status": "draft",
                      "description": noise(7, 8_000, 'a' as u32, 26)});
    let err = store
        .put(&long)
        .await
        .expect_err("the old index refuses it");
    assert!(err.to_string().contains("[54000]"), "{err}");

    let report = store
        .upgrade("reduced-checksum", false)
        .await
        .expect("upgrade");
    assert!(report.additive > 0, "the new indexes");
    assert_same_shape(&shape("cov_reindex").await, &fresh_shape);
    store.put(&long).await.expect("put");
    let again = store
        .upgrade("reduced-checksum", false)
        .await
        .expect("again");
    assert_eq!((again.additive, again.folded), (0, 0));
}

/// `P6.4`, M14.32: a schema that 0.7.0 installed from the same map gets this
/// release's indexes and loses the ones they replace.
#[tokio::test]
async fn an_upgrade_from_the_same_map_brings_the_indexes_up_to_date() {
    let Some(store) = fresh("cov_index_order", &["Patient"]).await else {
        return;
    };
    let fresh_shape = shape("cov_index_order").await;
    store
        .execute_raw_for_test(
            "DROP INDEX patient_identifier_value_system_left256_ix; \
             DROP INDEX patient_last_updated_ix; \
             DROP INDEX patient_history_last_updated_version_id_ix; \
             CREATE INDEX patient_identifier_system_value_left256_ix \
                 ON patient_identifier (left(system, 256), left(value, 256))",
        )
        .await
        .expect("as 0.7.0 left it");
    let upgrade = || store.upgrade("reduced-checksum", false);
    let report = upgrade().await.expect("upgrade");
    assert_eq!(report.additive, 3, "the three missing indexes");
    assert_same_shape(&shape("cov_index_order").await, &fresh_shape);
    assert_eq!(upgrade().await.expect("again").additive, 0);
}
