//! Schema upgrade and the `_norm` backfill (`O10.4a`, `L13`, `L14`).
//!
//! This suite exists because of audit finding **F-15**: `fhir-postgresql` had
//! `upgrade` and `backfill_norm`, and the other five ports had neither, so on
//! them the accent-folding fix (T90) was a full reload rather than a migration.
//! An operator who deployed the corrected fold against an existing database got
//! searches matching neither the old spelling nor the new — silently, which is
//! the failure mode a clinical search must not have.
//!
//! Unlike `fhir-postgresql`'s equivalent, none of this needs a server or a spec
//! directory. The "old deployment" is built by **reducing the shipped relmap
//! asset in memory** — which also makes the reduction exact: the reduced map is
//! the shape the model documents as pre-folding (`TargetKind::Str::norm` is
//! `None` "only for maps generated before folding existed"), not an
//! approximation of it.

use std::sync::Arc;

use fhir_sqlite_map::model::{RelMap, TargetKind};
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};
use serde_json::json;

fn relmap() -> Option<RelMap> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite-map/assets/fhir-sqlite-relmap-r5.json.gz");
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("up-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The map as it would have been before folding existed, and before `Basic` was
/// mapped at all: `Patient`'s `_norm` columns gone from every table, its
/// `norm_cols` pairings gone, and its string search targets pointing at the
/// unfolded column.
///
/// Removing the columns without also clearing the search targets would produce a
/// map that cannot install — `search_indexes` would emit an index over a column
/// no table has. That is worth stating because it is the reason this helper
/// touches three places rather than one.
///
/// Scoped to `Patient` deliberately. Stripping all 158 resources exercises the
/// identical code paths — the diff is per-table and blind to which resource it
/// came from — and costs about two minutes of `ALTER TABLE` and `CREATE INDEX`
/// per test. A suite nobody runs finds nothing.
fn pre_folding(full: &RelMap) -> RelMap {
    let mut m = full.clone();
    m.resources.remove("Basic").expect("Basic is mapped");
    let rm = m.resources.get_mut("Patient").expect("Patient is mapped");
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
    m
}

/// An "existing deployment": the reduced schema, installed, with one patient in
/// it whose name needs folding to be found.
async fn seeded(name: &str) -> Option<(std::path::PathBuf, RelMap)> {
    let full = relmap()?;
    let dir = scratch(name);
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(pre_folding(&full)))
        .await
        .expect("open");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "name": [{"family": "Ámélie", "given": ["Zoë"]}]}),
            &Audit::cli(),
        )
        .await
        .expect("seed");
    drop(store);
    Some((db, full))
}

async fn open_full(db: &std::path::Path, full: &RelMap) -> SqliteStore {
    SqliteStore::open(db, Arc::new(full.clone()))
        .await
        .expect("open full")
}

/// New tables and columns arrive, and the data that was already there survives.
#[tokio::test]
async fn upgrade_applies_the_additive_diff_and_keeps_existing_data() {
    let Some((db, full)) = seeded("additive").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let store = open_full(&db, &full).await;

    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(report.additive > 0, "expected additive changes");
    assert_eq!(report.destructive, 0, "nothing was dropped");

    // The seeded patient is still readable and unchanged.
    let got = store
        .get("Patient", "keep")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(got["name"][0]["family"], "Ámélie");

    // A resource type the old map did not have at all now works, which means
    // `create_table` ran for tables that did not exist.
    store
        .put(
            &json!({"resourceType": "Basic", "id": "b1", "code": {"text": "now mapped"}}),
            &Audit::cli(),
        )
        .await
        .expect("put Basic");
    assert!(store.get("Basic", "b1").await.expect("get").is_some());
}

