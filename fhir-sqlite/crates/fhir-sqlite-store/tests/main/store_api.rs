//! Parts of the store's public API that no other suite calls (**F-212**).

use std::sync::Arc;
use std::time::{Duration, Instant};

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::{Audit, CondCreate, StoreError};
use serde_json::{Value, json};

fn sampled(types: &[&str]) -> Arc<RelMap> {
    let mut map = RelMap::bundled("r5").expect("bundled R5 map");
    map.resources
        .retain(|name, _| types.contains(&name.as_str()));
    assert_eq!(
        map.resources.len(),
        types.len(),
        "unknown type in {types:?}"
    );
    Arc::new(map)
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("api-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

async fn seeded(name: &str, types: &[&str], docs: &[Value]) -> SqliteStore {
    let store = SqliteStore::open(scratch(name).join("fhir.sqlite"), sampled(types))
        .await
        .expect("open");
    store.init(name).await.expect("init");
    for doc in docs {
        store.put(doc, &Audit::cli()).await.expect("seed");
    }
    store
}

/// `fhir-axum` compares the installed map with its own before serving, so a
/// record it cannot read must be an error, never "not installed".
#[tokio::test]
async fn the_installed_map_is_read_back_or_refused() {
    let dir = scratch("installed-map");
    let map = sampled(&["Observation", "Patient"]);
    let store = SqliteStore::open(dir.join("fhir.sqlite"), Arc::clone(&map))
        .await
        .expect("open");
    assert!(store.installed_map().await.expect("absent").is_none());

    store.init("sum-1").await.expect("init");
    let installed = store.installed_map().await.expect("read");
    let installed = installed.expect("installed");
    assert!(installed.resources.keys().eq(map.resources.keys()));

    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let db = rusqlite::Connection::open(file).expect("open the schema file");
    for (value, says) in [
        ("zz", "bad hex asset"),
        ("00", "stored map asset unreadable"),
    ] {
        let sql = "UPDATE fhir_sqlite_meta SET value = ?1 WHERE key = 'map_asset'";
        assert_eq!(db.execute(sql, [value]).expect("damage"), 1);
        let e = store.installed_map().await.expect_err(value).to_string();
        assert!(e.contains(says), "{e}");
    }
    let sql = "DELETE FROM fhir_sqlite_meta WHERE key = 'map_asset'";
    db.execute(sql, []).expect("remove");
    assert!(store.installed_map().await.expect("no record").is_none());
}

/// A server sets less than its request timeout, so the wait must end when it
/// says and not after the default 30 seconds.
#[tokio::test]
async fn a_write_gives_up_when_the_busy_timeout_ends() {
    let dir = scratch("busy");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), sampled(&["Patient"]))
        .await
        .expect("open");
    store.init("busy").await.expect("init");
    let patient = json!({"resourceType": "Patient", "id": "p"});
    store.put(&patient, &Audit::cli()).await.expect("put");

    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let other = rusqlite::Connection::open(file).expect("open the schema file");
    other.execute_batch("BEGIN IMMEDIATE").expect("write lock");
    store
        .set_busy_timeout(Duration::from_millis(50))
        .await
        .expect("set");
    let started = Instant::now();
    let e = store.put(&patient, &Audit::cli()).await.expect_err("busy");
    assert!(e.to_string().contains("database is locked"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(20));

    other.execute_batch("ROLLBACK").expect("release");
    store
        .put(&patient, &Audit::cli())
        .await
        .expect("free again");
}

#[tokio::test]
async fn unknown_types_are_refused_and_nothing_asked_is_nothing_found() {
    let store = seeded("unknown-type", &["Patient"], &[]).await;
    assert!(store.get_all(&[]).await.expect("nothing").is_empty());

    let unknown = |e: StoreError| {
        assert!(
            matches!(&e, StoreError::Unsupported(m) if m == "unknown resource type"),
            "{e}"
        );
    };
    let asked = [("Nope".to_string(), "1".to_string())];
    unknown(store.get_all(&asked).await.expect_err("get_all"));
    let criteria = [("_id".to_string(), "1".to_string())];
    let body = json!({"resourceType": "Nope", "id": "1"});
    unknown(
        store
            .conditional_create_audited("Nope", &criteria, &body, &Audit::cli())
            .await
            .expect_err("conditional create"),
    );
}

/// The criteria are for one type and the body is of another: the criteria would go
/// on matching nothing, and every repetition would create one more (`H5.4g`).
#[tokio::test]
async fn a_conditional_create_refuses_a_resource_of_another_type() {
    let store = seeded("cond-type", &["Organization", "Patient"], &[]).await;
    let audit = Audit::cli();
    let body = json!({"resourceType": "Organization", "id": "o", "name": "F1"});
    let criteria = [("family".to_string(), "F1".to_string())];
    let create = async || {
        store
            .conditional_create_audited("Patient", &criteria, &body, &audit)
            .await
    };
    let refused = create().await;
    assert!(
        matches!(refused, Err(StoreError::Unsupported(_))),
        "{refused:?}"
    );
    let history = store.history("Organization", "o").await.expect("history");
    assert!(history.is_empty());
    // With a match nothing is written, so the body does not matter.
    let patient = json!({"resourceType": "Patient", "id": "a", "name": [{"family": "F1"}]});
    store.put(&patient, &audit).await.expect("put");
    let existing = create().await.expect("existing");
    assert!(matches!(existing, CondCreate::Existing(id) if id == "a"));
}

/// `patient` and `subject` read the same element, but `patient` is limited to
/// one type: another type's id is neither included nor searched.
#[tokio::test]
async fn a_reference_parameter_leaves_out_other_target_types() {
    let observation = |id: &str, subject: &str| {
        json!({
            "resourceType": "Observation", "id": id, "status": "final",
            "code": {"text": "x"}, "subject": {"reference": subject}
        })
    };
    let store = seeded(
        "target-types",
        &["Device", "Observation", "Patient"],
        &[
            json!({"resourceType": "Patient", "id": "same"}),
            json!({"resourceType": "Device", "id": "same", "status": "active"}),
            observation("of-patient", "Patient/same"),
            observation("of-device", "Device/same"),
        ],
    )
    .await;
    let sources = ["of-patient".to_string(), "of-device".to_string()];
    let refs = |param| store.refs_of("Observation", &sources, param);
    let of = |t: &str| (t.to_string(), "same".to_string());
    let mut all = refs("subject").await.expect("subject");
    all.sort();
    assert_eq!(all, [of("Device"), of("Patient")]);
    assert_eq!(refs("patient").await.expect("patient"), [of("Patient")]);

    let found = async |name: &str| {
        let query = [(name.to_string(), "active".to_string())];
        store.search("Observation", &query, 10, 0).await
    };
    assert_eq!(
        found("subject:Device.status").await.expect("subject"),
        ["of-device"]
    );
    assert!(
        found("patient:Device.status")
            .await
            .expect("patient")
            .is_empty()
    );
}

#[tokio::test]
async fn less_common_search_forms_are_answered_or_refused() {
    let store = seeded(
        "search-forms",
        &["Patient", "ValueSet"],
        &[
            json!({"resourceType": "Patient", "id": "on", "active": true}),
            json!({"resourceType": "Patient", "id": "off", "active": false}),
            json!({"resourceType": "ValueSet", "id": "in", "status": "active",
                   "url": "http://example.org/vs/a"}),
            json!({"resourceType": "ValueSet", "id": "out", "status": "active",
                   "url": "http://example.org/vsx"}),
        ],
    )
    .await;
    let search = async |rtype: &str, name: &str, value: &str| {
        let query = [(name.to_string(), value.to_string())];
        store.search(rtype, &query, 10, 0).await
    };
    for (rtype, name, value, want) in [
        // An empty system asks for a code without one, which a boolean is.
        ("Patient", "active", "|true", vec!["on"]),
        ("Patient", "active", "http://example.org|true", vec![]),
        ("Patient", "_lastUpdated", "lt2000", vec![]),
        (
            "ValueSet",
            "url:below",
            "http://example.org/vs/",
            vec!["in"],
        ),
        ("ValueSet", "url:below", "http://example.org/vs", vec!["in"]),
    ] {
        let found = search(rtype, name, value).await.expect(value);
        assert_eq!(found, want, "{name}={value}");
    }
    let mut recent = search("Patient", "_lastUpdated", "gt2000")
        .await
        .expect("gt");
    recent.sort();
    assert_eq!(recent, ["off", "on"]);

    for (rtype, name) in [
        ("Patient", "_id:exact"),
        ("Patient", "_lastUpdated.year"),
        ("ValueSet", "url:sideways"),
    ] {
        let e = search(rtype, name, "x").await.expect_err(name);
        assert!(matches!(e, StoreError::Unsupported(_)), "{name}: {e}");
    }
}

/// Everything logged on this thread, as text.
#[derive(Clone, Default)]
struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A checkpoint that cannot be taken must not stop a server, so the log is the
/// only place that says so.
#[tokio::test]
async fn a_witness_that_cannot_be_taken_is_logged_as_an_error() {
    let store = SqliteStore::open(
        scratch("no-witness").join("fhir.sqlite"),
        sampled(&["Patient"]),
    )
    .await
    .expect("open");
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    store.emit_witness("not-installed").await;
    drop(guard);
    let text = String::from_utf8(log.0.lock().expect("log").clone()).expect("utf-8");
    assert!(text.contains("ERROR audit_checkpoint"), "{text}");
    assert!(text.contains("chain checkpoint failed"), "{text}");
    assert!(text.contains("not-installed"), "{text}");
}

/// A schema file that is not a database is refused each time, left as it was,
/// and let go: with it out of the way, the same store installs.
#[tokio::test]
async fn a_schema_file_that_is_no_database_is_refused_and_let_go() {
    let dir = scratch("not-a-database");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), sampled(&["Patient"]))
        .await
        .expect("open");
    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let text = "This is a text file. ".repeat(100);
    std::fs::write(&file, &text).expect("write");
    for attempt in 1..=2 {
        let e = store.init("sum-1").await.expect_err("init").to_string();
        assert!(e.contains("not a database"), "attempt {attempt}: {e}");
    }
    assert_eq!(std::fs::read_to_string(&file).expect("read"), text);

    std::fs::remove_file(&file).expect("remove");
    store.init("sum-1").await.expect("init");
    let mode: String = rusqlite::Connection::open(&file)
        .and_then(|db| db.query_row("PRAGMA journal_mode", [], |r| r.get(0)))
        .expect("journal mode");
    assert_eq!(mode, "wal");
}

