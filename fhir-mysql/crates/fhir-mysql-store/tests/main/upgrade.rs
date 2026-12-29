//! Schema upgrade and the `_norm` backfill (`O10.4a`, `L13`, `L14`).
//!
//! Closes this port's share of audit **F-15**: `fhir-postgresql` had `upgrade`
//! and `backfill_norm` and the other five had neither, so on them the
//! accent-folding fix (T90) was a full reload rather than a migration. An
//! operator deploying the corrected fold against an existing database got
//! searches matching neither the old spelling nor the new — silently.
//!
//! The "old deployment" is the shipped relmap asset reduced in memory to the
//! shape the model documents as pre-folding (`TargetKind::Str::norm` is `None`
//! "only for maps generated before folding existed"), so the reduction is exact
//! rather than an approximation.
//!
//! Two things here are MySQL's doing and not choices, and each has its own test:
//!
//! - **No transactional DDL.** A failed upgrade leaves a partial schema. That
//!   cannot be prevented, so it is reported (`M14.35`).
//! - **`CREATE INDEX` is not idempotent** — MySQL has no `IF NOT EXISTS` for it
//!   — so reconciling the access-log indexes wholesale fails on the second run
//!   with `Duplicate key name` (audit **F-28**). `a_second_upgrade_is_a_no_op`
//!   is what catches that.
//!
//! Needs `FHIR_MYSQL_TEST_DSN`; `scripts/db.sh up` prints it.

use std::sync::Arc;

use fhir_mysql_map::model::{RelMap, TargetKind};
use fhir_mysql_store::mysql::MySqlStore;
use serde_json::json;

use crate::common;
use crate::support::sampled;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

/// The map as it would have been before folding existed: `Patient`'s `_norm`
/// columns gone, its `norm_cols` pairings gone, and its string search targets
/// pointing at the unfolded column.
///
/// Removing the columns without also clearing the search targets would produce a
/// map that cannot install — `search_indexes` would emit an index over a column
/// no table has.
pub(crate) fn pre_folding(m: &RelMap) -> RelMap {
    let mut m = m.clone();
    if let Some(rm) = m.resources.get_mut("Patient") {
        for t in &mut rm.tables {
            let norm: Vec<String> = t.norm_cols.iter().map(|(_, d)| d.clone()).collect();
            t.cols.retain(|c| !norm.contains(&c.name));
            t.norm_cols.clear();
        }
        for def in &mut rm.search {
            for target in &mut def.targets {
                if let TargetKind::Str { norm, .. } = &mut target.kind {
                    *norm = None;
                }
            }
        }
    }
    m
}

/// An existing deployment: the reduced schema installed, with one patient in it
/// whose name needs folding to be found.
async fn seeded(schema: &str) -> Option<(RelMap, MySqlStore)> {
    let full = sampled(schema, &["Patient", "Basic"]);
    let old = pre_folding(&full);
    // `Basic` absent from the old map, so the upgrade must create its tables.
    let mut old = old;
    old.resources.remove("Basic");

    let store = MySqlStore::connect(&dsn()?, Arc::new(old))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "name": [{"family": "Ámélie", "given": ["Zoë"]}]}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let new_store = MySqlStore::connect(&dsn()?, Arc::new(full.clone()))
        .await
        .expect("connect new");
    Some((full, new_store))
}