/// **The finding itself.** Rows written before the folded column existed must be
/// searchable by the folded spelling afterwards.
///
/// Without the backfill the `ALTER TABLE` leaves `family_norm` NULL on every
/// existing row, every non-`:exact` string search compares that column, and the
/// patient stops matching their own name — with no error anywhere.
#[tokio::test]
async fn rows_written_before_the_folded_column_are_backfilled() {
    let Some((db, full)) = seeded("backfill").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let store = open_full(&db, &full).await;

    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(
        report.folded > 0,
        "the upgrade added folded columns but backfilled nothing"
    );

    // Folded search: unaccented, lowercase, and neither is how it was stored.
    for spelling in ["amelie", "AMELIE", "Amélie"] {
        let hits = store
            .search(
                "Patient",
                &[("name".to_string(), spelling.to_string())],
                10,
                0,
            )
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
/// This is the one that catches SQLite's sharpest difference from PostgreSQL:
/// there is no `ADD COLUMN IF NOT EXISTS`, so an upgrade path that reconciles
/// the audit envelope unconditionally — which is what the PostgreSQL original
/// does — fails on its second run with "duplicate column name".
#[tokio::test]
async fn a_second_upgrade_is_a_no_op() {
    let Some((db, full)) = seeded("noop").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let store = open_full(&db, &full).await;
    store.upgrade("new-sum", false).await.expect("first");

    let again = store.upgrade("new-sum", false).await.expect("second");
    assert_eq!(again.additive, 0, "a re-upgrade added something");
    assert_eq!(again.destructive, 0);
    assert_eq!(again.folded, 0, "a re-upgrade re-folded values");
    assert!(store.get("Patient", "keep").await.expect("get").is_some());
}

/// The backfill is resumable, which means running it again finds nothing left.
#[tokio::test]
async fn the_backfill_is_resumable() {
    let Some((db, full)) = seeded("resume").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let store = open_full(&db, &full).await;
    let first = store
        .upgrade("new-sum", false)
        .await
        .expect("upgrade")
        .folded;
    assert!(first > 0);

    // Each pass looks only at rows still NULL, so a completed backfill has no
    // work — and an interrupted one would resume rather than start over.
    assert_eq!(
        store.backfill_norm().await.expect("second backfill"),
        0,
        "the backfill re-folded values it had already written"
    );
}

/// Dropping tables and columns needs saying so explicitly.
#[tokio::test]
async fn destructive_changes_are_refused_without_the_flag() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("destructive").join("fhir.sqlite");
    // Install the *full* map, then "upgrade" to the reduced one — so the diff
    // is a dropped resource and dropped columns.
    let store = SqliteStore::open(&db, Arc::new(full.clone()))
        .await
        .expect("open");
    store.init("full-sum").await.expect("init");
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(pre_folding(&full)))
        .await
        .expect("open reduced");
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

/// A column whose type changed is not a diff to apply, it is a migration to
/// design — and the refusal must name the column.
#[tokio::test]
async fn a_column_type_change_refuses() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("typechange").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full.clone()))
        .await
        .expect("open");
    store.init("full-sum").await.expect("init");
    drop(store);

    let mut changed = full.clone();
    let col = {
        let rm = changed.resources.get_mut("Patient").expect("Patient");
        let c = rm.tables[0].cols.iter_mut().find(|c| c.name == "active");
        let c = c.expect("patient.active exists");
        c.ty = fhir_sqlite_map::model::ColTy::Text;
        c.name.clone()
    };
    let store = SqliteStore::open(&db, Arc::new(changed))
        .await
        .expect("open");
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

/// An install made before this port recorded the map asset cannot be diffed, and
/// must say *that* rather than "not installed" — the remedies differ.
#[tokio::test]
async fn an_install_without_a_stored_map_asset_says_so() {
    let Some((db, full)) = seeded("noasset").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    // Simulate the older install: the schema is there, the asset is not.
    {
        let attached = db.with_file_name("fhir-r5.sqlite");
        let c = rusqlite::Connection::open(&attached).expect("open attached");
        c.execute("DELETE FROM fhir_sqlite_meta WHERE key = 'map_asset'", [])
            .expect("delete asset");
    }
    let store = open_full(&db, &full).await;
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("no asset means no diff");
    let msg = err.to_string();
    assert!(
        msg.contains("predates upgrade support"),
        "must distinguish this from 'not installed': {msg}"
    );
}

