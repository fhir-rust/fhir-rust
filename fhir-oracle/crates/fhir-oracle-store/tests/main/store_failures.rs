//! What the store says when it cannot do what was asked, and searches on maps
//! and values the other suites do not reach (**F-212**).

use std::sync::{Arc, Mutex};

use fhir_oracle_map::ddl::search_index_gaps;
use fhir_oracle_map::model::{RelMap, TargetKind};
use fhir_oracle_store::{Audit, StoreError, UpgradeOpts};
use serde_json::{Value, json};

use crate::live::{connect, ids, installed, put, refusal, sampled};
use crate::upgrade::with_multiple_birth_moved;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The error's text, which must contain `says`.
fn fails<T: std::fmt::Debug>(result: Result<T, StoreError>, says: &str) -> String {
    let text = result.expect_err(says).to_string();
    assert!(text.contains(says), "{says}: {text}");
    text
}

/// A server asks before it mounts a schema, and a checkpoint that cannot be
/// taken must not stop it, so the log is the only place that says so.
#[tokio::test]
async fn a_schema_that_is_not_installed_is_named_and_logged() {
    let Some(store) = connect(sampled(&["Patient"])).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    fails(
        store.search_ready().await,
        "schema R5 is not installed; run `init`",
    );

    let log = Log::default();
    let writer = log.clone();
    let guard = crate::redaction::capture_log(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    store.emit_checkpoint("at-startup").await;
    drop(guard);
    // Oracle's message has a line break in it.
    let text = String::from_utf8(log.0.lock().expect("log").clone()).expect("utf-8");
    for says in [
        "ERROR audit_checkpoint",
        "chain checkpoint failed",
        "reason=at-startup",
    ] {
        assert!(text.contains(says), "{says}: {text}");
    }
}

/// Oracle commits each DDL statement, so a failed install says how far it got.
#[tokio::test]
async fn an_install_that_meets_a_table_in_its_way_says_where_it_stopped() {
    let Some(store) = connect(sampled(&["Patient"])).await else {
        return;
    };
    store.drop_schema().await.expect("drop");
    store
        .exec_raw("CREATE TABLE \"R5\".\"patient\" (\"x\" NUMBER)")
        .await
        .expect("in the way");
    let text = fails(store.init("sum").await, "init: statement ");
    assert!(
        text.contains("ORA-00955") && text.contains("\"patient\""),
        "{text}"
    );
    assert_eq!(store.installed_checksum().await.expect("checksum"), None);
    store.drop_schema().await.expect("drop");
}

/// A fold version that is not a number is refused before anything is changed.
#[tokio::test]
async fn an_unreadable_fold_version_is_named() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    store
        .exec_raw(
            "UPDATE \"R5\".\"fhir_oracle_meta\" SET \"value\" = 'new' \
             WHERE \"key\" = 'fold_version'",
        )
        .await
        .expect("damage");
    let says = "schema R5: fold_version is not a number";
    fails(store.search_ready().await, says);
    fails(store.upgrade("next", true).await, says);
    let sum = store.installed_checksum().await.expect("checksum");
    assert_eq!(sum.as_deref(), Some("sum"));
}

/// A re-shred it cannot do leaves the data where it was.
#[tokio::test]
async fn an_impossible_reshred_keeps_the_data() {
    let types = ["Patient", "Practitioner"];
    let map = sampled(&types);

    let mut renamed = with_multiple_birth_moved(&map);
    let patient = renamed.resources.get_mut("Patient").expect("Patient");
    patient.tables[0].name = "patient_v2".into();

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

    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    for (new, says) in [
        (renamed, "base table renamed"),
        (
            without,
            "Patient has moved columns but the new map does not carry",
        ),
    ] {
        let Some(store) = installed(&types).await else {
            return;
        };
        put(&store, &doc).await;
        let new = connect(new).await.expect("creds");
        let opts = UpgradeOpts {
            allow_destructive: true,
            reshred_moved: true,
        };
        fails(new.upgrade_with("next", opts).await, says);
        let sum = store.installed_checksum().await.expect("checksum");
        assert_eq!(sum.as_deref(), Some("sum"), "{says}");
        let got = store.get("Patient", "p").await.expect("get");
        assert_eq!(got.as_ref(), Some(&doc), "{says}");
        new.drop_schema().await.expect("drop");
        store.drop_schema().await.expect("drop");
    }
}

fn value_set(id: &str, url: &str) -> Value {
    json!({"resourceType": "ValueSet", "id": id, "status": "active", "url": url})
}

