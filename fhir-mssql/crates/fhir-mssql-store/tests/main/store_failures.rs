//! What the store says when it cannot do what was asked, or when what is stored
//! is damaged (**F-212**).

use std::sync::Arc;

use fhir_mssql_map::model::{ElemKind, RelMap, TargetKind};
use fhir_mssql_store::chain::{ChainKey, KeyRing};
use fhir_mssql_store::mssql::MsSqlStore;
use fhir_mssql_store::{Audit, StoreError, UpgradeOpts};
use serde_json::{Value, json};

use crate::common;
use crate::redaction::{Captured, capture_log};
use crate::upgrade::with_multiple_birth_moved;

fn sampled(schema: &str, want: &[&str]) -> RelMap {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let mut m = RelMap::from_gz_bytes(&std::fs::read(path).expect("asset")).expect("relmap");
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    m.schema = schema.to_string();
    m
}

async fn connect(map: &RelMap) -> MsSqlStore {
    MsSqlStore::connect(common::dsn().expect("dsn"), Arc::new(map.clone()))
        .await
        .expect("connect")
}

/// A freshly installed schema, or `None` when there is no server.
async fn installed(map: &RelMap) -> Option<MsSqlStore> {
    common::dsn()?;
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    store.init("sum").await.expect("init");
    Some(store)
}

async fn put(store: &MsSqlStore, resource: &Value) {
    let done = store.put(resource, &Audit::default()).await;
    done.unwrap_or_else(|e| panic!("put {resource}: {e}"));
}

async fn sql(store: &MsSqlStore, statement: String) {
    let done = store.exec_raw(&statement).await;
    done.unwrap_or_else(|e| panic!("{statement}: {e}"));
}

/// The error's text, which must contain `says`.
fn fails<T: std::fmt::Debug>(result: Result<T, StoreError>, says: &str) -> String {
    let text = result.expect_err(says).to_string();
    assert!(text.contains(says), "{says}: {text}");
    text
}

async fn find(store: &MsSqlStore, rtype: &str, name: &str, value: &str) -> Vec<String> {
    let q = [(name.to_string(), value.to_string())];
    let found = store.search(rtype, &q, 10, 0).await;
    found.unwrap_or_else(|e| panic!("{name}={value}: {e}"))
}

fn key(id: &str, byte: &str) -> KeyRing {
    KeyRing::new(vec![ChainKey::from_hex(id, &byte.repeat(32)).expect("key")])
}

fn patient(id: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "active": true})
}