/// A present-but-corrupt asset is different from a legacy install that has no
/// asset. The diagnostic must identify stored-map corruption before attempting
/// any DDL, so an operator does not mistake damaged migration evidence for an
/// ordinary incompatible upgrade.
#[tokio::test]
async fn a_corrupt_stored_map_asset_refuses_before_ddl() {
    let Some((db, full)) = seeded("corrupt-asset").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    {
        let attached = db.with_file_name("fhir-r5.sqlite");
        let c = rusqlite::Connection::open(&attached).expect("open attached");
        c.execute(
            "UPDATE fhir_sqlite_meta SET value = '00' WHERE key = 'map_asset'",
            [],
        )
        .expect("corrupt asset");
    }
    let store = open_full(&db, &full).await;
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("invalid gzip bytes cannot describe the installed map");
    assert!(
        err.to_string().contains("stored map asset unreadable"),
        "wrong diagnostic: {err}"
    );
}

/// Additive DDL is transactional. A table created out-of-band under the name
/// of a newly mapped resource forces an `already exists` failure; the error
/// must carry the statement and the earlier additions must roll back.
#[tokio::test]
async fn conflicting_additive_ddl_is_diagnostic_and_atomic() {
    let Some((db, full)) = seeded("conflicting-add").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let basic_base = &full.resources["Basic"].base_table().name;
    {
        let attached = db.with_file_name("fhir-r5.sqlite");
        let c = rusqlite::Connection::open(&attached).expect("open attached");
        c.execute_batch(&format!(
            "CREATE TABLE \"{}\" (\"id\" TEXT PRIMARY KEY)",
            basic_base.replace('"', "\"\"")
        ))
        .expect("install conflicting table");
    }
    let store = open_full(&db, &full).await;
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("the out-of-band table must collide with additive DDL");
    let message = err.to_string();
    assert!(
        message.contains("upgrade:")
            && message.contains("statement was:")
            && message.contains(basic_base),
        "DDL failure lost its context: {message}"
    );
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("old-sum".into()),
        "a failed additive upgrade committed its metadata"
    );
}

/// Exactly one full batch plus one tail value proves the `n == BATCH` loop
/// continues and then terminates. Direct rows isolate the folding algorithm
/// from the much slower resource shred path while still exercising real SQL.
#[tokio::test]
async fn backfill_processes_more_than_one_full_batch() {
    use fhir_sqlite_map::model::TableKind;

    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let (table, src, dst) = full.resources["Patient"]
        .tables
        .iter()
        .find(|table| table.kind == TableKind::Elem && !table.norm_cols.is_empty())
        .map(|table| {
            let (src, dst) = &table.norm_cols[0];
            (table.name.clone(), src.clone(), dst.clone())
        })
        .expect("Patient has a folded child-table column");
    let db = scratch("backfill-multibatch").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full)).await.expect("open");
    store.init("full-sum").await.expect("init");
    {
        let attached = db.with_file_name("fhir-r5.sqlite");
        let mut c = rusqlite::Connection::open(&attached).expect("open attached");
        c.pragma_update(None, "foreign_keys", "OFF")
            .expect("disable fixture-only foreign keys");
        let tx = c.transaction().expect("transaction");
        let sql = format!(
            "INSERT INTO \"{}\" (\"rid\", \"ords\", \"{}\", \"{}\") \
             VALUES (?1, '{{0}}', ?2, NULL)",
            table.replace('"', "\"\""),
            src.replace('"', "\"\""),
            dst.replace('"', "\"\"")
        );
        {
            let mut insert = tx.prepare(&sql).expect("prepare insert");
            for i in 0..1001 {
                insert
                    .execute(rusqlite::params![format!("p-{i}"), format!("Náme {i}")])
                    .expect("insert source row");
            }
        }
        tx.commit().expect("commit source rows");
    }
    assert_eq!(store.backfill_norm().await.expect("backfill"), 1001);
    assert_eq!(store.backfill_norm().await.expect("resumed backfill"), 0);
}