/// `ai_ci` equates hiragana with katakana, which the fold does not: the backfill
/// must fold each stored spelling, not one representative of its collation class.
#[tokio::test]
async fn the_backfill_folds_each_spelling_separately() {
    let Some((_, store)) = seeded("fhir_mysql_up_kana").await else {
        return;
    };
    let old = reconnect(pre_folding(&sampled("fhir_mysql_up_kana", &["Patient"]))).await;
    for (id, family) in [("hira", "かな"), ("kata", "カナ")] {
        old.put(
            &json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed");
    }
    store.upgrade("new-sum", false).await.expect("upgrade");
    for (id, family) in [("hira", "かな"), ("kata", "カナ")] {
        let got = store
            .search("Patient", &[("family".into(), family.into())], 10, 0)
            .await
            .expect("search");
        assert_eq!(got, [id], "{family}");
    }
    store.drop_schema().await.expect("drop");
}

/// More values than one batch holds: the backfill goes on until none is left.
#[tokio::test]
async fn a_backfill_of_more_than_one_batch_folds_every_value() {
    let Some((full, store)) = seeded("fhir_mysql_up_batches").await else {
        return;
    };
    let dsn = dsn().expect("dsn");
    let old = MySqlStore::connect(&dsn, Arc::new(pre_folding(&full)));
    let names: Vec<_> = (0..=1000)
        .map(|i| json!({"family": format!("Ünal{i}")}))
        .collect();
    let doc = json!({"resourceType": "Patient", "id": "many", "name": names});
    let audit = fhir_mysql_store::Audit::default();
    let old = old.await.expect("connect old");
    old.put(&doc, &audit).await.expect("seed");

    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(report.folded > 1000, "{}", report.folded);
    assert_eq!(store.backfill_norm().await.expect("again"), 0, "left over");
    let last = [("family".to_string(), "unal1000".to_string())];
    let got = store.search("Patient", &last, 10, 0).await.expect("search");
    assert_eq!(got, ["many"]);
    store.drop_schema().await.expect("drop");
}

/// New tables and columns arrive, and the data already there survives.
#[tokio::test]
async fn upgrade_applies_the_additive_diff_and_keeps_existing_data() {
    let Some((_, store)) = seeded("fhir_mysql_up_add").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(report.additive > 0, "expected additive changes");
    assert_eq!(report.destructive, 0, "nothing was dropped");

    let got = store
        .get("Patient", "keep")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(got["name"][0]["family"], "Ámélie");

    store
        .put(
            &json!({"resourceType": "Basic", "id": "b1", "code": {"text": "now mapped"}}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("put Basic");
    assert!(store.get("Basic", "b1").await.expect("get").is_some());
}

/// **The finding itself.** Rows written before the folded column existed must be
/// searchable by the folded spelling afterwards.
#[tokio::test]
async fn rows_written_before_the_folded_column_are_backfilled() {
    let Some((_, store)) = seeded("fhir_mysql_up_fold").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(
        report.folded > 0,
        "the upgrade added folded columns but backfilled nothing"
    );

    for spelling in ["amelie", "AMELIE", "Amélie"] {
        let hits = store
            .search("Patient", &[("name".into(), spelling.into())], 10, 0)
            .await
            .expect("search");
        assert!(
            hits.contains(&"keep".to_string()),
            "searching {spelling:?} did not find the patient seeded before the \
             folded column existed — this is exactly F-15"
        );
    }
}

/// A re-upgrade must report nothing and change nothing.
///
/// This is the one that catches **F-28**: MySQL has no
/// `CREATE INDEX IF NOT EXISTS`, so reconciling `schema_wide_objects` wholesale
/// fails here with `Duplicate key name`.
#[tokio::test]
async fn a_second_upgrade_is_a_no_op() {
    let Some((_, store)) = seeded("fhir_mysql_up_noop").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    store.upgrade("new-sum", false).await.expect("first");

    let again = store.upgrade("new-sum", false).await.expect("second");
    assert_eq!(again.additive, 0, "a re-upgrade added something");
    assert_eq!(again.destructive, 0);
    assert_eq!(again.folded, 0, "a re-upgrade re-folded values");
    assert!(store.get("Patient", "keep").await.expect("get").is_some());
}

/// The backfill is resumable, so running it again finds nothing left.
#[tokio::test]
async fn the_backfill_is_resumable() {
    let Some((_, store)) = seeded("fhir_mysql_up_resume").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let first = store
        .upgrade("new-sum", false)
        .await
        .expect("upgrade")
        .folded;
    assert!(first > 0);
    assert_eq!(
        store.backfill_norm().await.expect("second backfill"),
        0,
        "the backfill re-folded values it had already written"
    );
}

/// Dropping tables and columns needs saying so explicitly.
#[tokio::test]
async fn destructive_changes_are_refused_without_the_flag() {
    let full = sampled("fhir_mysql_up_drop", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let store = MySqlStore::connect(&d, Arc::new(pre_folding(&full)))
        .await
        .expect("connect reduced");
    let err = store
        .upgrade("reduced-sum", false)
        .await
        .expect_err("a dropping upgrade must refuse by default");
    let msg = err.to_string();
    assert!(
        msg.contains("destructive") && msg.contains("--allow-destructive"),
        "the refusal must say what to do about it: {msg}"
    );
}

/// A column whose type changed is a migration to design, not a diff to apply.
#[tokio::test]
async fn a_column_type_change_refuses() {
    let full = sampled("fhir_mysql_up_type", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let mut changed = full.clone();
    let col = {
        let rm = changed.resources.get_mut("Patient").expect("Patient");
        let c = rm.tables[0]
            .cols
            .iter_mut()
            .find(|c| c.name == "active")
            .expect("patient.active exists");
        c.ty = fhir_mysql_map::model::ColTy::Text;
        c.name.clone()
    };
    let store = MySqlStore::connect(&d, Arc::new(changed))
        .await
        .expect("connect");
    let err = store
        .upgrade("changed-sum", true)
        .await
        .expect_err("a type change must refuse even with --allow-destructive");
    let msg = err.to_string();
    assert!(
        msg.contains(&col) && msg.contains("manual migration"),
        "the refusal must name the column and say what it needs: {msg}"
    );
}

/// An install predating the stored map asset cannot be diffed, and must say
/// *that* rather than "not installed" — the remedies differ.
#[tokio::test]
async fn an_install_without_a_stored_map_asset_says_so() {
    let Some((full, store)) = seeded("fhir_mysql_up_noasset").await else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    // Simulate the older install: schema present, asset absent. Done over a
    // separate connection because the store deliberately exposes no raw exec.
    {
        use mysql_async::prelude::Queryable;
        let pool = mysql_async::Pool::new(dsn().expect("dsn").as_str());
        let mut c = pool.get_conn().await.expect("conn");
        c.query_drop(
            "DELETE FROM `fhir_mysql_up_noasset`.`fhir_mysql_meta` WHERE `key` = 'map_asset'",
        )
        .await
        .expect("delete asset");
    }
    let _ = full;

    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("no asset means no diff");
    assert!(
        err.to_string().contains("predates upgrade support"),
        "must distinguish this from 'not installed': {err}"
    );
}

/// Upgrading something never installed is a different error again.
#[tokio::test]
async fn upgrading_an_uninstalled_schema_says_it_is_not_installed() {
    let full = sampled("fhir_mysql_up_absent", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MYSQL_TEST_DSN to run");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("nothing to upgrade");
    assert!(err.to_string().contains("not installed"), "got: {err}");
}

/// `O10.4b` (**F-90**): a relocated column reaches the diff as ADD + DROP,
/// and the guard must tell it apart from a genuine removal. The surgery
/// mirrors what `G2.6a`'s force-split does to a shape: the element's columns
/// leave the base table for a child table of their own, same element path.
///
/// This used to end with "the map is deliberately not shred-consistent
/// afterwards — `upgrade` only reads table shapes, and nothing is written
/// through it". That was true when the only callers were the two refusal
/// tests below, and it stopped being true the moment `O10.4c` shredded
/// through the moved map: `shred` routes an element by `Elem.table` in the
/// node arena, not by which table lists the column, so the old helper kept
/// aiming `multipleBirthBoolean` at the base table and the insert failed on
/// a column that was no longer there.
///
/// So the relocation is now faithful. A force-split choice owns its table for
/// **every** variant, so both `multiple_birth_boolean` and
/// `multiple_birth_integer` move, and the choice element is repointed at the
/// new table.
pub(crate) fn with_multiple_birth_moved(full: &RelMap) -> RelMap {
    use fhir_mysql_map::model::{Table, TableKind};
    let mut m = full.clone();
    let rm = m.resources.get_mut("Patient").expect("Patient is mapped");
    let base = &mut rm.tables[0];
    let mut cols = Vec::new();
    let mut i = 0;
    while i < base.cols.len() {
        if base.cols[i].name.starts_with("multiple_birth") {
            cols.push(base.cols.remove(i));
        } else {
            i += 1;
        }
    }
    assert!(
        cols.iter().any(|c| c.name == "multiple_birth_boolean"),
        "multiple_birth_boolean in the base table"
    );
    let moved_to = u32::try_from(rm.tables.len()).expect("table index fits");
    rm.tables.push(Table {
        norm_cols: Vec::new(),
        adjunct_cols: Vec::new(),
        name: "patient_multiple_birth_moved".into(),
        kind: TableKind::Elem,
        path: "Patient.multipleBirth[x]".into(),
        cols,
    });
    let mut repointed = 0;
    for node in &mut rm.nodes {
        for e in &mut node.elems {
            if e.json == "multipleBirth" {
                e.table = Some(moved_to);
                repointed += 1;
            }
        }
    }
    assert_eq!(repointed, 1, "exactly one multipleBirth choice element");
    m
}

/// A moved column whose source holds data refuses by name — with the
/// destructive flag SET, because acknowledging a drop is not acknowledging
/// a relocation (`O10.4b`).
#[tokio::test]
async fn a_data_bearing_moved_column_refuses_despite_the_flag() {
    let full = sampled("fhir_mysql_up_moved", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": true}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let store = MySqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    let err = store
        .upgrade("moved-sum", true)
        .await
        .expect_err("a data-bearing move must refuse even with allow_destructive");
    let msg = err.to_string();
    assert!(
        msg.contains("moved column") && msg.contains("multiple_birth_boolean"),
        "the refusal must name the moved column: {msg}"
    );
    assert!(
        msg.contains("re-put") || msg.contains("reload"),
        "the refusal must name the disposition: {msg}"
    );
}

/// The same move over an empty source proceeds: that drop abandons nothing.
#[tokio::test]
async fn a_moved_column_with_no_data_proceeds() {
    let full = sampled("fhir_mysql_up_moved2", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "nb",
                    "name": [{"family": "Quiet"}]}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed without multipleBirth");

    let store = MySqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    let report = store
        .upgrade("moved-sum", true)
        .await
        .expect("an empty-source move is an ordinary destructive upgrade");
    assert!(report.additive > 0, "the new table must have been created");
}

/// The same relocation, carried rather than refused (`O10.4c`).
///
/// Pins the contract: the plain upgrade still refuses, the opt-in carries the
/// data, the resource comes back byte-identical, `version_id` and
/// `last_updated` survive because a representation change is not a new
/// version, and no history entry is written for it.
#[tokio::test]
async fn reshred_carries_data_across_a_moved_column() {
    let full = sampled("fhir_mysql_up_reshred", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "mb",
                     "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    store
        .put(&doc, &fhir_mysql_store::Audit::default())
        .await
        .expect("seed");
    let before = store
        .history("Patient", "mb")
        .await
        .expect("history before");

    let store = MySqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");

    // Without the opt-in the refusal still fires: O10.4c is a door, not a
    // change of default.
    let err = store
        .upgrade("moved-sum", true)
        .await
        .expect_err("the move holds data; the plain upgrade must still refuse");
    assert!(err.to_string().contains("moved column"), "got: {err}");

    let report = store
        .upgrade_with(
            "moved-sum",
            fhir_mysql_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect("re-shred upgrade");
    assert_eq!(
        report.reshredded, 1,
        "one resource crossed the shape change"
    );

    let got = store
        .get("Patient", "mb")
        .await
        .expect("get")
        .expect("still there");
    assert_eq!(
        got.get("multipleBirthBoolean"),
        doc.get("multipleBirthBoolean"),
        "the relocated element must survive the move"
    );
    assert_eq!(got.get("name"), doc.get("name"));
    let after = store.history("Patient", "mb").await.expect("history after");
    assert_eq!(
        after.len(),
        before.len(),
        "the re-shred must not write a history entry"
    );
}

/// The same move the other way: the value leaves a child table, whose rows are
/// found by their owner, for the resource's own row.
#[tokio::test]
async fn reshred_carries_data_back_out_of_a_child_table() {
    let full = sampled("fhir_mysql_up_back", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    store.drop_schema().await.expect("drop");
    store.init("moved-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_mysql_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    drop(store);

    let store = MySqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect full");
    let err = store
        .upgrade("full-sum", true)
        .await
        .expect_err("the move holds data; the plain upgrade must refuse");
    assert!(err.to_string().contains("moved column"), "got: {err}");
    let opts = fhir_mysql_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let report = store.upgrade_with("full-sum", opts).await.expect("upgrade");
    assert_eq!(report.reshredded, 1, "only the resource that holds a value");
    for doc in [&twin, &single] {
        let id = doc["id"].as_str().expect("id");
        let got = store.get("Patient", id).await.expect("get").expect("kept");
        assert_eq!(&got, doc);
        assert_eq!(
            store.history("Patient", id).await.expect("history").len(),
            1
        );
    }
    store.drop_schema().await.expect("drop");
}

/// Something in the database puts a value back into the column being emptied.
/// The column is then not dropped, and once the cause is gone a rerun finishes.
#[tokio::test]
async fn a_moved_column_that_does_not_stay_empty_is_not_dropped() {
    let full = sampled("fhir_mysql_up_left", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let moved = with_multiple_birth_moved(&full);
    let store = MySqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_mysql_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    store
        .exec_raw("ALTER TABLE `fhir_mysql_up_left`.`patient` ALTER COLUMN `multiple_birth_boolean` SET DEFAULT 1")
        .await
        .expect("default");
    drop(store);

    let store = MySqlStore::connect(&d, Arc::new(moved))
        .await
        .expect("connect moved");
    let opts = fhir_mysql_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let err = store.upgrade_with("moved-sum", opts).await;
    let err = err.expect_err("the column is not empty").to_string();
    assert!(
        err.contains("left data behind in patient.multiple_birth_boolean"),
        "{err}"
    );

    // Its column still being there is what lets this statement succeed.
    store
        .exec_raw("ALTER TABLE `fhir_mysql_up_left`.`patient` ALTER COLUMN `multiple_birth_boolean` SET DEFAULT NULL")
        .await
        .expect("the column was kept");
    store.upgrade_with("moved-sum", opts).await.expect("rerun");
    for doc in [&twin, &single] {
        let id = doc["id"].as_str().expect("id");
        let got = store.get("Patient", id).await.expect("get").expect("kept");
        assert_eq!(&got, doc);
    }
    store.drop_schema().await.expect("drop");
}

/// Rerunning a completed re-shred carries nothing: the sources are empty and
/// the map already matches.
#[tokio::test]
async fn a_second_reshred_upgrade_carries_nothing() {
    let full = sampled("fhir_mysql_up_reshred2", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": false}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let moved = Arc::new(with_multiple_birth_moved(&full));
    let opts = fhir_mysql_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let store = MySqlStore::connect(&d, Arc::clone(&moved))
        .await
        .expect("connect moved");
    let first = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("first upgrade");
    assert_eq!(first.reshredded, 1);

    let store = MySqlStore::connect(&d, moved).await.expect("reconnect");
    let second = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("second upgrade");
    assert_eq!(second.reshredded, 0, "nothing left to carry");
    assert_eq!(second.additive, 0, "and nothing left to add");
}

/// A live schema for `want`, holding one patient with `multipleBirthBoolean`.
async fn installed(schema: &str, want: &[&str]) -> Option<(RelMap, MySqlStore)> {
    let map = sampled(schema, want);
    let store = MySqlStore::connect(&dsn()?, Arc::new(map.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "multipleBirthBoolean": true}),
            &fhir_mysql_store::Audit::default(),
        )
        .await
        .expect("seed");
    Some((map, store))
}

async fn reconnect(map: RelMap) -> MySqlStore {
    MySqlStore::connect(&dsn().expect("dsn"), Arc::new(map))
        .await
        .expect("reconnect")
}

async fn assert_still_readable(old: RelMap) {
    let got = reconnect(old)
        .await
        .get("Patient", "keep")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(got["multipleBirthBoolean"], true);
}

/// Dropping a resource type needs the flag, and refusing drops nothing.
#[tokio::test]
async fn dropping_a_resource_type_is_refused_without_the_flag() {
    let Some((full, store)) = installed("fhir_mysql_up_keept", &["Patient", "Basic"]).await else {
        return;
    };
    let before = store.table_count().await.expect("count");
    let mut reduced = full;
    reduced.resources.remove("Basic");
    let store = reconnect(reduced).await;
    let msg = store
        .upgrade("new-sum", false)
        .await
        .expect_err("refused without the flag")
        .to_string();
    assert!(
        msg.contains("destructive") && msg.contains("DROP TABLE"),
        "{msg}"
    );
    assert_eq!(store.table_count().await.expect("count"), before);
    store.drop_schema().await.expect("drop");
}

/// With the flag, a resource type that left the map has its tables dropped and
/// the others keep their data.
///
/// Child tables must be dropped before the base table they reference, or the
/// server refuses (error 3730) with the schema already half upgraded.
#[tokio::test]
async fn an_acknowledged_destructive_upgrade_drops_what_left_the_map() {
    let Some((full, store)) = installed("fhir_mysql_up_dropt", &["Patient", "Basic"]).await else {
        return;
    };
    let before = store.table_count().await.expect("count");
    let mut reduced = full.clone();
    let gone = reduced.resources.remove("Basic").expect("Basic");
    let store = reconnect(reduced.clone()).await;

    let report = store.upgrade("new-sum", true).await.expect("upgrade");
    assert_eq!(report.additive, 0);
    assert!(report.destructive > 0);
    let tables = store.table_count().await.expect("count");
    let dropped = before - tables;
    assert!(
        dropped > 0 && dropped <= gone.tables.len(),
        "{dropped} of {}",
        gone.tables.len()
    );
    assert_eq!(
        store.installed_checksum().await.expect("sum").as_deref(),
        Some("new-sum")
    );
    assert_still_readable(reduced).await;
    store.drop_schema().await.expect("drop");
}

/// M14.35: a statement that fails part-way is reported as leaving a partial
/// schema, and the install is not recorded as upgraded.
#[tokio::test]
async fn a_failed_upgrade_reports_a_partial_schema_and_keeps_the_old_checksum() {
    let Some((full, store)) = installed("fhir_mysql_up_fail", &["Patient"]).await else {
        return;
    };
    // Something is already sitting where the upgrade wants to create a table.
    store
        .exec_raw("CREATE TABLE `fhir_mysql_up_fail`.`basic` (`x` INT)")
        .await
        .expect("squat");
    let mut wider = sampled("fhir_mysql_up_fail", &["Patient", "Basic"]);
    wider.schema.clone_from(&full.schema);
    let store = reconnect(wider).await;
    let msg = store
        .upgrade("new-sum", false)
        .await
        .expect_err("the table already exists")
        .to_string();
    assert!(
        msg.contains("M14.35") && msg.contains("already been applied"),
        "{msg}"
    );
    assert!(msg.contains("statement was:"), "{msg}");
    assert_eq!(
        store.installed_checksum().await.expect("sum").as_deref(),
        Some("old-sum")
    );
    assert_still_readable(full).await;
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_damaged_stored_map_asset_is_named_not_guessed_around() {
    let Some((_, store)) = installed("fhir_mysql_up_badasset", &["Patient"]).await else {
        return;
    };
    for (stored, says) in [("zz", "bad hex asset"), ("00ff", "asset unreadable")] {
        store
            .exec_raw(&format!(
                "UPDATE `fhir_mysql_up_badasset`.`fhir_mysql_meta` \
                 SET `value` = '{stored}' WHERE `key` = 'map_asset'"
            ))
            .await
            .expect("damage");
        let msg = store
            .upgrade("new-sum", true)
            .await
            .expect_err(stored)
            .to_string();
        assert!(msg.contains(says), "{stored}: {msg}");
    }
    store.drop_schema().await.expect("drop");
}

/// M14.38: a re-shred that cannot write the new shape rolls that resource
/// back and drops nothing.
#[tokio::test]
async fn a_failed_reshred_leaves_the_resource_where_it_was() {
    let Some((full, _)) = installed("fhir_mysql_up_rsfail", &["Patient"]).await else {
        return;
    };
    // A new map that cannot shred the stored resource at all. The failure
    // comes after the old base row was deleted inside the transaction.
    let mut broken = with_multiple_birth_moved(&full);
    let rm = broken.resources.get_mut("Patient").expect("Patient");
    for node in &mut rm.nodes {
        for e in &mut node.elems {
            if e.json == "multipleBirth" {
                // No longer a choice, so `multipleBirthBoolean` is unknown.
                e.table = None;
                e.kind = fhir_mysql_map::model::ElemKind::Spill;
            }
        }
    }
    let store = reconnect(broken).await;
    let result = store
        .upgrade_with(
            "new-sum",
            fhir_mysql_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await;
    assert!(
        matches!(result, Err(fhir_mysql_store::StoreError::Shred(_))),
        "{result:?}"
    );
    assert_eq!(
        store.installed_checksum().await.expect("sum").as_deref(),
        Some("old-sum")
    );
    assert_still_readable(full).await;
    store.drop_schema().await.expect("drop");
}

/// A re-shred reads and rewrites by base table, so a renamed base table is
/// refused before any row is touched.
#[tokio::test]
async fn a_reshred_refuses_a_renamed_base_table() {
    let Some((full, _)) = installed("fhir_mysql_up_rename", &["Patient"]).await else {
        return;
    };
    let mut renamed = with_multiple_birth_moved(&full);
    renamed
        .resources
        .get_mut("Patient")
        .expect("Patient")
        .tables[0]
        .name = "patient_v2".into();
    let store = reconnect(renamed).await;
    let msg = store
        .upgrade_with(
            "new-sum",
            fhir_mysql_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect_err("renamed base table")
        .to_string();
    assert!(msg.contains("base table renamed"), "{msg}");
    assert_still_readable(full).await;
    store.drop_schema().await.expect("drop");
}

/// O10.4d: the re-shred must lock a resource before reading it. Read first, and a
/// write that lands in between is overwritten with the older content under the
/// newer version, which the byte-identical check cannot see.
///
/// A second connection locks the last resource while the re-shred works through
/// the earlier ones, changes it, holds the lock, then commits.
#[tokio::test]
async fn a_reshred_reads_a_resource_only_after_locking_it() {
    use mysql_async::prelude::Queryable;
    let full = sampled("fhir_mysql_up_rslock", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for id in (0..40)
        .map(|i| format!("a{i:02}"))
        .chain(["zz".to_string()])
    {
        store
            .put(
                &json!({"resourceType": "Patient", "id": id, "multipleBirthBoolean": true}),
                &fhir_mysql_store::Audit::default(),
            )
            .await
            .expect("seed");
    }

    let moved = Arc::new(with_multiple_birth_moved(&full));
    let store = MySqlStore::connect(&d, moved.clone())
        .await
        .expect("connect moved");
    let probe = MySqlStore::connect(&d, moved).await.expect("connect probe");
    let upgrade = tokio::spawn(async move {
        store
            .upgrade_with(
                "moved-sum",
                fhir_mysql_store::UpgradeOpts {
                    allow_destructive: true,
                    reshred_moved: true,
                },
            )
            .await
    });
    // The first resource carried means every statement before the re-shred loop
    // has run.
    while !probe
        .get("Patient", "a00")
        .await
        .is_ok_and(|got| got.is_some_and(|p| p["multipleBirthBoolean"] == true))
    {
        assert!(
            !upgrade.is_finished(),
            "the upgrade ended before the writer acted"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let pool = mysql_async::Pool::new(d.as_str());
    let mut writer = pool.get_conn().await.expect("writer");
    writer.query_drop("BEGIN").await.expect("begin");
    writer
        .query_drop(
            "UPDATE `fhir_mysql_up_rslock`.`patient` SET `multiple_birth_boolean` = 0 \
             WHERE `id` = 'zz'",
        )
        .await
        .expect("write");
    assert_eq!(writer.affected_rows(), 1, "the writer came too late");
    // Hold the lock until the re-shred has carried the resource before this one,
    // and long enough after that for it to reach this one.
    while !probe
        .get("Patient", "a39")
        .await
        .is_ok_and(|got| got.is_some_and(|p| p["multipleBirthBoolean"] == true))
    {
        assert!(
            !upgrade.is_finished(),
            "the upgrade ended before the writer committed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    writer.query_drop("COMMIT").await.expect("commit");

    let report = upgrade.await.expect("join").expect("upgrade");
    assert_eq!(report.reshredded, 41);
    let got = probe.get("Patient", "zz").await.expect("get").expect("zz");
    assert_eq!(
        got["multipleBirthBoolean"], false,
        "the re-shred wrote back what it had read before the write"
    );
}

/// O10.4e: only a resource holding data in a moved column is rewritten.
#[tokio::test]
async fn a_reshred_leaves_alone_a_resource_with_nothing_to_move() {
    let full = sampled("fhir_mysql_up_rsidle", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for doc in [
        json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true}),
        json!({"resourceType": "Patient", "id": "nb", "name": [{"family": "Quiet"}]}),
    ] {
        store
            .put(&doc, &fhir_mysql_store::Audit::default())
            .await
            .expect("seed");
    }
    let store = MySqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    let report = store
        .upgrade_with(
            "moved-sum",
            fhir_mysql_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect("upgrade");
    assert_eq!(report.reshredded, 1);
    for id in ["mb", "nb"] {
        assert!(
            store.get("Patient", id).await.expect("get").is_some(),
            "{id}"
        );
    }
}

/// O10.4e: a resource saved in the new shape while the re-shred runs has nothing
/// in the old location. Reading it with the old map and rewriting it would drop
/// the relocated element (F-145).
#[tokio::test]
async fn a_write_during_a_reshred_is_not_undone() {
    let full = sampled("fhir_mysql_up_rsrace", &["Patient"]);
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MySqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for id in (0..40)
        .map(|i| format!("a{i:02}"))
        .chain(["zz".to_string()])
    {
        let doc = json!({"resourceType": "Patient", "id": id, "multipleBirthBoolean": true});
        store
            .put(&doc, &fhir_mysql_store::Audit::default())
            .await
            .expect("seed");
    }
    let moved = Arc::new(with_multiple_birth_moved(&full));
    let store = MySqlStore::connect(&d, moved.clone())
        .await
        .expect("connect moved");
    let probe = MySqlStore::connect(&d, moved).await.expect("connect probe");
    let upgrade = tokio::spawn(async move {
        store
            .upgrade_with(
                "moved-sum",
                fhir_mysql_store::UpgradeOpts {
                    allow_destructive: true,
                    reshred_moved: true,
                },
            )
            .await
    });
    // The first resource carried means every statement before the re-shred loop
    // has run.
    while !probe
        .get("Patient", "a00")
        .await
        .is_ok_and(|got| got.is_some_and(|p| p["multipleBirthBoolean"] == true))
    {
        assert!(
            !upgrade.is_finished(),
            "the upgrade ended before the writer acted"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    let newer = json!({"resourceType": "Patient", "id": "zz", "multipleBirthBoolean": false});
    probe
        .put(&newer, &fhir_mysql_store::Audit::default())
        .await
        .expect("write");

    let report = upgrade.await.expect("join").expect("upgrade");
    // 41 would mean the write came after the upgrade had passed, or was rewritten.
    assert_eq!(report.reshredded, 40);
    let got = probe.get("Patient", "zz").await.expect("get").expect("zz");
    assert_eq!(got["multipleBirthBoolean"], false, "the write was undone");
}

#[tokio::test]
async fn insurance_plan_upgrade_indexes_existing_aliases() {
    let Some(dsn) = dsn() else { return };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mysql-map/assets/fhir-mysql-relmap-r4.json.gz");
    let mut full = RelMap::from_gz_bytes(&std::fs::read(path).expect("R4 asset")).expect("R4 map");
    full.resources.retain(|name, _| name == "InsurancePlan");
    full.schema = "fhir_mysql_up_plan".into();
    let mut old = full.clone();
    let plan = old.resources.get_mut("InsurancePlan").expect("plan");
    plan.search.retain(|p| p.code != "name");
    let aliases = plan
        .tables
        .iter_mut()
        .find(|t| t.path == "InsurancePlan.alias")
        .expect("aliases");
    aliases.cols.retain(|c| c.name == "value");
    aliases.norm_cols.clear();

    let store = MySqlStore::connect(&dsn, Arc::new(old))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("install");
    let doc = json!({"resourceType":"InsurancePlan","id":"plan","status":"active",
        "name":"Étoile", "alias":["Lune", "Océan Bleu", "Océan Bleu "]});
    store
        .put(&doc, &fhir_mysql_store::Audit::default())
        .await
        .expect("write");
    drop(store);

    let store = MySqlStore::connect(&dsn, Arc::new(full))
        .await
        .expect("connect");
    let report = store.upgrade("new", false).await.expect("upgrade");
    assert_eq!(report.destructive, 0);
    let got = store
        .get_versioned("InsurancePlan", "plan")
        .await
        .expect("read")
        .expect("plan");
    assert_eq!(got.resource, doc);
    assert_eq!(got.version_id, 1);
    for (key, value) in [
        ("name", "etoile"),
        ("name", "ocean"),
        ("name:contains", "bleu"),
        ("name:exact", "Océan Bleu"),
        ("name:exact", "Océan Bleu "),
        ("name:exact", "Lune"),
    ] {
        let ids = store
            .search("InsurancePlan", &[(key.into(), value.into())], 10, 0)
            .await
            .expect("search");
        assert_eq!(ids, ["plan"], "{key}={value:?}");
    }
    assert!(
        store
            .search(
                "InsurancePlan",
                &[("name:exact".into(), "lune".into())],
                10,
                0
            )
            .await
            .expect("exact")
            .is_empty()
    );
    assert_eq!(report.folded, 3);
    assert_eq!(store.upgrade("new", false).await.expect("rerun").folded, 0);
    store.drop_schema().await.expect("drop");
}
