//! Redaction (spec T11.7, O10.2), ported from the PostgreSQL/SQLite suites.
//!
//! Two promises asserted directly: tracing logs do not carry resource content,
//! and errors from invalid writes or searches describe the rule/parameter
//! without echoing submitted PHI values.
//!
//! `offline_rejected_shreds_and_search_errors_never_echo_or_log_phi` exercises
//! shredding and SQL query construction with no Oracle server required; the live
//! `OracleStore` tests run when Oracle test credentials are configured.

use std::sync::{Arc, Mutex};

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::StoreError;
use fhir_oracle_store::oracle::OracleStore;
use fhir_oracle_store::oracle_search::build_search_sql;
use serde_json::json;

/// A distinctive value planted in synthetic resources. If it appears in a log
/// line or error diagnostic, something is leaking submitted content.
const MARKER: &str = "Zzyzxbergenstein";

fn sampled(schema: &str) -> Arc<RelMap> {
    let mut m = crate::live::sampled(&["Patient"]);
    // Oracle folds an unquoted username to uppercase, and the schema is the
    // user (M14.5): `FHIR_ORACLE_TEST_USER=r5` names schema `R5`.
    m.schema = schema.to_ascii_uppercase();
    Arc::new(m)
}

#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("lock")).into_owned()
    }
}

#[test]
fn offline_rejected_shreds_and_search_errors_never_echo_or_log_phi() {
    let map = &*crate::live::R5;
    let rm = map.resources.get("Patient").expect("Patient in RelMap");

    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = capture_log(subscriber);

    for bad in [
        json!({
            "resourceType": "Patient",
            "id": "redact-offline-1",
            "name": [{"family": MARKER, "notAnElement": MARKER}]
        }),
        json!({
            "resourceType": "Patient",
            "id": "redact-offline-2",
            "birthDate": MARKER
        }),
        json!({
            "resourceType": MARKER,
            "id": "redact-offline-3"
        }),
        json!({
            "resourceType": "Patient",
            "id": "redact-offline-4",
            "_name": [{"id": MARKER}]
        }),
    ] {
        let err = fhir_oracle_map::shred::shred(rm, &bad)
            .expect_err("invalid FHIR payload must be rejected");
        let msg = err.to_string();
        assert!(
            !msg.contains(MARKER),
            "shred error echoed submitted PHI: {msg}"
        );
    }

    for (name, val) in [
        ("active:not", MARKER),
        ("unknownParam", MARKER),
        ("_lastUpdated", MARKER),
        ("birthdate", "ap2026-01-01"),
        ("family:bogus", MARKER),
    ] {
        let err = build_search_sql(
            map,
            rm,
            &[(name.to_string(), val.to_string())],
            10,
            0,
            &[],
            None,
        )
        .map(|_| ())
        .expect_err("unsupported query must refuse");
        let msg = err.to_string();
        assert!(
            !msg.contains(MARKER),
            "search error for {name} echoed submitted PHI: {msg}"
        );
    }

    const SENTINEL: &str = "oracle-offline-redaction-sink-alive";
    tracing::info!(target: "redaction_test", "{SENTINEL}");
    let logged = sink.text();
    assert!(
        logged.contains(SENTINEL),
        "log sink captured nothing; redaction assertion would be vacuous (T11.12)"
    );
    assert!(
        !logged.contains(MARKER),
        "tracing output leaked PHI marker:\n{logged}"
    );
}

/// Give this thread its own subscriber until the guard is dropped.
///
/// `tracing` decides whether a log line is wanted when it is first reached. If
/// that is on another test's thread, which has no subscriber, the line stays off
/// for every thread (F-99). A process-wide subscriber that wants everything, and
/// writes nowhere, prevents that.
pub(crate) fn capture_log(
    subscriber: impl tracing::Subscriber + Send + Sync + 'static,
) -> tracing::subscriber::DefaultGuard {
    static WANT_EVERYTHING: std::sync::Once = std::sync::Once::new();
    WANT_EVERYTHING.call_once(|| {
        let everything = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::set_global_default(everything).expect("the only global subscriber");
    });
    tracing::subscriber::set_default(subscriber)
}

