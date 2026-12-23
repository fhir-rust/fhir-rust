//! `upgrade` against stored state that is damaged, half converted, or larger
//! than one backfill batch.

use fhir_oracle_map::model::{RelMap, TargetKind};
use fhir_oracle_store::oracle::OracleStore;
use serde_json::json;

use crate::live::{connect, ids, installed, put, sampled, scalar};

async fn refused(store: &OracleStore, why: &str) {
    let err = store.upgrade("next", false).await.expect_err(why);
    assert!(err.to_string().contains(why), "{why}: {err}");
}

#[tokio::test]
async fn a_damaged_stored_map_is_refused_with_its_reason() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let set = |value: &str| {
        format!(
            "UPDATE \"R5\".\"fhir_oracle_meta\" SET \"value\" = '{value}' \
             WHERE \"key\" = 'map_asset'"
        )
    };
    for (value, why) in [
        ("zz", "bad hex asset"),
        ("0000", "stored map asset unreadable"),
        ("chunks:many", "bad chunk count"),
        ("chunks:9999", "is missing chunk"),
    ] {
        store.exec_raw(&set(value)).await.expect("damage");
        refused(&store, why).await;
    }
    // None of those refusals recorded anything.
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("sum".to_string())
    );
}

/// The map as generated before folding, as `upgrade.rs` builds it.
fn unfolded(m: &RelMap) -> RelMap {
    let mut m = m.clone();
    for rm in m.resources.values_mut() {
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

/// More rows than one 500-row batch, including a value longer than the folded
/// column: every one is folded, once.
#[tokio::test]
async fn the_backfill_pages_past_one_batch_and_bounds_long_values() {
    let full = sampled(&["Patient"]);
    let Some(old) = connect(unfolded(&full)).await else {
        return;
    };
    old.drop_schema().await.expect("drop");
    old.init("old").await.expect("init");
    let mut given: Vec<String> = (0..520).map(|n| format!("Gïven{n:04}")).collect();
    given.push("Ü".repeat(600));
    put(
        &old,
        &json!({"resourceType": "Patient", "id": "many", "name": [{"given": given}]}),
    )
    .await;

    let store = connect(full).await.expect("creds");
    let report = store.upgrade("new", false).await.expect("upgrade");
    assert_eq!(report.folded, 521);
    for term in ["given0000", "given0519", &"u".repeat(450)] {
        assert_eq!(
            ids(&store, "Patient", &[("given", term)]).await,
            ["many"],
            "{term}"
        );
    }
    assert_eq!(store.backfill_norm().await.expect("again"), 0);
}

fn bounded_path_columns(bound: u32) -> String {
    scalar(&format!(
        "SELECT COUNT(*) FROM user_tab_columns WHERE table_name LIKE 'patient%' \
         AND column_name = 'path' AND data_type = 'VARCHAR2' AND nullable = 'Y' \
         AND char_length = {bound}"
    ))
}

#[tokio::test]
async fn path_columns_are_widened_made_nullable_and_resumed() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let full = sampled(&["Patient"]);
    let bound = full.path_bound();
    assert_eq!(bounded_path_columns(bound), "2", "ext and deep");

    // A NOT NULL path (F-85) on one table, and on the other a run that stopped
    // between DROP and RENAME.
    for sql in [
        "ALTER TABLE \"R5\".\"patient_ext\" MODIFY (\"path\" NOT NULL)",
        "ALTER TABLE \"R5\".\"patient_deep\" RENAME COLUMN \"path\" TO \"path_new\"",
    ] {
        store.exec_raw(sql).await.expect(sql);
    }
    let report = store.upgrade("repair", false).await.expect("repair");
    assert_eq!(report.additive, 2);
    assert_eq!(bounded_path_columns(bound), "2");

    let mut wider = full;
    for rm in wider.resources.values_mut() {
        rm.path_bound = bound + 16;
    }
    let wide = connect(wider).await.expect("creds");
    let report = wide.upgrade("wider", false).await.expect("widen");
    assert_eq!(report.additive, 2);
    assert_eq!(bounded_path_columns(bound + 16), "2");
}

/// A CLOB conversion that stopped after adding `path_new` finishes, keeping
/// the stored paths.
#[tokio::test]
async fn a_half_added_path_column_is_completed() {
    let full = sampled(&["Patient"]);
    let mut legacy = full.clone();
    for rm in legacy.resources.values_mut() {
        rm.path_bound = 0;
    }
    let Some(old) = connect(legacy).await else {
        return;
    };
    old.drop_schema().await.expect("drop");
    old.init("old").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "p",
        "name": [{"family": "F",
                  "extension": [{"url": "http://x.example/e", "valueString": "v"}]}]});
    put(&old, &doc).await;
    old.exec_raw(&format!(
        "ALTER TABLE \"R5\".\"patient_ext\" ADD (\"path_new\" VARCHAR2({} CHAR))",
        full.path_bound()
    ))
    .await
    .expect("half done");

    let store = connect(full.clone()).await.expect("creds");
    store.upgrade("new", false).await.expect("finish");
    assert_eq!(bounded_path_columns(full.path_bound()), "2");
    assert_eq!(store.get("Patient", "p").await.expect("get"), Some(doc));
}

