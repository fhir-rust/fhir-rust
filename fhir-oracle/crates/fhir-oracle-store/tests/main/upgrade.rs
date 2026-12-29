//! Schema upgrade and the `_norm` backfill (`O10.4a`, `L13`, `L14`).
//!
//! Closes this port's share of audit **F-15** — the last port to close it,
//! and step 1 of the **F-47** migration schedule, which starts here because
//! this engine holds that migration's harder half.
//!
//! The "old deployment" is the shipped relmap asset reduced in memory to the
//! shape the model documents as pre-folding (`TargetKind::Str::norm` is `None`
//! "only for maps generated before folding existed"), so the reduction is
//! exact rather than an approximation.
//!
//! Two things here are this engine's own. **There is no transactional DDL**:
//! a failed upgrade leaves everything before the failure applied, and the
//! recovery is to run `upgrade` again — every statement it applies tolerates
//! having already run, which `a_second_upgrade_is_a_no_op` exercises from the
//! outside. And **the backfill pages by ROWID keyset**, because `DISTINCT`
//! and `=` are both illegal on a `CLOB` source column (ORA-00932 /
//! ORA-22848) — the values-based loop every other port uses cannot run here.
//!
//! Needs `FHIR_ORACLE_TEST_USER`/`_PASSWORD`/`_CONNECT`; `scripts/db.sh up`
//! prints them. Run with `--test-threads=1` alongside the rest of this
//! port's live suite: `M14.5` binds the schema to the connecting Oracle
//! user, so every test shares the one `R5` schema and installs and drops it.

use fhir_oracle_map::model::{RelMap, TargetKind};
use fhir_oracle_store::oracle::OracleStore;
use serde_json::json;

use crate::live::{connect, sampled};

const INDEX_TEST: &str = "upgrade::an_upgrade_from_the_same_map_brings_the_indexes_up_to_date";

/// A filtered upgrade run must enforce T11.12 even when no other test has
/// initialized the connection settings. Each child starts with a fresh OnceLock.
#[test]
fn a_required_upgrade_run_fails_without_either_credential() {
    for missing in ["FHIR_ORACLE_TEST_USER", "FHIR_ORACLE_TEST_PASSWORD"] {
        let result = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", INDEX_TEST, "--nocapture"])
            .env("FHIR_ORACLE_REQUIRE_DB", "1")
            .env("FHIR_ORACLE_TEST_CONNECT", "127.0.0.1:1/FHIR")
            .env("FHIR_ORACLE_TEST_USER", "test")
            .env("FHIR_ORACLE_TEST_PASSWORD", "test")
            .env_remove(missing)
            .output()
            .expect("run just the upgrade test");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "upgrade passed without {missing}");
        assert!(
            error.contains("FHIR_ORACLE_REQUIRE_DB") && error.contains(missing),
            "{error}"
        );
    }
}

/// A successful optional run must still say that it skipped the database.
/// Keep libtest's normal output capture enabled in the child (T11.12).
#[test]
fn an_optional_run_reports_one_visible_skip() {
    let result = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            INDEX_TEST,
            "root_extension::a_root_level_extension_round_trips_on_a_fresh_install",
        ])
        .env("FHIR_ORACLE_REQUIRE_DB", "0")
        .env("FHIR_ORACLE_TEST_CONNECT", "127.0.0.1:1/FHIR")
        .env_remove("FHIR_ORACLE_TEST_USER")
        .env_remove("FHIR_ORACLE_TEST_PASSWORD")
        .output()
        .expect("run two live tests without credentials");
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{error}");
    assert_eq!(error.matches("live tests SKIPPED").count(), 1, "{error}");
}

/// The map as it would have been before folding existed: `Patient`'s `_norm`
/// columns gone, its `norm_cols` pairings gone, and its string search targets
/// pointing at the unfolded column.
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
async fn seeded() -> Option<(RelMap, OracleStore)> {
    let full = sampled(&["Patient", "Basic"]);
    let mut old = pre_folding(&full);
    // `Basic` absent from the old map too, so the upgrade must create its
    // tables from nothing, not just add columns to them.
    old.resources.remove("Basic");

    let store = connect(old).await?;
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "name": [{"family": "Ámélie", "given": ["Zoë"]}]}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed");

    let new_store = connect(full.clone()).await?;
    Some((full, new_store))
}