/// M3.16c: a checkpoint never stops the server, so its log line is the only
/// place that says whether history was verified, is broken, or could not be read.
#[tokio::test]
async fn a_checkpoint_logs_what_it_found() {
    let schema = "fhir_mssql_f_checkpoint";
    let map = sampled(schema, &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let store = store.with_chain_keys(key("k1", "4f"));
    for id in ["a", "b"] {
        put(&store, &patient(id)).await;
    }

    let sink = Captured::default();
    let writer = sink.clone();
    let guard = capture_log(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    store.emit_checkpoint("clean").await;
    let other = connect(&map).await.with_chain_keys(key("k2", "5e"));
    other.emit_checkpoint("other-key").await;
    sql(
        &store,
        format!("DROP TRIGGER [{schema}].[patient_history_append_only_upd_trg_ix]"),
    )
    .await;
    sql(
        &store,
        format!("UPDATE [{schema}].[patient_history] SET [row_mac] = N'junk' WHERE [id] = N'a'"),
    )
    .await;
    store.emit_checkpoint("bad-tag").await;
    sql(
        &store,
        format!("UPDATE [{schema}].[patient_history] SET [actor] = N'x' WHERE [id] = N'b'"),
    )
    .await;
    store.emit_checkpoint("tampered").await;
    store.drop_schema().await.expect("drop");
    store.emit_checkpoint("absent").await;
    drop(guard);

    let log = sink.text();
    let has = |parts: &[&str]| {
        let found = log.lines().any(|l| parts.iter().all(|p| l.contains(p)));
        assert!(found, "{parts:?} in:\n{log}");
    };
    has(&["INFO", "clean", "witness=", "checkpoint: verified"]);
    has(&["WARN", "Patient", "key_id=k1", "does not hold"]);
    has(&["WARN", "id=a", "row_mac is not"]);
    has(&["ERROR", "tampered", "breaks=", "BREAKS FOUND"]);
    has(&["ERROR", "absent", "checkpoint failed"]);

    let e = fails(store.search_ready().await, "is not installed");
    assert!(e.contains(schema), "{e}");
}

/// The last version number is not wrapped around, and nothing is erased.
#[tokio::test]
async fn an_exhausted_version_counter_refuses_every_write() {
    let schema = "fhir_mssql_f_overflow";
    let Some(store) = installed(&sampled(schema, &["Patient"])).await else {
        return;
    };
    let audit = Audit::default();
    put(&store, &patient("p")).await;
    sql(
        &store,
        format!(
            "INSERT INTO [{schema}].[patient_history] \
             ([id],[version_id],[last_updated],[op],[actor]) \
             VALUES (N'p', 9223372036854775807, SYSUTCDATETIME(), N'U', N'x')"
        ),
    )
    .await;
    let says = "cannot be incremented";
    fails(store.put(&patient("p"), &audit).await, says);
    fails(store.delete("Patient", "p", &audit).await, says);
    fails(store.purge("Patient", "p", &audit).await, says);
    let kept = store.get("Patient", "p").await.expect("get");
    assert_eq!(kept, Some(patient("p")));
    let history = store.history("Patient", "p").await.expect("history");
    assert_eq!(history.len(), 2);
    store.drop_schema().await.expect("drop");
}

/// Damaged content fails the read and says where, rather than being left out.
#[tokio::test]
async fn damaged_rows_fail_the_read() {
    let schema = "fhir_mssql_f_damaged";
    let Some(store) = installed(&sampled(schema, &["Patient"])).await else {
        return;
    };
    let doc = |id: &str| {
        json!({"resourceType": "Patient", "id": id, "multipleBirthInteger": 2,
               "extension": [{"url": "urn:e", "valueString": "x"}],
               "contained": [{"resourceType": "Organization", "id": "o", "name": "O"}]})
    };
    for (id, statement, says) in [
        (
            "contained",
            "UPDATE [S].[patient_contained] SET [resource] = N'{' WHERE [rid] = N'contained'",
            "contained: ",
        ),
        (
            "ords",
            "UPDATE [S].[patient_ext] SET [ords] = 0x78 WHERE [rid] = N'ords'",
            "malformed ords image",
        ),
        (
            "utf8",
            "UPDATE [S].[patient_ext] SET [ords] = 0xFF WHERE [rid] = N'utf8'",
            "not valid UTF-8",
        ),
    ] {
        put(&store, &doc(id)).await;
        sql(&store, statement.replace("[S]", &format!("[{schema}]"))).await;
        fails(store.get("Patient", id).await, says);
    }

    sql(
        &store,
        format!("DROP TRIGGER [{schema}].[patient_history_append_only_upd_trg_ix]"),
    )
    .await;
    sql(
        &store,
        format!("UPDATE [{schema}].[patient_history] SET [resource] = N'{{' WHERE [id] = N'ords'"),
    )
    .await;
    fails(store.history("Patient", "ords").await, "history 1: ");

    // A missing table is an error, not a search that finds nobody.
    sql(&store, format!("DROP TABLE [{schema}].[patient_name]")).await;
    let q = [("family".to_string(), "x".to_string())];
    fails(store.search("Patient", &q, 10, 0).await, "patient_name");
    store.drop_schema().await.expect("drop");
}

/// What the schema records about itself is checked before anything is changed.
#[tokio::test]
async fn damaged_install_records_are_named() {
    let schema = "fhir_mssql_f_meta";
    let map = sampled(schema, &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let before = store.table_count().await.expect("count");
    for (name, value, says) in [
        ("map_asset", "xyz", "bad hex asset"),
        ("map_asset", "00ff", "stored map asset unreadable"),
        ("fold_version", "new", "fold_version is not a number"),
    ] {
        sql(
            &store,
            format!(
                "UPDATE [{schema}].[fhir_mssql_meta] SET [value] = N'{value}' \
                 WHERE [key] = N'{name}'"
            ),
        )
        .await;
        fails(store.upgrade("next", true).await, says);
    }
    fails(store.search_ready().await, "fold_version is not a number");
    assert_eq!(store.table_count().await.expect("count"), before);
    let sum = store.installed_checksum().await.expect("checksum");
    assert_eq!(sum.as_deref(), Some("sum"));
    store.drop_schema().await.expect("drop");
}

/// M14.35: an upgrade is one transaction, so one it cannot finish leaves the
/// schema and the data as they were.
#[tokio::test]
async fn an_impossible_upgrade_changes_nothing() {
    let schema = "fhir_mssql_f_upgrade";
    let map = sampled(schema, &["Patient", "Practitioner"]);
    if common::dsn().is_none() {
        return;
    }
    // Left by a run that failed, it would stop the schema being dropped.
    let view = format!("DROP VIEW IF EXISTS [{schema}].[basic]");
    sql(&connect(&map).await, view.clone()).await;
    let store = installed(&map).await.expect("a server");
    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    put(&store, &doc).await;

    let mut renamed = with_multiple_birth_moved(&map);
    let patient = renamed.resources.get_mut("Patient").expect("Patient");
    patient.tables[0].name = "patient_v2".into();

    let mut unfit = with_multiple_birth_moved(&map);
    let patient = unfit.resources.get_mut("Patient").expect("Patient");
    for e in patient.nodes.iter_mut().flat_map(|n| &mut n.elems) {
        if e.json == "multipleBirth" {
            // No longer a choice, so `multipleBirthBoolean` is unknown.
            e.table = None;
            e.kind = ElemKind::Spill;
        }
    }

    // Practitioner now has what Patient had, so its columns read as moved.
    let mut without = map.clone();
    let patient = without.resources.remove("Patient").expect("Patient");
    let target = without.resources.get_mut("Practitioner").expect("kept");
    let target = &mut target.tables[0].cols;
    for col in &patient.tables[0].cols {
        if !target.iter().any(|c| c.name == col.name) {
            target.push(col.clone());
        }
    }

    // A view already has the name of a table the new map adds.
    let more = sampled(schema, &["Patient", "Practitioner", "Basic"]);
    sql(
        &store,
        format!("EXEC('CREATE VIEW [{schema}].[basic] AS SELECT 1 AS [x]')"),
    )
    .await;

    let before = store.table_count().await.expect("count");
    for (new, says) in [
        (renamed, "base table renamed"),
        (unfit, "multipleBirthBoolean"),
        (
            without,
            "Patient has moved columns but the new map does not",
        ),
        (more, "transaction rolled back; schema unchanged"),
    ] {
        let opts = UpgradeOpts {
            allow_destructive: true,
            reshred_moved: true,
        };
        fails(connect(&new).await.upgrade_with("next", opts).await, says);
        assert_eq!(store.table_count().await.expect("count"), before, "{says}");
        let sum = store.installed_checksum().await.expect("checksum");
        assert_eq!(sum.as_deref(), Some("sum"), "{says}");
        let got = store.get("Patient", "p").await.expect("get");
        assert_eq!(got.as_ref(), Some(&doc), "{says}");
    }
    sql(&store, view).await;
    store.drop_schema().await.expect("drop");
}

/// A map need not have the companion columns, or say which types a reference may
/// have. The answers are the same without them.
#[tokio::test]
async fn searches_do_not_depend_on_companion_columns() {
    let map = sampled("fhir_mssql_f_plain", &["Observation", "ValueSet"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let long = format!("http://example.org/{}", "x".repeat(500));
    for (id, url) in [
        ("a", "http://example.org/vs/a".to_string()),
        ("b", "http://example.org/vsb".to_string()),
        ("long", format!("{long}/1")),
        ("longer", format!("{long}y/1")),
    ] {
        put(
            &store,
            &json!({"resourceType": "ValueSet", "id": id, "status": "active", "url": url}),
        )
        .await;
    }
    for (id, focus) in [("a", "Device/d1"), ("b", "Patient/d1"), ("c", "Patient/d2")] {
        put(
            &store,
            &json!({"resourceType": "Observation", "id": id, "status": "final",
                    "code": {"text": "x"}, "focus": [{"reference": focus}]}),
        )
        .await;
    }

    let mut plain = map.clone();
    let mut untyped = map.clone();
    for (m, clear) in [(&mut plain, false), (&mut untyped, true)] {
        for rm in m.resources.values_mut() {
            for table in &mut rm.tables {
                if !clear {
                    table.adjunct_cols.clear();
                }
            }
            for target in rm.search.iter_mut().flat_map(|p| &mut p.targets) {
                if let TargetKind::Reference { types, .. } = &mut target.kind
                    && clear
                {
                    types.clear();
                }
            }
        }
    }
    let (plain, untyped) = (connect(&plain).await, connect(&untyped).await);
    for s in [&store, &plain, &untyped] {
        for (name, value, want) in [
            ("url", "http://example.org/vs/a", &["a"][..]),
            ("url:below", "http://example.org/vs", &["a"]),
            ("url:below", "http://example.org/vs/", &["a"]),
            ("url:below", &long, &["long"]),
            ("url:below", &format!("{long}/"), &["long"]),
        ] {
            assert_eq!(
                find(s, "ValueSet", name, value).await,
                want,
                "{name}={value}"
            );
        }
        assert_eq!(find(s, "Observation", "focus", "d1").await, ["a", "b"]);
    }
    store.drop_schema().await.expect("drop");
}

/// O10.4c: a re-shred reads each resource back and compares it before any old
/// column is dropped. A trigger changes a name as it is rewritten, standing for
/// any fault that would lose data: the old shape and the data must survive.
#[tokio::test]
async fn a_reshred_that_reads_back_differently_is_undone() {
    let schema = "fhir_mssql_f_verify";
    let map = sampled(schema, &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    put(&store, &doc).await;
    sql(
        &store,
        format!(
            "CREATE TRIGGER [{schema}].[garble] ON [{schema}].[patient_name] AFTER INSERT \
             AS UPDATE [{schema}].[patient_name] SET [family] = N'changed'"
        ),
    )
    .await;
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let new = connect(&with_multiple_birth_moved(&map)).await;
    let result = new.upgrade_with("next", opts).await;
    let err = result.expect_err("it differs").to_string();
    assert!(
        err.contains("re-shred verification failed for Patient/p"),
        "{err}"
    );
    let sum = store.installed_checksum().await.expect("checksum");
    assert_eq!(sum.as_deref(), Some("sum"));
    let got = store.get("Patient", "p").await.expect("get");
    assert_eq!(got.as_ref(), Some(&doc));
    store.drop_schema().await.expect("drop");
}