/// Both ways a caller learns that searches would miss resources (`L13`), each
/// naming the remedy.
async fn assert_not_ready(store: &OracleStore, checksum: &str) {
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
    let Some(store) = installed(&["Patient", "ValueSet"]).await else {
        return;
    };
    store
        .search_ready()
        .await
        .expect("a fresh install is ready");
    for doc in [
        json!({"resourceType": "Patient", "id": "greek", "name": [{"family": "ΝΙΚΟΣ"}]}),
        json!({"resourceType": "Patient", "id": "other", "name": [{"family": "Smith"}]}),
        json!({"resourceType": "ValueSet", "id": "v", "status": "active",
               "url": "http://example.org/ΝΙΚΟΣ/a"}),
    ] {
        put(&store, &doc).await;
    }
    // As version 1 left them: a final sigma kept its own form, and no version
    // was recorded.
    for sql in [
        "UPDATE \"R5\".\"patient_name\" SET \"family_norm\" = 'νικος' WHERE \"rid\" = 'greek'",
        "UPDATE \"R5\".\"value_set\" SET \"url_idx\" = 'http://example.org/νικος/a'",
        "DELETE FROM \"R5\".\"fhir_oracle_meta\" WHERE \"key\" = 'fold_version'",
    ] {
        store.exec_raw(sql).await.expect(sql);
    }
    assert_not_ready(&store, "sum").await;
    assert!(
        ids(&store, "Patient", &[("family", "ΝΙΚΟΣ")])
            .await
            .is_empty()
    );

    let report = store.upgrade("sum", false).await.expect("upgrade");
    assert_eq!(report.folded, 2, "one name and one URL");
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("sum").await.expect("init"), 0);
    for (rtype, name, value, want) in [
        ("Patient", "family", "ΝΙΚΟΣ", "greek"),
        ("ValueSet", "url", "http://example.org/ΝΙΚΟΣ/a", "v"),
        ("ValueSet", "url:below", "http://example.org/ΝΙΚΟΣ", "v"),
    ] {
        assert_eq!(ids(&store, rtype, &[(name, value)]).await, [want], "{name}");
    }
    assert_eq!(
        scalar(
            "SELECT TO_CHAR(\"value\") FROM \"R5\".\"fhir_oracle_meta\" \
             WHERE \"key\" = 'fold_version'"
        ),
        fhir_oracle_map::fold::FOLD_VERSION.to_string()
    );
}

/// L13: an upgrade stopped during the backfill has recorded its map, so the
/// checksum alone looks finished. The store says otherwise until a rerun ends.
#[tokio::test]
async fn an_upgrade_stopped_during_the_backfill_is_finished_by_a_rerun() {
    let full = sampled(&["Patient"]);
    let Some(old) = connect(unfolded(&full)).await else {
        return;
    };
    old.drop_schema().await.expect("drop");
    old.init("old").await.expect("init");
    put(
        &old,
        &json!({"resourceType": "Patient", "id": "p", "name": [{"family": "Ámélie"}]}),
    )
    .await;
    old.exec_raw(
        "CREATE OR REPLACE TRIGGER \"R5\".\"stop_backfill\" \
         BEFORE UPDATE ON \"R5\".\"patient_name\" \
         BEGIN RAISE_APPLICATION_ERROR(-20002, 'stopped'); END;",
    )
    .await
    .expect("trigger");

    let store = connect(full).await.expect("credentials");
    let err = store
        .upgrade("new", false)
        .await
        .expect_err("the backfill is stopped");
    assert!(err.to_string().contains("stopped"), "{err}");
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("new".into())
    );
    assert_not_ready(&store, "new").await;

    store
        .exec_raw("DROP TRIGGER \"R5\".\"stop_backfill\"")
        .await
        .expect("drop trigger");
    let report = store.upgrade("new", false).await.expect("rerun");
    assert!(report.folded > 0);
    store.search_ready().await.expect("ready");
    assert_eq!(store.init("new").await.expect("init"), 0);
    assert_eq!(ids(&store, "Patient", &[("family", "amelie")]).await, ["p"]);
}

