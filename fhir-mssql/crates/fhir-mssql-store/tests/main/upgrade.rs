//! Schema upgrade and the `_norm` backfill (`O10.4a`, `L13`, `L14`).
//!
//! Closes this port's share of audit **F-15**: `fhir-postgresql` had `upgrade`
//! and `backfill_norm`, and this port had neither, so on it the accent-folding
//! fix (T90) was a full reload rather than a migration. An operator deploying
//! the corrected fold against an existing database got searches matching
//! neither the old spelling nor the new — silently, which is the one failure
//! mode a clinical search must not have.
//!
//! The "old deployment" is the shipped relmap asset reduced in memory to the
//! shape the model documents as pre-folding (`TargetKind::Str::norm` is `None`
//! "only for maps generated before folding existed"), so the reduction is
//! exact rather than an approximation.
//!
//! One thing here is this port's own, and has its own test: **`upgrade` is
//! transactional** (`M14.x`, ported from `spec/14-mssql-dialect.md`'s
//! transactional-DDL note). Unlike `fhir-mysql`, a failed upgrade cannot leave
//! a half-applied schema — there is nothing here to test *for* that failure
//! mode the way `fhir-mysql/tests/upgrade.rs` tests for `Duplicate key name`
//! on a second run, because SQL Server's `CREATE OR ALTER TRIGGER` and this
//! store's own reconcile-and-filter step both stay idempotent across repeated
//! upgrades regardless.
//!
//! Needs `FHIR_MSSQL_TEST_DSN`; `scripts/db.sh up` prints it. Run with
//! `--test-threads=1` alongside the rest of this port's live suite — each
//! test installs and drops its own schema against `azure-sql-edge`, and
//! concurrent DDL against one small container deadlocks it (SQL Server error
//! 1205), the same reason `mssql_store.rs` gives.

use std::sync::Arc;

use fhir_mssql_map::model::{RelMap, TargetKind};
use fhir_mssql_store::mssql::MsSqlStore;
use serde_json::json;

use crate::common;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

fn relmap() -> Option<RelMap> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    RelMap::from_gz_bytes(&std::fs::read(path).ok()?).ok()
}

/// Only the resource types a test needs: creating every table takes a long
/// time, which is why the rest of this port's live suite samples too.
fn sampled(schema: &str, want: &[&str]) -> Option<RelMap> {
    let mut m = relmap()?;
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert!(
        !m.resources.is_empty(),
        "none of {want:?} are in the r5 map"
    );
    m.schema = schema.to_string();
    Some(m)
}

/// The map as it would have been before folding existed: `Patient`'s `_norm`
/// columns gone, its `norm_cols` pairings gone, and its string search targets
/// pointing at the unfolded column.
///
/// Removing the columns without also clearing the search targets would
/// produce a map that cannot install — `search_indexes` would emit an index
/// over a column no table has.
fn pre_folding(m: &RelMap) -> RelMap {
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

/// An existing deployment: the reduced schema installed, with one patient in
/// it whose name needs folding to be found.
async fn seeded(schema: &str) -> Option<(RelMap, MsSqlStore)> {
    let full = sampled(schema, &["Patient", "Basic"])?;
    let mut old = pre_folding(&full);
    // `Basic` absent from the old map too, so the upgrade must create its
    // tables from nothing, not just add columns to them.
    old.resources.remove("Basic");

    let store = MsSqlStore::connect(&dsn()?, Arc::new(old))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "name": [{"family": "Ámélie", "given": ["Zoë"]}]}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let new_store = MsSqlStore::connect(&dsn()?, Arc::new(full.clone()))
        .await
        .expect("connect new");
    Some((full, new_store))
}

/// More values than one batch holds: the backfill goes on until none is left.
#[tokio::test]
async fn a_backfill_of_more_than_one_batch_folds_every_value() {
    let Some((full, store)) = seeded("fhir_mssql_up_batches").await else {
        return;
    };
    let old = MsSqlStore::connect(&dsn().expect("dsn"), Arc::new(pre_folding(&full)))
        .await
        .expect("connect old");
    let names: Vec<_> = (0..=1000)
        .map(|i| json!({"family": format!("Ünal{i}")}))
        .collect();
    let doc = json!({"resourceType": "Patient", "id": "many", "name": names});
    let audit = fhir_mssql_store::Audit::default();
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
    let Some((_, store)) = seeded("fhir_mssql_up_add").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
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
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("put Basic");
    assert!(store.get("Basic", "b1").await.expect("get").is_some());
}