/// Damage to the stored position of a repeated element is an error. Read as
/// "no position", the element would vanish from the resource.
#[tokio::test]
async fn a_damaged_ordinal_is_an_error_and_never_a_missing_element() {
    let dir = scratch("bad-ordinal");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), sampled(&["Patient"]))
        .await
        .expect("open");
    store.init("bad-ordinal").await.expect("init");
    let patient = json!({"resourceType": "Patient", "id": "p", "name": [{"family": "Kept"}]});
    store.put(&patient, &Audit::cli()).await.expect("put");

    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let db = rusqlite::Connection::open(file).expect("open the schema file");
    db.execute_batch("PRAGMA foreign_keys=OFF").expect("pragma");
    let sql = "UPDATE patient_name SET ords = '{x}'";
    assert_eq!(db.execute(sql, []).expect("damage"), 1);
    let e = store.get("Patient", "p").await.expect_err("damaged");
    assert!(e.to_string().contains("bad ords image"), "{e}");
    assert!(!e.to_string().contains("Kept"), "{e}");
}

/// An upgrade works from the recorded map. A damaged record stops it, and the
/// data stays readable.
#[tokio::test]
async fn an_upgrade_from_an_unreadable_record_is_refused() {
    let dir = scratch("bad-record");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), sampled(&["Patient"]))
        .await
        .expect("open");
    store.init("sum-1").await.expect("init");
    let patient = json!({"resourceType": "Patient", "id": "p"});
    store.put(&patient, &Audit::cli()).await.expect("put");

    let file = dir.join(format!("fhir-{}.sqlite", store.schema()));
    let db = rusqlite::Connection::open(file).expect("open the schema file");
    for (value, says) in [
        ("zz", "bad hex asset"),
        ("00", "stored map asset unreadable"),
    ] {
        let sql = "UPDATE fhir_sqlite_meta SET value = ?1 WHERE key = 'map_asset'";
        assert_eq!(db.execute(sql, [value]).expect("damage"), 1);
        let e = store.upgrade("sum-2", true).await.expect_err(value);
        assert!(e.to_string().contains(says), "{e}");
    }
    let installed = store.installed_checksum().await.expect("checksum");
    assert_eq!(installed.as_deref(), Some("sum-1"));
    let kept = store.get("Patient", "p").await.expect("get");
    assert_eq!(kept, Some(patient));
}
