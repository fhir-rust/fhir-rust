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