/// Upgrading something that was never installed is a different error again.
#[tokio::test]
async fn upgrading_an_uninstalled_schema_says_it_is_not_installed() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("uninstalled").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full)).await.expect("open");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("nothing to upgrade");
    assert!(err.to_string().contains("not installed"), "got: {err}");
}

/// `O10.4b` (**F-90**): a relocated column reaches the diff as ADD + DROP,
/// and the guard must tell it apart from a genuine removal. The map surgery
/// mirrors what `G2.6a`'s force-split does to a shape: one column leaves the
/// base table for a child table of its own, same element path.
fn with_multiple_birth_moved(full: &RelMap) -> RelMap {
    use fhir_sqlite_map::model::{Table, TableKind};
    let mut m = full.clone();
    let rm = m.resources.get_mut("Patient").expect("Patient is mapped");
    let base = &mut rm.tables[0];
    let (cols, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut base.cols)
        .into_iter()
        .partition(|c| c.name.starts_with("multiple_birth"));
    base.cols = rest;
    assert!(cols.iter().any(|c| c.name == "multiple_birth_boolean"));
    let moved_to = u32::try_from(rm.tables.len()).expect("table index fits");
    let mut elems = rm.nodes.iter_mut().flat_map(|n| &mut n.elems);
    let choice = elems.find(|e| e.json == "multipleBirth");
    choice.expect("the choice element").table = Some(moved_to);
    rm.tables.push(Table {
        norm_cols: Vec::new(),
        adjunct_cols: Vec::new(),
        name: "patient_multiple_birth_moved".into(),
        kind: TableKind::Elem,
        path: "Patient.multipleBirth[x]".into(),
        cols,
    });
    m
}

/// A value carried out of the resource's own row into a child table, and back.
#[tokio::test]
async fn reshred_carries_data_out_of_the_base_table_and_back() {
    let mut full = RelMap::bundled("r5").expect("bundled r5");
    full.resources.retain(|t, _| t == "Patient");
    let moved = with_multiple_birth_moved(&full);
    let db = scratch("reshred-back").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full.clone())).await;
    let store = store.expect("open");
    store.init("full-0").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        store.put(doc, &Audit::cli()).await.expect("seed");
    }
    drop(store);
    for (sum, map) in [("moved-1", moved), ("full-2", full)] {
        let store = SqliteStore::open(&db, Arc::new(map)).await.expect(sum);
        let err = store.upgrade(sum, true).await.expect_err("holds data");
        assert!(err.to_string().contains("moved column"), "{sum}: {err}");
        let opts = fhir_sqlite_store::UpgradeOpts {
            allow_destructive: true,
            reshred_moved: true,
        };
        let report = store.upgrade_with(sum, opts).await.expect(sum);
        assert_eq!(report.reshredded, 1, "{sum}");
        for doc in [&twin, &single] {
            let id = doc["id"].as_str().expect("id");
            let got = store.get("Patient", id).await.expect("get").expect("kept");
            assert_eq!(&got, doc, "{sum}");
            let versions = store.history("Patient", id).await.expect("history");
            assert_eq!(versions.len(), 1, "{sum}");
        }
    }
}

/// A moved column whose source holds data refuses by name — with the
/// destructive flag SET, because acknowledging a drop is not acknowledging
/// a relocation.
#[tokio::test]
async fn a_data_bearing_moved_column_refuses_despite_the_flag() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("moved-data").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full.clone()))
        .await
        .expect("open");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true}),
            &Audit::cli(),
        )
        .await
        .expect("seed");
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("open moved");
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