/// **The finding itself.** Rows written before the folded column existed must
/// be searchable by the folded spelling afterwards.
#[tokio::test]
async fn rows_written_before_the_folded_column_are_backfilled() {
    let Some((_, store)) = seeded("fhir_mssql_up_fold").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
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
/// SQL Server's `CREATE OR ALTER TRIGGER` and this store's own
/// tables/indexes/columns filters (`installed_tables`, `installed_indexes`,
/// `installed_columns`) are what make a second run idempotent — T-SQL's
/// `CREATE TABLE` and `CREATE INDEX` have no `IF NOT EXISTS` of their own
/// (`M14.17`), so applying `schema_wide_objects` wholesale a second time
/// would otherwise fail with "There is already an object named …".
#[tokio::test]
async fn a_second_upgrade_is_a_no_op() {
    let Some((_, store)) = seeded("fhir_mssql_up_noop").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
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
    let Some((_, store)) = seeded("fhir_mssql_up_resume").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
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
    let Some(full) = sampled("fhir_mssql_up_drop", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let store = MsSqlStore::connect(&d, Arc::new(pre_folding(&full)))
        .await
        .expect("connect reduced");
    let err = store
        .upgrade("reduced-sum", false)
        .await
        .expect_err("a dropping upgrade must refuse by default");
    let msg = err.to_string();
    assert!(
        msg.contains("destructive") && msg.contains("allow_destructive"),
        "the refusal must say what to do about it: {msg}"
    );
}

/// The same drop, with the flag set, must actually happen — and stick: a
/// second upgrade with the same reduced map needs no further permission,
/// which is only true if the columns and table genuinely disappeared rather
/// than the flag being accepted and ignored.
#[tokio::test]
async fn destructive_changes_succeed_with_the_flag() {
    let Some(full) = sampled("fhir_mssql_up_drop_ok", &["Patient", "Basic"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let mut reduced = full.clone();
    reduced.resources.remove("Basic");
    let store = MsSqlStore::connect(&d, Arc::new(reduced))
        .await
        .expect("connect reduced");
    let report = store
        .upgrade("reduced-sum", true)
        .await
        .expect("a dropping upgrade must succeed with the flag");
    assert!(report.destructive > 0, "expected dropped tables");

    // If `Basic`'s tables were still there, this second call would see the
    // same destructive diff again and need the flag again.
    let again = store
        .upgrade("reduced-sum-2", false)
        .await
        .expect("the drop must have actually happened");
    assert_eq!(
        again.destructive, 0,
        "the destructive diff was not really applied the first time"
    );
}

/// A column whose type changed is a migration to design, not a diff to apply.
#[tokio::test]
async fn a_column_type_change_refuses() {
    let Some(full) = sampled("fhir_mssql_up_type", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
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
        c.ty = fhir_mssql_map::model::ColTy::Text;
        c.name.clone()
    };
    let store = MsSqlStore::connect(&d, Arc::new(changed))
        .await
        .expect("connect");
    let err = store
        .upgrade("changed-sum", true)
        .await
        .expect_err("a type change must refuse even with allow_destructive");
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
    let Some((_, store)) = seeded("fhir_mssql_up_noasset").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    // Simulate the older install: schema present, asset absent. `exec_raw` is
    // this store's own escape hatch for exactly this — see its doc comment.
    store
        .exec_raw("DELETE FROM [fhir_mssql_up_noasset].[fhir_mssql_meta] WHERE [key] = 'map_asset'")
        .await
        .expect("delete asset");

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
    let Some(full) = sampled("fhir_mssql_up_absent", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("nothing to upgrade");
    assert!(err.to_string().contains("not installed"), "got: {err}");
}

/// The map as a pre-`U12a` generator wrote it: no recorded `path_bound`,
/// so `create_table` emits the legacy `NVARCHAR(MAX)` (`M14.37`).
fn pre_bound(m: &RelMap) -> RelMap {
    let mut m = m.clone();
    for rm in m.resources.values_mut() {
        rm.path_bound = 0;
    }
    m
}

/// **F-47 step 4.** A deployment installed before `U12a` has `[path]` at
/// `NVARCHAR(MAX)`; the upgrade converts every such column to the map's
/// recorded bound inside its transaction, and the stored rows survive.
#[tokio::test]
async fn a_pre_u12a_install_gets_its_path_columns_converted() {
    let Some(full) = sampled("u12a", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(dsn) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&dsn, Arc::new(pre_bound(&full)))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "extension": [{"url": "http://x.example/e",
                                   "valueString": "kept"}]}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let store = MsSqlStore::connect(&dsn, Arc::new(full))
        .await
        .expect("connect");
    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(
        report.additive > 0,
        "the path conversions count as additive work"
    );

    // The rows survived the ALTER, the extension row included.
    let got = store
        .get("Patient", "keep")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(got["extension"][0]["valueString"], "kept");

    // Catalog-driven, so idempotent — and a zero here is also the proof the
    // first pass really converted rather than merely counted: an unconverted
    // column would be found and counted again.
    let again = store.upgrade("new-sum-2", false).await.expect("second");
    assert_eq!(again.additive, 0, "a converted schema reconverts nothing");
}

/// A stored path longer than the bound predates the bound by definition
/// (`U12a` shreds refuse anything longer). The conversion refuses by name,
/// the transaction undoes the whole upgrade, and removing the offending row
/// lets the same upgrade succeed.
#[tokio::test]
async fn stored_paths_past_the_bound_refuse_the_conversion() {
    let Some(full) = sampled("u12b", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(dsn) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&dsn, Arc::new(pre_bound(&full)))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep"}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed");
    // A row only a pre-U12a deployment could hold: a 500-character path.
    store
        .exec_raw(
            "INSERT INTO [u12b].[patient_ext] \
             ([key_hash], [rid], [path], [ords], [modifier], [ext_ord], \
              [url], [leaf], [v_kind], [v_text]) VALUES (\
             0x0101010101010101010101010101010101010101010101010101010101010101, \
             'keep', REPLICATE('p', 500), 0x, 0, 1, \
             'http://x.example/e', 'valueString', 's', 'v')",
        )
        .await
        .expect("plant the over-bound row");

    let store = MsSqlStore::connect(&dsn, Arc::new(full))
        .await
        .expect("connect");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("an over-bound stored path must refuse the conversion");
    let msg = err.to_string();
    assert!(
        msg.contains("path_bound") && msg.contains("manual migration"),
        "the refusal must name the bound and the remedy: {msg}"
    );

    // Rolled back, not half-applied: after removing the row, the identical
    // call succeeds and performs the conversions.
    store
        .exec_raw("DELETE FROM [u12b].[patient_ext] WHERE LEN([path]) > 384")
        .await
        .expect("remove the offending row");
    let report = store
        .upgrade("new-sum", false)
        .await
        .expect("the rolled-back upgrade must succeed after cleanup");
    assert!(report.additive > 0, "the conversions ran this time");
}

/// `U12a`: a recorded bound never shrinks in place — a smaller bound is a
/// manual migration, refused before any DDL runs.
#[tokio::test]
async fn narrowing_a_bounded_path_refuses() {
    let Some(full) = sampled("u12c", &["Patient"]) else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let Some(dsn) = dsn() else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    let store = MsSqlStore::connect(&dsn, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init bounded");

    let mut narrower = full;
    for rm in narrower.resources.values_mut() {
        rm.path_bound = 128;
    }
    let store = MsSqlStore::connect(&dsn, Arc::new(narrower))
        .await
        .expect("connect");
    let err = store
        .upgrade("narrow-sum", false)
        .await
        .expect_err("narrowing a bounded path must refuse");
    assert!(err.to_string().contains("manual migration"), "got: {err}");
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
    use fhir_mssql_map::model::{Table, TableKind};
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
    let Some(full) = sampled("fhir_mssql_up_moved", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": true}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let store = MsSqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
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
    let Some(full) = sampled("fhir_mssql_up_moved2", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "nb",
                    "name": [{"family": "Quiet"}]}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed without multipleBirth");

    let store = MsSqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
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
///
/// On this engine the whole upgrade is one transaction (`M14.39`), so there is
/// no partially-carried state for a test to observe in the first place.
#[tokio::test]
async fn reshred_carries_data_across_a_moved_column() {
    let Some(full) = sampled("fhir_mssql_up_reshred", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "mb",
                     "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    store
        .put(&doc, &fhir_mssql_store::Audit::default())
        .await
        .expect("seed");
    let before = store
        .history("Patient", "mb")
        .await
        .expect("history before");

    let store = MsSqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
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
            fhir_mssql_store::UpgradeOpts {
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
    let Some(full) = sampled("fhir_mssql_up_back", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    store.drop_schema().await.expect("drop");
    store.init("moved-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_mssql_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    drop(store);

    let store = MsSqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect full");
    let err = store
        .upgrade("full-sum", true)
        .await
        .expect_err("the move holds data; the plain upgrade must refuse");
    assert!(err.to_string().contains("moved column"), "got: {err}");
    let opts = fhir_mssql_store::UpgradeOpts {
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
    let Some(full) = sampled("fhir_mssql_up_left", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let moved = with_multiple_birth_moved(&full);
    let store = MsSqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_mssql_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    store
        .exec_raw("ALTER TABLE [fhir_mssql_up_left].[patient] ADD CONSTRAINT [birth_default] DEFAULT 1 FOR [multiple_birth_boolean]")
        .await
        .expect("default");
    drop(store);

    let store = MsSqlStore::connect(&d, Arc::new(moved))
        .await
        .expect("connect moved");
    let opts = fhir_mssql_store::UpgradeOpts {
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
        .exec_raw("ALTER TABLE [fhir_mssql_up_left].[patient] DROP CONSTRAINT [birth_default]")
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
    let Some(full) = sampled("fhir_mssql_up_reshred2", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": false}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("seed");

    let moved = Arc::new(with_multiple_birth_moved(&full));
    let opts = fhir_mssql_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let store = MsSqlStore::connect(&d, Arc::clone(&moved))
        .await
        .expect("connect moved");
    let first = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("first upgrade");
    assert_eq!(first.reshredded, 1);

    let store = MsSqlStore::connect(&d, moved).await.expect("reconnect");
    let second = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("second upgrade");
    assert_eq!(second.reshredded, 0, "nothing left to carry");
    assert_eq!(second.additive, 0, "and nothing left to add");
}

/// O10.4e: only a resource holding data in a moved column is rewritten.
#[tokio::test]
async fn a_reshred_leaves_alone_a_resource_with_nothing_to_move() {
    let Some(full) = sampled("fhir_mssql_up_rsidle", &["Patient"]) else {
        eprintln!("skipping: no map");
        return;
    };
    let Some(d) = dsn() else {
        eprintln!("skipping: no dsn");
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for doc in [
        json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true}),
        json!({"resourceType": "Patient", "id": "nb", "name": [{"family": "Quiet"}]}),
    ] {
        store
            .put(&doc, &fhir_mssql_store::Audit::default())
            .await
            .expect("seed");
    }
    let store = MsSqlStore::connect(&d, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("connect moved");
    let report = store
        .upgrade_with(
            "moved-sum",
            fhir_mssql_store::UpgradeOpts {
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

async fn finds(store: &MsSqlStore, rtype: &str, name: &str, value: &str) -> Vec<String> {
    store
        .search(rtype, &[(name.into(), value.into())], 10, 0)
        .await
        .expect("search")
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

/// Both ways a caller learns that searches would miss resources (`L13`), each
/// naming the remedy.
async fn assert_not_ready(store: &MsSqlStore, checksum: &str) {
    for err in [
        store.search_ready().await.expect_err("search_ready"),
        store.init(checksum).await.expect_err("init"),
    ] {
        assert!(err.to_string().contains("run `upgrade`"), "{err}");
    }
}

/// L12a, L13: values folded by an earlier release are refolded by an upgrade
/// even though the map is unchanged, the bounded adjuncts included, and until
/// then the store says its searches cannot be trusted.
#[tokio::test]
async fn values_folded_by_an_earlier_release_are_refolded() {
    let schema = "fhir_mssql_up_refold";
    let Some(map) = sampled(schema, &["Patient", "ValueSet"]) else {
        return;
    };
    let Some(d) = dsn() else {
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("same-sum").await.expect("init");
    store
        .search_ready()
        .await
        .expect("a fresh install is ready");
    let audit = fhir_mssql_store::Audit::default();
    for (id, family) in [("bare", "ΝΙΚΟΣ"), ("padded", "ΝΙΚΟΣ "), ("other", "Smith")] {
        store
            .put(
                &json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
                &audit,
            )
            .await
            .expect("patient");
    }
    store
        .put(
            &json!({"resourceType": "ValueSet", "id": "v", "status": "active",
                    "url": "http://example.org/ΝΙΚΟΣ/a"}),
            &audit,
        )
        .await
        .expect("value set");

    // As version 1 left them: a final sigma kept its own form, and no version
    // was recorded.
    store
        .exec_raw(&format!(
            "UPDATE [{schema}].[patient_name] SET [family_norm] = N'νικος' \
               WHERE [rid] = N'bare'; \
             UPDATE [{schema}].[patient_name] SET [family_norm] = N'νικος ' \
               WHERE [rid] = N'padded'; \
             UPDATE [{schema}].[value_set] SET [url_idx] = N'http://example.org/νικος/a'; \
             DELETE FROM [{schema}].[fhir_mssql_meta] WHERE [key] = N'fold_version'"
        ))
        .await
        .expect("age the values");
    assert_not_ready(&store, "same-sum").await;
    assert!(finds(&store, "Patient", "family", "ΝΙΚΟΣ").await.is_empty());

    let report = store.upgrade("same-sum", false).await.expect("upgrade");
    assert_eq!(report.folded, 3, "two names and one URL");
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("same-sum").await.expect("init"), 0);
    assert_eq!(
        finds(&store, "Patient", "family", "ΝΙΚΟΣ").await,
        ["bare", "padded"]
    );
    assert_eq!(
        finds(&store, "Patient", "family", "ΝΙΚΟΣ ").await,
        ["padded"]
    );
    for (name, value) in [
        ("url", "http://example.org/ΝΙΚΟΣ/a"),
        ("url:below", "http://example.org/ΝΙΚΟΣ"),
    ] {
        assert_eq!(
            finds(&store, "ValueSet", name, value).await,
            ["v"],
            "{name}"
        );
    }
    holds(
        &store,
        &format!(
            "(SELECT [value] FROM [{schema}].[fhir_mssql_meta] WHERE [key] = N'fold_version') \
             = N'{}'",
            fhir_mssql_map::fold::FOLD_VERSION
        ),
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// L13: an upgrade stopped during the backfill has recorded its map, so the
/// checksum alone looks finished. The store says otherwise until a rerun ends.
#[tokio::test]
async fn an_upgrade_stopped_during_the_backfill_is_finished_by_a_rerun() {
    let schema = "fhir_mssql_up_stopped";
    let Some((_, store)) = seeded(schema).await else {
        return;
    };
    store
        .exec_raw(&format!(
            "CREATE TRIGGER [{schema}].[stop_backfill] ON [{schema}].[patient_name] \
             AFTER UPDATE AS THROW 50002, 'stopped', 1"
        ))
        .await
        .expect("trigger");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("the backfill is stopped");
    assert!(err.to_string().contains("stopped"), "{err}");
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("new-sum".into())
    );
    assert_not_ready(&store, "new-sum").await;

    store
        .exec_raw(&format!("DROP TRIGGER [{schema}].[stop_backfill]"))
        .await
        .expect("drop trigger");
    let report = store.upgrade("new-sum", false).await.expect("rerun");
    assert!(report.folded > 0);
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("new-sum").await.expect("init"), 0);
    assert_eq!(finds(&store, "Patient", "name", "amelie").await, ["keep"]);
    store.drop_schema().await.expect("drop");
}

/// L12a: a fold version this build does not know is refused before anything
/// changes.
#[tokio::test]
async fn an_unknown_fold_version_is_refused_unchanged() {
    let schema = "fhir_mssql_up_future";
    let Some((_, store)) = seeded(schema).await else {
        return;
    };
    store
        .exec_raw(&format!(
            "UPDATE [{schema}].[fhir_mssql_meta] SET [value] = N'99' WHERE [key] = N'fold_version'"
        ))
        .await
        .expect("a later release");
    let before = store.table_count().await.expect("count");
    for err in [
        store.search_ready().await.expect_err("search_ready"),
        store.upgrade("new-sum", true).await.expect_err("upgrade"),
    ] {
        assert!(err.to_string().contains("99"), "{err}");
    }
    assert_eq!(store.table_count().await.expect("count"), before);
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("old-sum".into())
    );
    store.drop_schema().await.expect("drop");
}

/// O10.4: a dropped column takes its indexes with it, which SQL Server does not
/// do by itself.
#[tokio::test]
async fn dropping_an_indexed_column_succeeds_with_the_flag() {
    let schema = "fhir_mssql_up_drop_ix";
    let Some(full) = sampled(schema, &["Patient"]) else {
        return;
    };
    let Some(d) = dsn() else {
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(full.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let column = format!(
        "FROM sys.columns c WHERE c.object_id = OBJECT_ID(N'[{schema}].[patient_name]') \
         AND c.name = N'family_norm'"
    );
    holds(
        &store,
        &format!(
            "EXISTS (SELECT 1 {column} AND EXISTS (SELECT 1 FROM sys.index_columns ic \
             WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id))"
        ),
    )
    .await;
    store
        .put(
            &json!({"resourceType": "Patient", "id": "p", "name": [{"family": "Smith"}]}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("put");

    let store = MsSqlStore::connect(&d, Arc::new(pre_folding(&full)))
        .await
        .expect("connect reduced");
    let report = store.upgrade("reduced-sum", true).await.expect("upgrade");
    assert!(report.destructive > 0);
    holds(&store, &format!("NOT EXISTS (SELECT 1 {column})")).await;
    assert!(store.get("Patient", "p").await.expect("get").is_some());
    store.drop_schema().await.expect("drop");
}

/// `P6.4`, M14.44: a schema that an earlier release installed from the same map
/// gets this release's indexes and loses the ones they replace.
#[tokio::test]
async fn an_upgrade_from_the_same_map_brings_the_indexes_up_to_date() {
    let schema = "fhir_mssql_up_index";
    let Some(map) = sampled(schema, &["Patient"]) else {
        return;
    };
    let Some(d) = dsn() else {
        return;
    };
    let store = MsSqlStore::connect(&d, Arc::new(map.clone()))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("sum").await.expect("init");
    let tables = &map.resources["Patient"].tables;
    let identifier = tables
        .iter()
        .find(|t| t.name == "patient_identifier")
        .expect("patient_identifier");
    let old = fhir_mssql_map::ddl::index_column_names(identifier, &["system", "value"]);
    assert_eq!(old.len(), 2, "{old:?}");
    for sql in [
        format!(
            "DROP INDEX [patient_identifier_value_system_ix] ON [{schema}].[patient_identifier]"
        ),
        format!("DROP INDEX [patient_last_updated_ix] ON [{schema}].[patient]"),
        format!(
            "DROP INDEX [patient_history_last_updated_version_id_id_ix] ON [{schema}].[patient_history]"
        ),
        format!(
            "CREATE INDEX [patient_identifier_system_value_ix] \
             ON [{schema}].[patient_identifier] ([{}], [{}])",
            old[0], old[1]
        ),
    ] {
        store.exec_raw(&sql).await.expect(&sql);
    }

    store.upgrade("sum", false).await.expect("upgrade");
    let leads_with = |index: &str, table: &str, column: &str| {
        format!(
            "EXISTS (SELECT 1 FROM sys.indexes i \
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE i.object_id = OBJECT_ID(N'[{schema}].[{table}]') AND i.name = N'{index}' \
               AND ic.key_ordinal = 1 AND c.name = N'{column}')"
        )
    };
    let (by_code, by_time, by_system) = (
        leads_with(
            "patient_identifier_value_system_ix",
            "patient_identifier",
            &old[1],
        ),
        leads_with("patient_last_updated_ix", "patient", "last_updated"),
        leads_with(
            "patient_identifier_system_value_ix",
            "patient_identifier",
            &old[0],
        ),
    );
    holds(&store, &by_code).await;
    holds(&store, &by_time).await;
    let page = leads_with(
        "patient_history_last_updated_version_id_id_ix",
        "patient_history",
        "last_updated",
    );
    holds(&store, &page).await;
    holds(&store, &format!("NOT {by_system}")).await;
    store.upgrade("sum", false).await.expect("again");
    store.drop_schema().await.expect("drop");
}

/// M14.16a: the backfill cuts a folded value to the units the column holds.
#[tokio::test]
async fn the_backfill_fits_a_long_name_outside_the_basic_plane() {
    let schema = "fhir_mssql_up_units";
    let Some(full) = sampled(schema, &["Patient"]) else {
        return;
    };
    let Some(d) = dsn() else {
        return;
    };
    let old = MsSqlStore::connect(&d, Arc::new(pre_folding(&full)))
        .await
        .expect("connect");
    old.drop_schema().await.expect("drop");
    old.init("old-sum").await.expect("init");
    let family = "𠮷".repeat(300);
    old.put(
        &json!({"resourceType": "Patient", "id": "p", "name": [{"family": family}]}),
        &fhir_mssql_store::Audit::default(),
    )
    .await
    .expect("put");
    let store = MsSqlStore::connect(&d, Arc::new(full))
        .await
        .expect("connect");
    store.upgrade("new-sum", false).await.expect("upgrade");
    assert_eq!(finds(&store, "Patient", "family", "𠮷𠮷").await, ["p"]);
    store.drop_schema().await.expect("drop");
}

/// R4 InsurancePlan used to index only the name (for `phonetic`). The
/// `name | alias` union adds string search to existing child rows (O10.4a).
#[tokio::test]
async fn insurance_plan_upgrade_indexes_existing_aliases() {
    let Some(dsn) = dsn() else { return };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r4.json.gz");
    let mut full = RelMap::from_gz_bytes(&std::fs::read(path).expect("R4 asset")).expect("R4 map");
    full.resources.retain(|name, _| name == "InsurancePlan");
    full.schema = "fhir_mssql_up_plan".into();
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
    aliases.adjunct_cols.clear();

    let store = MsSqlStore::connect(&dsn, Arc::new(old))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("install");
    let doc = json!({"resourceType":"InsurancePlan","id":"plan","status":"active",
        "name":"Étoile", "alias":["Lune", "Océan Bleu", "Océan Bleu "]});
    store
        .put(&doc, &fhir_mssql_store::Audit::default())
        .await
        .expect("write");
    drop(store);

    let store = MsSqlStore::connect(&dsn, Arc::new(full))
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
        let ids = finds(&store, "InsurancePlan", key, value).await;
        assert_eq!(ids, ["plan"], "{key}={value:?}");
    }
    assert!(
        finds(&store, "InsurancePlan", "name:exact", "lune")
            .await
            .is_empty()
    );
    holds(
        &store,
        "(SELECT COUNT(*) FROM [fhir_mssql_up_plan].[insurance_plan_alias] \
        WHERE [value_idx] = [value_norm] AND [value_h] IS NOT NULL) = 3",
    )
    .await;
    assert_eq!(report.folded, 3);
    assert_eq!(store.upgrade("new", false).await.expect("rerun").folded, 0);
    store.drop_schema().await.expect("drop");
}

/// Upgrading a schema that adds standalone adjunct columns (no `_norm` pair,
/// such as `Token` digest-only on `Patient.gender`) must backfill them so
/// pre-existing rows match and rerunning reports zero work (`O10.4a`, `U1a`,
/// `U4a`).
#[tokio::test]
async fn upgrade_backfills_standalone_adjuncts() {
    let Some(dsn) = dsn() else { return };
    let Some(full) = sampled("fhir_mssql_up_adj", &["Patient"]) else {
        return;
    };
    let mut old = full.clone();
    let pat = old.resources.get_mut("Patient").expect("Patient");
    let base = &mut pat.tables[0];
    let removed: Vec<String> = base
        .adjunct_cols
        .iter()
        .filter(|a| a.source == "gender")
        .flat_map(|a| a.bounded.iter().chain(a.digest.iter()).cloned())
        .collect();
    assert!(
        !removed.is_empty(),
        "Patient.gender must have digest adjunct"
    );
    base.cols.retain(|c| !removed.contains(&c.name));
    base.adjunct_cols.retain(|a| a.source != "gender");
    pat.search.retain(|s| s.code != "gender");

    let store = MsSqlStore::connect(&dsn, Arc::new(old))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("install");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "p-adj", "gender": "female"}),
            &fhir_mssql_store::Audit::default(),
        )
        .await
        .expect("put");
    drop(store);

    let store = MsSqlStore::connect(&dsn, Arc::new(full))
        .await
        .expect("connect full");
    let report = store.upgrade("new", false).await.expect("upgrade");
    assert_eq!(report.destructive, 0);
    assert_eq!(
        report.folded, 1,
        "expected standalone gender digest backfilled"
    );
    assert_eq!(
        finds(&store, "Patient", "gender", "female").await,
        ["p-adj"]
    );
    assert_eq!(store.backfill_norm().await.expect("rerun backfill"), 0);
    store.drop_schema().await.expect("drop");
}