/// A map need not have the companion columns, or say which types a reference may
/// have. The answers are the same without them.
#[tokio::test]
async fn searches_do_not_depend_on_companion_columns() {
    let types = ["Observation", "ValueSet"];
    let Some(store) = installed(&types).await else {
        return;
    };
    let long = format!("http://example.org/{}", "x".repeat(500));
    for (id, url) in [
        ("a", "http://example.org/vs/a".to_string()),
        ("b", "http://example.org/vsb".to_string()),
        ("long", format!("{long}/1")),
        ("longer", format!("{long}y/1")),
    ] {
        put(&store, &value_set(id, &url)).await;
    }
    for (id, status, focus) in [
        ("a", "final", "Device/d1"),
        ("b", "amended", "Patient/d1"),
        ("c", "final", "Patient/d2"),
    ] {
        let doc = json!({"resourceType": "Observation", "id": id, "status": status,
                         "code": {"text": "x"}, "focus": [{"reference": focus}]});
        put(&store, &doc).await;
    }

    let mut plain: RelMap = sampled(&types);
    for table in plain.resources.values_mut().flat_map(|r| &mut r.tables) {
        table.adjunct_cols.clear();
    }
    let mut untyped = sampled(&types);
    let search = untyped.resources.values_mut().flat_map(|r| &mut r.search);
    for target in search.flat_map(|p| &mut p.targets) {
        if let TargetKind::Reference { types, .. } = &mut target.kind {
            types.clear();
        }
    }
    let plain = connect(plain).await.expect("creds");
    let untyped = connect(untyped).await.expect("creds");
    for s in [&store, &plain, &untyped] {
        for (name, value, want) in [
            ("url", "http://example.org/vs/a", &["a"][..]),
            ("url:below", "http://example.org/vs", &["a"]),
            ("url:below", "http://example.org/vs/", &["a"]),
            ("url:below", &long, &["long"]),
            ("url:below", &format!("{long}/"), &["long"]),
        ] {
            let found = ids(s, "ValueSet", &[(name, value)]).await;
            assert_eq!(found, want, "{name}={value}");
        }
        for (name, value, want) in [("focus", "d1", ["a", "b"]), ("status", "final", ["a", "c"])] {
            let found = ids(s, "Observation", &[(name, value)]).await;
            assert_eq!(found, want, "{name}={value}");
        }
    }
    store.drop_schema().await.expect("drop");
}

/// A long value is compared in pieces, which must not split a character. A
/// folded search past the folded column's width is refused, not cut short.
#[tokio::test]
async fn long_strings_are_found_exactly_and_refused_folded() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    // Two bytes each after the first, so byte 3000 is inside a character.
    let name = format!("a{}", "\u{e9}".repeat(1600));
    for (id, family) in [("same", name.clone()), ("other", format!("{name}x"))] {
        let doc = json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]});
        store.put(&doc, &Audit::default()).await.expect("put");
    }
    let found = ids(&store, "Patient", &[("family:exact", name.as_str())]).await;
    assert_eq!(found, ["same"]);
    for param in ["family", "family:contains"] {
        let why = refusal(&store, "Patient", &[(param, name.as_str())]).await;
        assert!(why.contains("use :exact"), "{param}: {why}");
    }
    store.drop_schema().await.expect("drop");
}

/// O10.4c: a re-shred reads each resource back and compares it before any old
/// column is dropped. A trigger changes a name as it is rewritten, standing for
/// any fault that would lose data: the old shape and the data must survive.
#[tokio::test]
async fn a_reshred_that_reads_back_differently_is_undone() {
    let map = sampled(&["Patient"]);
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    put(&store, &doc).await;
    store
        .exec_raw(
            "CREATE TRIGGER \"R5\".\"garble\" BEFORE INSERT ON \"R5\".\"patient_name\" \
             FOR EACH ROW BEGIN :NEW.\"family\" := 'changed'; END;",
        )
        .await
        .expect("trigger");
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let new = connect(with_multiple_birth_moved(&map))
        .await
        .expect("creds");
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
    new.drop_schema().await.expect("drop");
    store.drop_schema().await.expect("drop");
}

/// M14.32: a search target with no index is enumerable, and R5 has none.
#[test]
fn every_r5_search_target_has_an_index() {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    for (name, rm) in &map.resources {
        assert_eq!(search_index_gaps(rm), Vec::<String>::new(), "{name}");
    }
    // Without its companion columns, a text column cannot be indexed.
    let patient = map.resources.get_mut("Patient").expect("Patient");
    for table in &mut patient.tables {
        table.adjunct_cols.clear();
    }
    let gaps = search_index_gaps(patient);
    assert!(gaps.iter().any(|g| g == "patient:gender"), "{gaps:?}");
}