#[tokio::test]
async fn phi_reaches_neither_the_log_nor_the_error() {
    let Some((user, password, connect)) = crate::live::creds() else {
        return;
    };
    let map = sampled(user);
    let store = OracleStore::connect(user, password, connect, map)
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("redaction-checksum").await.expect("init");

    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = capture_log(subscriber);

    let audit = fhir_oracle_store::Audit::default();
    let patient = json!({
        "resourceType": "Patient",
        "id": "redact-1",
        "active": true,
        "name": [{"family": MARKER, "given": [MARKER]}],
        "telecom": [{"system": "phone", "value": "555-0100"}]
    });
    store.put(&patient, &audit).await.expect("create");
    store.get("Patient", "redact-1").await.expect("read");
    store
        .search(
            "Patient",
            &[("family".to_string(), MARKER.to_string())],
            10,
            0,
        )
        .await
        .expect("search");
    store.history("Patient", "redact-1").await.expect("history");
    store
        .delete("Patient", "redact-1", &audit)
        .await
        .expect("delete");
    store.drop_schema().await.expect("drop");

    const SENTINEL: &str = "oracle-redaction-test-sink-alive";
    tracing::info!(target: "redaction_test", "{SENTINEL}");
    let logged = sink.text();
    assert!(
        logged.contains(SENTINEL),
        "log sink captured nothing, so this test proves nothing (T11.12)"
    );
    assert!(
        !logged.contains(MARKER),
        "a log line carried resource content:\n{logged}"
    );
}

#[tokio::test]
async fn a_rejected_write_names_the_path_without_echoing_the_value() {
    let Some((user, password, connect)) = crate::live::creds() else {
        return;
    };
    let map = sampled(user);
    let store = OracleStore::connect(user, password, connect, map)
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("redaction-checksum").await.expect("init");

    let bad = json!({
        "resourceType": "Patient",
        "id": "redact-2",
        "name": [{"family": MARKER, "notAnElement": MARKER}]
    });
    let err = store
        .put(&bad, &fhir_oracle_store::Audit::default())
        .await
        .expect_err("an unknown element must be rejected, never silently dropped");
    let msg = err.to_string();

    assert!(
        msg.contains("notAnElement"),
        "the error should name the offending path: {msg}"
    );
    assert!(
        !msg.contains(MARKER),
        "the error echoed the submitted value: {msg}"
    );
    assert!(
        matches!(err, StoreError::Shred(_)),
        "a rejected resource is a shred error, not a database error: {err:?}"
    );
    store.drop_schema().await.expect("drop");
}

/// An erasure is logged, without the erased id or the reason given for it
/// (`A7.11`, `O10.2`).
#[tokio::test]
async fn an_erasure_logs_neither_the_id_nor_the_reason() {
    let Some((user, password, connect)) = crate::live::creds() else {
        return;
    };
    let map = sampled(user);
    let store = OracleStore::connect(user, password, connect, map)
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("redaction-checksum").await.expect("init");
    let audit = fhir_oracle_store::Audit::default();
    let patient = json!({"resourceType": "Patient", "id": MARKER});
    store.put(&patient, &audit).await.expect("create");

    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = capture_log(subscriber);
    let mut why = audit.clone();
    why.reason = Some(format!("{MARKER} asked for it"));
    let report = store.purge("Patient", MARKER, &why).await.expect("purge");
    assert!(report.existed);

    let logged = sink.text();
    assert!(
        logged.contains("erased a resource and its history"),
        "the erasure is not in the log:\n{logged}"
    );
    assert!(
        !logged.contains(MARKER),
        "a log line carried the erased id or the reason:\n{logged}"
    );
}