/// L12a: a fold version this build does not know is refused before anything
/// changes.
#[tokio::test]
async fn an_unknown_fold_version_is_refused_unchanged() {
    let full = sampled(&["Patient"]);
    let Some(old) = connect(unfolded(&full)).await else {
        return;
    };
    old.drop_schema().await.expect("drop");
    old.init("old").await.expect("init");
    old.exec_raw(
        "UPDATE \"R5\".\"fhir_oracle_meta\" SET \"value\" = '99' WHERE \"key\" = 'fold_version'",
    )
    .await
    .expect("a later release");
    let store = connect(full).await.expect("credentials");
    for err in [
        store.search_ready().await.expect_err("search_ready"),
        store.upgrade("new", true).await.expect_err("upgrade"),
    ] {
        assert!(err.to_string().contains("99"), "{err}");
    }
    assert_eq!(
        scalar("SELECT TO_CHAR(COUNT(*)) FROM user_tab_columns WHERE column_name = 'family_norm'"),
        "0",
        "a refused upgrade adds nothing"
    );
}

/// The columns of every table, as the catalogue lists them.
fn catalogue() -> Vec<String> {
    crate::live::raw()
        .query_as::<String>(
            "SELECT table_name || '.' || column_name || ' ' || data_type FROM user_tab_columns \
             ORDER BY 1",
            &[],
        )
        .expect("catalogue")
        .map(|r| r.expect("row"))
        .collect()
}

/// M14.35 (**F-179**): an upgrade stopped before its first drop, and again
/// between two drops, finishes when rerun, with the schema a fresh install has.
#[tokio::test]
async fn an_upgrade_stopped_between_its_drops_is_finished_by_a_rerun() {
    let full = sampled(&["Patient"]);
    let moved = crate::upgrade::with_multiple_birth_moved(&full);
    let Some(store) = connect(moved.clone()).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store.init("moved").await.expect("init");
    let want = catalogue();
    store.drop_schema().await.expect("drop");

    let old = connect(full).await.expect("credentials");
    old.init("old").await.expect("init");
    let doc = json!({"resourceType": "Patient", "id": "mb", "multipleBirthBoolean": true});
    put(&old, &doc).await;
    let opts = fhir_oracle_store::UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let mut stopped = Vec::new();
    for columns_left in [2, 1] {
        store
            .exec_raw(&format!(
                "CREATE OR REPLACE TRIGGER \"R5\".\"stop_drops\" BEFORE ALTER ON SCHEMA \
                 DECLARE n NUMBER; BEGIN \
                   SELECT COUNT(*) INTO n FROM user_tab_columns \
                   WHERE table_name = 'patient' AND column_name LIKE 'multiple_birth%'; \
                   IF ora_dict_obj_name = 'patient' AND n = {columns_left} THEN \
                     RAISE_APPLICATION_ERROR(-20003, 'stopped'); \
                   END IF; \
                 END;"
            ))
            .await
            .expect("trigger");
        stopped.push(store.upgrade_with("moved", opts).await);
    }
    store
        .exec_raw("DROP TRIGGER \"R5\".\"stop_drops\"")
        .await
        .expect("drop trigger");
    for run in stopped {
        let err = run.expect_err("stopped").to_string();
        assert!(err.contains("stopped"), "{err}");
    }

    let report = store.upgrade_with("moved", opts).await.expect("rerun");
    assert_eq!(report.reshredded, 0, "carried by the first attempt");
    assert_eq!(catalogue(), want);
    assert_eq!(store.get("Patient", "mb").await.expect("get"), Some(doc));
    store.search_ready().await.expect("ready");
}