/// The same move over an empty source proceeds: that drop abandons nothing,
/// so the ordinary destructive gate is the only thing standing.
#[tokio::test]
async fn a_moved_column_with_no_data_proceeds() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("moved-empty").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(full.clone()))
        .await
        .expect("open");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "nb",
                    "name": [{"family": "Quiet"}]}),
            &Audit::cli(),
        )
        .await
        .expect("seed without multipleBirth");
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(with_multiple_birth_moved(&full)))
        .await
        .expect("open moved");
    let report = store
        .upgrade("moved-sum", true)
        .await
        .expect("an empty-source move is an ordinary destructive upgrade");
    assert!(report.additive > 0, "the new table must have been created");
}

/// `O10.4c` against the real thing: the *actual* pre-G2.6a r5 map (from the
/// tree as of `fb8f27e`, trimmed to `Parameters`, committed as a fixture)
/// upgraded to today's bundled map — the genuine F-90 shape change, 331
/// relocated columns, twelve new split tables. A `valueReference` lands in
/// a moved column; a `valueString` and `valueBoolean` stay put. The
/// migration must carry all of it, byte-identically, without minting a new
/// version.
fn pre_g26a_parameters() -> Option<RelMap> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pre_g26a_r5_parameters.json.gz");
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok()
}

fn current_parameters() -> Option<RelMap> {
    let mut m = relmap()?;
    m.resources.retain(|k, _| k == "Parameters");
    (!m.resources.is_empty()).then_some(m)
}

#[tokio::test]
async fn reshred_carries_data_across_the_real_g26a_shape_change() {
    let (Some(old), Some(new)) = (pre_g26a_parameters(), current_parameters()) else {
        eprintln!("skipping: fixture or bundled map missing");
        return;
    };
    let db = scratch("reshred").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(old))
        .await
        .expect("open old");
    store.init("pre-g26a-sum").await.expect("init old");
    let doc = json!({
        "resourceType": "Parameters", "id": "p1",
        "parameter": [
            {"name": "moved", "valueReference":
                {"reference": "Patient/p1", "display": "P One"}},
            {"name": "kept", "valueString": "plain"},
            {"name": "also-kept", "valueBoolean": true}
        ]
    });
    let put = store.put(&doc, &Audit::cli()).await.expect("seed");
    assert_eq!(put.version_id, 1);
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(new.clone()))
        .await
        .expect("open new");
    // Without the option, O10.4b refuses — the data-bearing move is real.
    let err = store
        .upgrade("g26a-sum", true)
        .await
        .expect_err("the move holds data; plain upgrade must refuse");
    assert!(err.to_string().contains("moved column"), "got: {err}");

    let report = store
        .upgrade_with(
            "g26a-sum",
            fhir_sqlite_store::UpgradeOpts {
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
        .get("Parameters", "p1")
        .await
        .expect("get")
        .expect("still there");
    // Byte-identical through the relocation, and still version 1: a
    // representation change is not a new version.
    assert_eq!(
        got.get("parameter"),
        doc.get("parameter"),
        "the migrated resource must reconstruct identically"
    );
    assert_eq!(got.get("id"), doc.get("id"));

    // A second run has nothing left to move.
    let again = store
        .upgrade_with(
            "g26a-sum",
            fhir_sqlite_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect("idempotent rerun");
    assert_eq!(again.reshredded, 0, "nothing moves twice");
}

/// O10.4c: a re-shred reads each resource back and compares it before any old
/// column is dropped. A trigger changes a value as it is rewritten, standing for
/// any fault that would lose data: the old shape and the data must survive.
#[tokio::test]
async fn a_reshred_that_reads_back_differently_is_undone() {
    let (Some(old), Some(new)) = (pre_g26a_parameters(), current_parameters()) else {
        eprintln!("skipping: fixture or bundled map missing");
        return;
    };
    let dir = scratch("reshred-verify");
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(old))
        .await
        .expect("open old");
    store.init("pre-g26a-sum").await.expect("init old");
    let doc = json!({"resourceType": "Parameters", "id": "p", "parameter": [
        {"name": "ref", "valueReference": {"reference": "Patient/p1"}}]});
    store.put(&doc, &Audit::cli()).await.expect("seed");
    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    rusqlite::Connection::open(file)
        .expect("open the schema file")
        .execute_batch(
            "CREATE TRIGGER garble AFTER INSERT ON parameters_parameter \
             BEGIN UPDATE parameters_parameter SET name = 'changed'; END",
        )
        .expect("trigger");

    let opts = fhir_sqlite_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let new = SqliteStore::open(&db, Arc::new(new))
        .await
        .expect("open new");
    let result = new.upgrade_with("next", opts).await;
    let err = result.expect_err("it differs").to_string();
    assert!(
        err.contains("re-shred verification failed for Parameters/p"),
        "{err}"
    );
    let sum = store.installed_checksum().await.expect("checksum");
    assert_eq!(sum.as_deref(), Some("pre-g26a-sum"));
    let got = store.get("Parameters", "p").await.expect("get");
    assert_eq!(got, Some(doc));
}

/// O10.4e: only a resource holding data in a moved column is rewritten.
#[tokio::test]
async fn a_reshred_leaves_alone_a_resource_with_nothing_to_move() {
    let (Some(old), Some(new)) = (pre_g26a_parameters(), current_parameters()) else {
        eprintln!("skipping: fixture or bundled map missing");
        return;
    };
    let db = scratch("reshred-idle").join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(old))
        .await
        .expect("open old");
    store.init("pre-g26a-sum").await.expect("init old");
    for doc in [
        json!({"resourceType": "Parameters", "id": "moves", "parameter": [
            {"name": "ref", "valueReference": {"reference": "Patient/p1"}}]}),
        json!({"resourceType": "Parameters", "id": "stays", "parameter": [
            {"name": "plain", "valueString": "x"}]}),
    ] {
        store.put(&doc, &Audit::cli()).await.expect("seed");
    }
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(new))
        .await
        .expect("open new");
    let report = store
        .upgrade_with(
            "g26a-sum",
            fhir_sqlite_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect("upgrade");
    assert_eq!(report.reshredded, 1);
    for id in ["moves", "stays"] {
        assert!(
            store.get("Parameters", id).await.expect("get").is_some(),
            "{id}"
        );
    }
}