/// More values than one batch holds: the backfill goes on until none is left.
#[tokio::test]
async fn a_backfill_of_more_than_one_batch_folds_every_value() {
    let Some((full, store)) = seeded().await else {
        return;
    };
    let old = connect(pre_folding(&full)).await.expect("connect old");
    let names: Vec<_> = (0..=1000)
        .map(|i| json!({"family": format!("Ünal{i}")}))
        .collect();
    let doc = json!({"resourceType": "Patient", "id": "many", "name": names});
    let audit = fhir_oracle_store::Audit::default();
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
    let Some((_, store)) = seeded().await else {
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
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("put Basic");
    assert!(store.get("Basic", "b1").await.expect("get").is_some());
}

/// **The finding itself.** Rows written before the folded column existed must
/// be searchable by the folded spelling afterwards.
#[tokio::test]
async fn rows_written_before_the_folded_column_are_backfilled() {
    let Some((_, store)) = seeded().await else {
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

/// A re-upgrade must report nothing and change nothing. On this engine that
/// is the `resumable` wrapper's doing — Oracle's `CREATE TABLE`/`CREATE
/// INDEX`/`ADD` have no `IF NOT EXISTS`, so a second pass survives on
/// swallowed ORA-00955/ORA-01430 rather than on catalog filtering.
#[tokio::test]
async fn a_second_upgrade_is_a_no_op() {
    let Some((_, store)) = seeded().await else {
        return;
    };
    store.upgrade("new-sum", false).await.expect("first");

    let again = store.upgrade("new-sum", false).await.expect("second");
    assert_eq!(again.additive, 0, "a re-upgrade added something");
    assert_eq!(again.destructive, 0);
    assert_eq!(again.folded, 0, "a re-upgrade re-folded values");
    assert!(store.get("Patient", "keep").await.expect("get").is_some());
}

/// `P6.4`, M14.43: a schema that an earlier release installed from the same map
/// gets this release's indexes and loses the ones they replace.
#[tokio::test]
async fn an_upgrade_from_the_same_map_brings_the_indexes_up_to_date() {
    let Some(store) = crate::live::installed(&["Patient"]).await else {
        return;
    };
    let indexes = || {
        crate::live::scalar(
            "SELECT LISTAGG(index_name || ':' || column_name, ',') \
                    WITHIN GROUP (ORDER BY index_name, column_position) \
             FROM user_ind_columns \
             WHERE index_name IN ('patient_identifier_value_system_ix', \
                                  'patient_identifier_system_value_ix', \
                                  'patient_last_updated_ix', \
                                  'patient_history_last_updated_version_id_id_ix')",
        )
    };
    let fresh = indexes();
    assert!(fresh.contains("patient_last_updated_ix"), "{fresh}");
    assert!(fresh.contains("patient_history_last_updated"), "{fresh}");
    let columns: Vec<&str> = fresh
        .split(',')
        .filter_map(|c| c.strip_prefix("patient_identifier_value_system_ix:"))
        .collect();
    let [value, system] = columns[..] else {
        panic!("{fresh}");
    };
    assert!(value.starts_with("value"), "{fresh}");
    for sql in [
        "DROP INDEX \"R5\".\"patient_last_updated_ix\"".to_string(),
        "DROP INDEX \"R5\".\"patient_history_last_updated_version_id_id_ix\"".to_string(),
        "DROP INDEX \"R5\".\"patient_identifier_value_system_ix\"".to_string(),
        format!(
            "CREATE INDEX \"R5\".\"patient_identifier_system_value_ix\" \
             ON \"R5\".\"patient_identifier\" (\"{system}\", \"{value}\")"
        ),
    ] {
        store.exec_raw(&sql).await.expect(&sql);
    }
    assert_ne!(indexes(), fresh);
    store.upgrade("sum", false).await.expect("upgrade");
    assert_eq!(indexes(), fresh);
}

/// The backfill is resumable, so running it again finds nothing left.
#[tokio::test]
async fn the_backfill_is_resumable() {
    let Some((_, store)) = seeded().await else {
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let store = connect(pre_folding(&full)).await.expect("creds");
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
    let full = sampled(&["Patient", "Basic"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");

    let mut reduced = full.clone();
    reduced.resources.remove("Basic");
    let store = connect(reduced).await.expect("creds");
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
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
        c.ty = fhir_oracle_map::model::ColTy::Text;
        c.name.clone()
    };
    let store = connect(changed).await.expect("creds");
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
    let Some((_, store)) = seeded().await else {
        return;
    };
    // Simulate the older install: schema present, asset absent. `exec_raw` is
    // this store's own escape hatch for exactly this.
    store
        .exec_raw("DELETE FROM \"R5\".\"fhir_oracle_meta\" WHERE \"key\" = 'map_asset'")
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("nothing to upgrade");
    assert!(err.to_string().contains("not installed"), "got: {err}");
}

/// The map as a pre-`U12a` generator wrote it: no recorded `path_bound`,
/// so `create_table` emits the legacy `CLOB NOT NULL` (`M14.38`).
fn pre_bound(m: &RelMap) -> RelMap {
    let mut m = m.clone();
    for rm in m.resources.values_mut() {
        rm.path_bound = 0;
    }
    m
}

/// **F-47 step 5.** A deployment installed before `U12a` has `"path"` at
/// `CLOB NOT NULL`; the upgrade converts every such column to the map's
/// recorded bound by add-copy-drop-rename, the stored rows survive — and
/// the converted column is nullable, so a root-level extension, which the
/// legacy schema refused outright (**F-85**, `ORA-01400`), now stores.
#[tokio::test]
async fn a_pre_u12a_install_gets_its_path_columns_converted() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(pre_bound(&full)).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep",
                    "name": [{"family": "Kept",
                              "extension": [{"url": "http://x.example/e",
                                             "valueString": "kept"}]}]}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed an extension row (path \"name\", storable pre-fix)");

    let store = connect(full).await.expect("creds");
    let report = store.upgrade("new-sum", false).await.expect("upgrade");
    assert!(
        report.additive > 0,
        "the path conversions count as additive work"
    );

    // The rows survived the add-copy-drop-rename.
    let got = store
        .get("Patient", "keep")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(got["name"][0]["extension"][0]["valueString"], "kept");

    // F-85's payoff on an upgraded install: the attach path "" (stored as
    // NULL, M14.39) is now insertable.
    store
        .put(
            &json!({"resourceType": "Patient", "id": "root",
                    "extension": [{"url": "http://x.example/e",
                                   "valueString": "root"}]}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("a root-level extension must store after the conversion");
    let got = store
        .get("Patient", "root")
        .await
        .expect("get")
        .expect("stored");
    assert_eq!(got["extension"][0]["valueString"], "root");

    // Catalog-driven, so idempotent — and a zero here is also the proof
    // the first pass really converted rather than merely counted.
    let again = store.upgrade("new-sum-2", false).await.expect("second");
    assert_eq!(again.additive, 0, "a converted schema reconverts nothing");
}

/// A stored path longer than the bound predates the bound by definition.
/// The conversion refuses by name — and because nothing here is
/// transactional (`M14.35`), the refusal leaves whatever converted before
/// it stand, which a rerun after cleanup completes: the resumability the
/// annex promises, exercised across a real partial failure.
#[tokio::test]
async fn stored_paths_past_the_bound_refuse_the_conversion() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(pre_bound(&full)).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("old-sum").await.expect("init old");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "keep"}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed");
    // A row only a pre-U12a deployment could hold: a 500-character path.
    store
        .exec_raw(
            "INSERT INTO \"R5\".\"patient_ext\" \
             (\"key_hash\", \"rid\", \"path\", \"ords\", \"modifier\", \
              \"ext_ord\", \"url\", \"leaf\", \"v_kind\") VALUES (\
             HEXTORAW('0101010101010101010101010101010101010101010101010101010101010101'), \
             'keep', RPAD('p', 500, 'p'), HEXTORAW('7B7D'), 0, 1, \
             'http://x.example/e', 'valueString', 's')",
        )
        .await
        .expect("plant the over-bound row");

    let store = connect(full).await.expect("creds");
    let err = store
        .upgrade("new-sum", false)
        .await
        .expect_err("an over-bound stored path must refuse the conversion");
    let msg = err.to_string();
    assert!(
        msg.contains("path_bound") && msg.contains("manual migration"),
        "the refusal must name the bound and the remedy: {msg}"
    );

    // Not transactional, but resumable: remove the row and the identical
    // call finishes what the failed one started.
    store
        .exec_raw("DELETE FROM \"R5\".\"patient_ext\" WHERE LENGTH(\"path\") > 384")
        .await
        .expect("remove the offending row");
    let report = store
        .upgrade("new-sum", false)
        .await
        .expect("the interrupted conversion must complete on rerun");
    assert!(report.additive > 0, "the remaining conversions ran");
    assert!(
        store.get("Patient", "keep").await.expect("get").is_some(),
        "the data survived the two-attempt conversion"
    );
}

/// `U12a`: a recorded bound never shrinks in place — a smaller bound is a
/// manual migration, refused before any DDL runs.
#[tokio::test]
async fn narrowing_a_bounded_path_refuses() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init bounded");

    let mut narrower = full;
    for rm in narrower.resources.values_mut() {
        rm.path_bound = 128;
    }
    let store = connect(narrower).await.expect("creds");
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
pub fn with_multiple_birth_moved(full: &RelMap) -> RelMap {
    use fhir_oracle_map::model::{Table, TableKind};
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": true}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed");
    drop(store);

    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "nb",
                    "name": [{"family": "Quiet"}]}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed without multipleBirth");
    drop(store);

    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");
    let report = store
        .upgrade("moved-sum", true)
        .await
        .expect("an empty-source move is an ordinary destructive upgrade");
    assert!(report.additive > 0, "the new table must have been created");
}

/// The same relocation, carried rather than refused (`O10.4c`).
///
/// Pins the contract: the plain upgrade still refuses, the opt-in carries the
/// data, the resource comes back byte-identical, `version_id` survives because
/// a representation change is not a new version, and no history entry is
/// written for it.
///
/// On this engine every DDL statement commits implicitly, so the upgrade is
/// resumable rather than atomic (`M14.40`) and the re-shred commits per
/// resource to match.
#[tokio::test]
async fn reshred_carries_data_across_a_moved_column() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "mb",
                     "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    store
        .put(&doc, &fhir_oracle_store::Audit::default())
        .await
        .expect("seed");
    let before = store
        .history("Patient", "mb")
        .await
        .expect("history before");
    drop(store);

    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");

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
            fhir_oracle_store::UpgradeOpts {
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(with_multiple_birth_moved(&full)).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("moved-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_oracle_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    drop(store);

    let store = connect(full).await.expect("credentials vanished mid-test");
    let err = store
        .upgrade("full-sum", true)
        .await
        .expect_err("the move holds data; the plain upgrade must refuse");
    assert!(err.to_string().contains("moved column"), "got: {err}");
    let opts = fhir_oracle_store::UpgradeOpts {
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
    let full = sampled(&["Patient"]);
    let moved = with_multiple_birth_moved(&full);
    let Some(store) = connect(full).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let twin = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    let single = json!({"resourceType": "Patient", "id": "none", "active": true});
    for doc in [&twin, &single] {
        let audit = fhir_oracle_store::Audit::default();
        store.put(doc, &audit).await.expect("seed");
    }
    store
        .exec_raw("ALTER TABLE \"R5\".\"patient\" MODIFY (\"multiple_birth_boolean\" DEFAULT 1)")
        .await
        .expect("default");
    drop(store);

    let store = connect(moved).await.expect("credentials vanished mid-test");
    let opts = fhir_oracle_store::UpgradeOpts {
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
        .exec_raw("ALTER TABLE \"R5\".\"patient\" MODIFY (\"multiple_birth_boolean\" DEFAULT NULL)")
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Patient", "id": "mb",
                    "multipleBirthBoolean": false}),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("seed");
    drop(store);

    let opts = fhir_oracle_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");
    let first = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("first upgrade");
    assert_eq!(first.reshredded, 1);
    drop(store);

    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");
    let second = store
        .upgrade_with("moved-sum", opts)
        .await
        .expect("second upgrade");
    assert_eq!(second.reshredded, 0, "nothing left to carry");
}

/// O10.4d: the re-shred must lock a resource before reading it. Read first, and a
/// write that lands in between is overwritten with the older content under the
/// newer version, which the byte-identical check cannot see.
///
/// A second connection locks the last resource while the re-shred works through
/// the earlier ones, changes it, holds the lock, then commits.
#[tokio::test]
async fn a_reshred_reads_a_resource_only_after_locking_it() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for id in (0..40)
        .map(|i| format!("a{i:02}"))
        .chain(["zz".to_string()])
    {
        store
            .put(
                &json!({"resourceType": "Patient", "id": id, "multipleBirthBoolean": true}),
                &fhir_oracle_store::Audit::default(),
            )
            .await
            .expect("seed");
    }
    drop(store);

    let moved = with_multiple_birth_moved(&full);
    let store = connect(moved.clone()).await.expect("credentials");
    let probe = connect(moved.clone()).await.expect("credentials");
    let writer = connect(moved).await.expect("credentials");
    let upgrade = tokio::spawn(async move {
        store
            .upgrade_with(
                "moved-sum",
                fhir_oracle_store::UpgradeOpts {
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

    // One block, so one session holds the row lock until it commits.
    writer
        .exec_raw(
            "DECLARE carried NUMBER; \
             BEGIN \
               UPDATE \"R5\".\"patient\" SET \"multiple_birth_boolean\" = 0 WHERE \"id\" = 'zz'; \
               IF SQL%ROWCOUNT <> 1 THEN RAISE_APPLICATION_ERROR(-20001, 'too late'); END IF; \
               LOOP \
                 SELECT COUNT(*) INTO carried FROM \"R5\".\"patient_multiple_birth_moved\"; \
                 EXIT WHEN carried >= 40; \
                 DBMS_SESSION.SLEEP(0.1); \
               END LOOP; \
               DBMS_SESSION.SLEEP(3); \
               COMMIT; \
             END;",
        )
        .await
        .expect("write");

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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for doc in [
        json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true}),
        json!({"resourceType": "Patient", "id": "nb", "name": [{"family": "Quiet"}]}),
    ] {
        store
            .put(&doc, &fhir_oracle_store::Audit::default())
            .await
            .expect("seed");
    }
    drop(store);
    let store = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials");
    let report = store
        .upgrade_with(
            "moved-sum",
            fhir_oracle_store::UpgradeOpts {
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
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    for id in (0..40)
        .map(|i| format!("a{i:02}"))
        .chain(["zz".to_string()])
    {
        let doc = json!({"resourceType": "Patient", "id": id, "multipleBirthBoolean": true});
        store
            .put(&doc, &fhir_oracle_store::Audit::default())
            .await
            .expect("seed");
    }
    drop(store);
    let moved = with_multiple_birth_moved(&full);
    let store = connect(moved.clone()).await.expect("credentials");
    let probe = connect(moved).await.expect("credentials");
    let upgrade = tokio::spawn(async move {
        store
            .upgrade_with(
                "moved-sum",
                fhir_oracle_store::UpgradeOpts {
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
        .put(&newer, &fhir_oracle_store::Audit::default())
        .await
        .expect("write");

    let report = upgrade.await.expect("join").expect("upgrade");
    // 41 would mean the write came after the upgrade had passed, or was rewritten.
    assert_eq!(report.reshredded, 40);
    let got = probe.get("Patient", "zz").await.expect("get").expect("zz");
    assert_eq!(got["multipleBirthBoolean"], false, "the write was undone");
}

/// F-132: a failed `FOR UPDATE` row lock during a re-shred upgrade must fail
/// the upgrade rather than reading like a disappeared resource.
#[tokio::test]
async fn a_failed_reshred_lock_stops_the_upgrade() {
    let full = sampled(&["Patient"]);
    let Some(store) = connect(full.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("full-sum").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "lock-err", "multipleBirthBoolean": true});
    store
        .put(&doc, &fhir_oracle_store::Audit::default())
        .await
        .expect("seed");
    store
        .exec_raw("ALTER TABLE \"R5\".\"patient\" RENAME COLUMN \"last_updated\" TO \"moved_lu\"")
        .await
        .expect("rename last_updated");
    drop(store);

    let moved = connect(with_multiple_birth_moved(&full))
        .await
        .expect("credentials vanished mid-test");
    let err = moved
        .upgrade_with(
            "moved-sum",
            fhir_oracle_store::UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await;
    assert!(
        err.is_err(),
        "re-shred FOR UPDATE failure must propagate: {err:?}"
    );
    moved.drop_schema().await.expect("drop");
}

/// R4 InsurancePlan used to index only the name (for `phonetic`). The
/// `name | alias` union adds string search to existing child rows (O10.4a).
#[tokio::test]
async fn insurance_plan_upgrade_indexes_existing_aliases() {
    let Some(_) = crate::live::creds() else {
        return;
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-oracle-map/assets/fhir-oracle-relmap-r4.json.gz");
    let mut full = RelMap::from_gz_bytes(&std::fs::read(path).expect("R4 asset")).expect("R4 map");
    full.resources.retain(|name, _| name == "InsurancePlan");
    full.schema = "R5".into();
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

    let store = connect(old).await.expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("install");
    let doc = json!({"resourceType":"InsurancePlan","id":"plan","status":"active",
        "name":"Étoile", "alias":["Lune", "Océan Bleu", "Océan Bleu "]});
    store
        .put(&doc, &fhir_oracle_store::Audit::default())
        .await
        .expect("write");
    drop(store);

    let store = connect(full).await.expect("connect");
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
    assert_eq!(
        crate::live::scalar(
            r#"SELECT TO_CHAR(COUNT(*)) FROM "insurance_plan_alias"
           WHERE "value_idx" = "value_norm" AND "value_h" IS NOT NULL"#
        ),
        "3"
    );
    assert_eq!(report.folded, 3);
    assert_eq!(store.upgrade("new", false).await.expect("rerun").folded, 0);
    store.drop_schema().await.expect("drop");
}

/// Upgrading a schema that adds standalone adjunct columns (no `_norm` pair,
/// such as `Token` digest-only or `Uri` bounded+digest) and an empty-folding
/// string (`"\u{0301}"`) must backfill them so pre-existing rows match and
/// rerunning reports zero work (`O10.4a`, `U1a`, `U4a`).
#[tokio::test]
async fn upgrade_backfills_standalone_adjuncts_and_empty_fold_digests() {
    let Some(_) = crate::live::creds() else {
        return;
    };
    let mut full = sampled(&["Patient"]);
    let mut old = full.clone();
    let pat = old.resources.get_mut("Patient").expect("Patient");
    // Strip `gender` digest adjunct (standalone Token, no `_norm`) and
    // `name.family` norm + adjuncts to simulate pre-existing rows.
    let base = &mut pat.tables[0];
    let removed_base: Vec<String> = base
        .adjunct_cols
        .iter()
        .filter(|a| a.source == "gender")
        .flat_map(|a| a.bounded.iter().chain(a.digest.iter()).cloned())
        .collect();
    assert!(
        !removed_base.is_empty(),
        "Patient.gender must have digest adjunct"
    );
    base.cols.retain(|c| !removed_base.contains(&c.name));
    base.adjunct_cols.retain(|a| a.source != "gender");
    let name_t = pat
        .tables
        .iter_mut()
        .find(|t| t.path == "Patient.name")
        .expect("Patient.name");
    let removed_name: Vec<String> = name_t
        .norm_cols
        .iter()
        .filter(|(s, _)| s == "family")
        .map(|(_, d)| d.clone())
        .chain(
            name_t
                .adjunct_cols
                .iter()
                .filter(|a| a.source == "family")
                .flat_map(|a| a.bounded.iter().chain(a.digest.iter()).cloned()),
        )
        .collect();
    name_t.cols.retain(|c| !removed_name.contains(&c.name));
    name_t.norm_cols.retain(|(s, _)| s != "family");
    name_t.adjunct_cols.retain(|a| a.source != "family");
    pat.search
        .retain(|s| !matches!(s.code.as_str(), "gender" | "family" | "name" | "phonetic"));

    let store = connect(old).await.expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("old").await.expect("install");
    store
        .put(
            &json!({
                "resourceType": "Patient",
                "id": "p-adj",
                "gender": "female",
                "name": [{"family": "\u{0301}"}]
            }),
            &fhir_oracle_store::Audit::default(),
        )
        .await
        .expect("put");
    drop(store);

    full.resources.retain(|k, _| k == "Patient");
    let store = connect(full).await.expect("connect full");
    let report = store.upgrade("new", false).await.expect("upgrade");
    assert_eq!(report.destructive, 0);
    // 1 standalone `gender` digest + 1 empty-fold `family` digest = 2.
    assert_eq!(
        report.folded, 2,
        "expected both gender and empty-fold family digests backfilled"
    );
    assert_eq!(
        store
            .search("Patient", &[("gender".into(), "female".into())], 10, 0)
            .await
            .expect("search gender"),
        ["p-adj"]
    );
    assert_eq!(
        store
            .search(
                "Patient",
                &[("family:exact".into(), "\u{0301}".into())],
                10,
                0
            )
            .await
            .expect("search exact combining mark"),
        ["p-adj"]
    );
    assert_eq!(store.backfill_norm().await.expect("rerun backfill"), 0);
    store.drop_schema().await.expect("drop");
}
