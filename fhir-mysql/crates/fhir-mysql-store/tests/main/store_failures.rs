//! What the store says when it cannot do what was asked (**F-212**).

use std::sync::{Arc, Mutex};

use fhir_mysql_map::model::TargetKind;
use fhir_mysql_store::{StoreError, UpgradeOpts};
use serde_json::json;

use crate::common;
use crate::support::{connect, ids, installed, params, put, raw, sampled};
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

/// A server asks before it mounts a schema, and a checkpoint that cannot be
/// taken must not stop it, so the log is the only place that says so.
#[tokio::test]
async fn a_schema_that_is_not_installed_is_named_and_logged() {
    if common::dsn().is_none() {
        return;
    }
    let store = connect(&sampled("fhir_mysql_f_absent", &["Patient"])).await;
    store.drop_schema().await.expect("drop");
    let e = store.search_ready().await.expect_err("absent").to_string();
    assert!(
        e.contains("fhir_mysql_f_absent is not installed; run init"),
        "{e}"
    );

    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = crate::redaction::capture_log(subscriber);
    store.emit_checkpoint("full-check").await;
    store.emit_witness("after-start").await;
    drop(guard);
    let text = String::from_utf8(log.0.lock().expect("log").clone()).expect("utf-8");
    for reason in ["full-check", "after-start"] {
        assert!(
            text.lines().any(|l| l.contains("ERROR audit_checkpoint")
                && l.contains("chain checkpoint failed")
                && l.contains(reason)),
            "{text}"
        );
    }
}

/// A new map without the resource whose column moved: there is nowhere to carry
/// the data, so it stays.
#[tokio::test]
async fn a_resource_the_new_map_lacks_is_refused_and_keeps_its_data() {
    let map = sampled("fhir_mysql_f_dropped", &["Patient", "Practitioner"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "active": true});
    put(&store, doc.clone()).await;

    // Practitioner now has what Patient had, so its columns read as moved.
    let mut without = map.clone();
    let patient = without.resources.remove("Patient").expect("Patient");
    let target = &mut without
        .resources
        .get_mut("Practitioner")
        .expect("kept")
        .tables[0]
        .cols;
    for col in &patient.tables[0].cols {
        if !target.iter().any(|c| c.name == col.name) {
            target.push(col.clone());
        }
    }
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let err = connect(&without)
        .await
        .upgrade_with("next", opts)
        .await
        .expect_err("nowhere to carry it");
    let why = "Patient has moved columns but the new map does not carry";
    assert!(err.to_string().contains(why), "{err}");
    let got = store.get("Patient", "p").await.expect("get");
    assert_eq!(got, Some(doc));
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn less_common_search_forms_are_answered_or_refused() {
    let mut map = sampled("fhir_mysql_f_forms", &["Observation", "ValueSet"]);
    let observations = map.resources.get_mut("Observation").expect("Observation");
    let focus = observations.search.iter_mut().find(|p| p.code == "focus");
    for target in &mut focus.expect("focus").targets {
        if let TargetKind::Reference { types, .. } = &mut target.kind {
            types.clear();
        }
    }
    let Some(store) = installed(&map).await else {
        return;
    };
    let observation = |id: &str, focus: &str| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "focus": [{"reference": focus}]})
    };
    put(&store, observation("a", "Device/d1")).await;
    put(&store, observation("b", "Patient/d1")).await;
    put(&store, observation("c", "Patient/d2")).await;
    put(
        &store,
        json!({"resourceType": "ValueSet", "id": "v", "status": "active",
               "url": "http://example.org/vs/a"}),
    )
    .await;

    // The map no longer says what `focus` may be, so an id alone finds every
    // type that has it.
    assert_eq!(
        ids(&store, "Observation", &[("focus", "d1")]).await,
        ["a", "b"]
    );
    for (name, value, says) in [
        ("url:below", "", ":below requires a non-empty URI"),
        ("url:sideways", "x", "unsupported modifier :sideways"),
    ] {
        let found = store
            .search("ValueSet", &params(&[(name, value)]), 10, 0)
            .await;
        let Err(StoreError::Unsupported(m)) = found else {
            panic!("{name}={value}: {found:?}")
        };
        assert!(m.contains(says), "{name}={value}: {m}");
    }
    store.drop_schema().await.expect("drop");
}

/// O10.4c: a re-shred reads each resource back and compares it before any old
/// column is dropped. A trigger changes a name as it is rewritten, standing for
/// any fault that would lose data: the old shape and the data must survive.
#[tokio::test]
async fn a_reshred_that_reads_back_differently_is_undone() {
    use mysql_async::prelude::Queryable;
    let schema = "fhir_mysql_f_verify";
    let map = sampled(schema, &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    put(&store, doc.clone()).await;
    raw()
        .await
        .query_drop(format!(
            "CREATE TRIGGER `{schema}`.garble BEFORE INSERT ON `{schema}`.patient_name \
             FOR EACH ROW SET NEW.family = 'changed'"
        ))
        .await
        .expect("trigger");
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