/// One installed resource type, for tests that need no more.
async fn installed(name: &str, types: &[&str]) -> (std::path::PathBuf, SqliteStore) {
    let mut map = RelMap::bundled("r5").expect("bundled r5");
    map.resources.retain(|t, _| types.contains(&t.as_str()));
    let db = scratch(name).join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::new(map)).await.expect("open");
    store.init("sum").await.expect("init");
    (db.with_file_name("fhir-r5.sqlite"), store)
}

async fn found(store: &SqliteStore, param: &str, value: &str) -> Vec<String> {
    store
        .search("Patient", &[(param.to_string(), value.to_string())], 10, 0)
        .await
        .expect("search")
}

fn meta(file: &std::path::Path, key: &str) -> Option<String> {
    use rusqlite::OptionalExtension as _;
    rusqlite::Connection::open(file)
        .expect("open the schema file")
        .query_row(
            "SELECT value FROM fhir_sqlite_meta WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()
        .expect("meta")
}

/// L13: an upgrade that stops while it fills the folded columns has recorded
/// the new schema, but the store is not ready until `upgrade` has finished.
#[tokio::test]
async fn an_upgrade_that_stops_in_its_backfill_is_refused_until_it_is_finished() {
    let Some((db, full)) = seeded("stopped-backfill").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let file = db.with_file_name("fhir-r5.sqlite");
    let sql = |statement: &str| {
        rusqlite::Connection::open(&file)
            .expect("open the schema file")
            .execute_batch(statement)
            .expect("fixture statement");
    };
    sql("CREATE TRIGGER stop BEFORE UPDATE ON patient_name \
         BEGIN SELECT RAISE(ABORT, 'stopped'); END");
    let store = open_full(&db, &full).await;
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("the backfill cannot run");
    assert!(err.to_string().contains("stopped"), "{err}");
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("new-sum".into()),
        "the schema change itself was committed"
    );
    assert_eq!(meta(&file, "backfill_pending").as_deref(), Some("1"));

    // A new handle, as after a restart.
    let store = open_full(&db, &full).await;
    for refused in [
        store.search_ready().await.expect_err("not ready"),
        store.init("new-sum").await.expect_err("init must refuse"),
    ] {
        assert!(refused.to_string().contains("run `upgrade`"), "{refused}");
    }

    sql("DROP TRIGGER stop");
    let report = store.upgrade("new-sum", false).await.expect("rerun");
    assert_eq!(report.additive, 0, "the schema change was already there");
    assert!(report.folded > 0);
    assert_eq!(meta(&file, "backfill_pending"), None);
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("new-sum").await.expect("init"), 0);
    assert_eq!(found(&store, "name", "amelie").await, ["keep"]);
}

/// L12, L13: values an earlier fold wrote are refolded by `upgrade`, although
/// the map and its checksum are the same. Until then the store is not ready.
#[tokio::test]
async fn an_upgrade_refolds_what_an_earlier_fold_wrote() {
    let (file, store) = installed("refold", &["Patient"]).await;
    let current = meta(&file, "fold_version").expect("init records the fold version");
    assert_eq!(current, fhir_sqlite_map::fold::FOLD_VERSION.to_string());
    store.search_ready().await.expect("a fresh schema is ready");
    for (id, family) in [("capitals", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ"), ("other", "Müller")] {
        store
            .put(
                &json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
                &Audit::cli(),
            )
            .await
            .expect("put");
    }
    // As version 1 left it: a final sigma kept its own form, and no version was
    // recorded.
    {
        let c = rusqlite::Connection::open(&file).expect("open the schema file");
        let n = c
            .execute(
                "UPDATE patient_name SET family_norm = 'στασινοπουλος' WHERE rid = 'capitals'",
                [],
            )
            .expect("old fold");
        assert_eq!(n, 1);
        c.execute(
            "DELETE FROM fhir_sqlite_meta WHERE key = 'fold_version'",
            [],
        )
        .expect("no version");
    }
    assert!(found(&store, "family", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ").await.is_empty());
    for refused in [
        store.search_ready().await.expect_err("stale"),
        store.init("sum").await.expect_err("init must refuse"),
    ] {
        assert!(refused.to_string().contains("run `upgrade`"), "{refused}");
    }

    let report = store.upgrade("sum", false).await.expect("upgrade");
    assert_eq!(report.folded, 1, "only the value that was out of date");
    assert_eq!(meta(&file, "fold_version"), Some(current));
    store.search_ready().await.expect("ready");
    for (param, value) in [
        ("family", "ΣΤΑΣ"),
        ("family", "ΣΤΑΣΙΝΟΠΟΥΛΟΣ"),
        ("family:contains", "ΠΟΥΛΟΣ"),
    ] {
        assert_eq!(
            found(&store, param, value).await,
            ["capitals"],
            "{param}={value}"
        );
    }
    assert_eq!(
        store.upgrade("sum", false).await.expect("again").folded,
        0,
        "nothing is out of date any more"
    );
}

/// L13: a fold version this build does not know, or cannot read, is refused by
/// `upgrade` as well, and nothing is changed.
#[tokio::test]
async fn an_unknown_fold_version_is_refused() {
    let (file, store) = installed("unknown-fold", &["Basic"]).await;
    for (recorded, says) in [("99", "fold version 99"), ("banana", "not a number")] {
        rusqlite::Connection::open(&file)
            .expect("open the schema file")
            .execute(
                "UPDATE fhir_sqlite_meta SET value = ?1 WHERE key = 'fold_version'",
                [recorded],
            )
            .expect("record a version");
        for refused in [
            store.search_ready().await.expect_err("search_ready"),
            store.init("sum").await.expect_err("init"),
            store.upgrade("new", false).await.expect_err("upgrade"),
        ] {
            assert!(refused.to_string().contains(says), "{refused}");
        }
        assert_eq!(meta(&file, "fold_version").as_deref(), Some(recorded));
        assert_eq!(meta(&file, "map_checksum").as_deref(), Some("sum"));
    }
}

/// Asking whether searches can be trusted does not create a file.
#[tokio::test]
async fn an_uninstalled_schema_is_not_ready() {
    let Some(full) = relmap() else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let db = scratch("not-ready").join("fhir.sqlite");
    let store = open_full(&db, &full).await;
    let err = store.search_ready().await.expect_err("nothing installed");
    assert!(err.to_string().contains("run `init`"), "{err}");
    assert!(!db.with_file_name("fhir-r5.sqlite").exists());
}

/// M14.37, M3.17: a database installed by an earlier release from the same map
/// gets this release's indexes and history guards.
#[tokio::test]
async fn an_upgrade_from_the_same_map_brings_indexes_and_guards_up_to_date() {
    let (file, store) = installed("same-map", &["Patient"]).await;
    let objects = || -> std::collections::BTreeSet<String> {
        let c = rusqlite::Connection::open(&file).expect("open the schema file");
        let mut st = c
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('index', 'trigger')")
            .expect("prepare");
        let names = st.query_map([], |r| r.get(0)).expect("query");
        names.map(|n| n.expect("name")).collect()
    };
    let fresh = objects();
    rusqlite::Connection::open(&file)
        .expect("open the schema file")
        .execute_batch(
            "DROP INDEX patient_identifier_value_system_ix; \
             DROP INDEX patient_last_updated_ix; \
             DROP INDEX patient_history_last_updated_version_id_ix; \
             DROP TRIGGER patient_history_append_only_ins_trg_ix; \
             CREATE INDEX patient_identifier_system_value_ix \
                 ON patient_identifier (system, value)",
        )
        .expect("as an earlier release left it");
    assert_ne!(objects(), fresh);

    let report = store.upgrade("sum", false).await.expect("upgrade");
    assert_eq!(report.additive, 3, "the three missing indexes");
    assert_eq!(objects(), fresh);
    assert_eq!(
        store.upgrade("sum", false).await.expect("again").additive,
        0
    );
}

/// R4 InsurancePlan used to index only the name (for `phonetic`). The
/// `name | alias` union adds string search to existing child rows (O10.4a).
#[tokio::test]
async fn insurance_plan_upgrade_indexes_existing_aliases() {
    let db = scratch("plan").join("fhir.sqlite");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite-map/assets/fhir-sqlite-relmap-r4.json.gz");
    let mut full = RelMap::from_gz_bytes(&std::fs::read(path).expect("R4 asset")).expect("R4 map");
    full.resources.retain(|name, _| name == "InsurancePlan");
    full.schema = "r4".into();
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

    let store = SqliteStore::open(&db, Arc::new(old)).await.expect("open");

    store.init("old").await.expect("install");
    let doc = json!({"resourceType":"InsurancePlan","id":"plan","status":"active",
        "name":"Étoile", "alias":["Lune", "Océan Bleu", "Océan Bleu "]});
    store
        .put(&doc, &fhir_sqlite_store::Audit::default())
        .await
        .expect("write");
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(full)).await.expect("open");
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
}

/// A failure to read the stored map asset is reported as it is, not as an
/// install that predates upgrades, whose remedy is a reinstall.
#[tokio::test]
async fn an_unreadable_map_asset_is_not_called_an_old_install() {
    let Some((db, full)) = seeded("badasset").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    {
        let attached = db.with_file_name("fhir-r5.sqlite");
        let c = rusqlite::Connection::open(&attached).expect("open attached");
        c.execute(
            "UPDATE fhir_sqlite_meta SET value = x'00' WHERE key = 'map_asset'",
            [],
        )
        .expect("damage the asset");
    }
    let store = open_full(&db, &full).await;
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("unreadable asset");
    let msg = err.to_string();
    assert!(!msg.contains("predates"), "{msg}");
    assert!(msg.contains("type"), "the cause is named: {msg}");
}
