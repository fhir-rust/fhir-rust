//! What an erasure leaves behind (`M3.18`, `M14.36`): nothing in the database
//! files, and a witness in the log (`M3.16c`).

use std::sync::{Arc, Mutex};

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};
use serde_json::{Value, json};

async fn fresh(name: &str) -> (std::path::PathBuf, SqliteStore) {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("erasure-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let mut map = RelMap::bundled("r5").expect("bundled r5");
    map.resources.retain(|t, _| t == "Patient");
    let store = SqliteStore::open(dir.join("fhir.sqlite"), Arc::new(map))
        .await
        .expect("open");
    store.init(name).await.expect("init");
    (dir, store)
}

/// A name that is in one patient's record only.
fn family(n: usize) -> String {
    format!("Quetzalname{n:04}x")
}

fn patient(n: usize, city: &str) -> Value {
    json!({
        "resourceType": "Patient",
        "id": format!("p{n:04}"),
        "name": [{"family": family(n), "given": [format!("{}given", family(n))]}],
        "address": [{"city": city, "line": [format!("{} street", family(n))]}],
        // Long enough for some bodies to spill onto overflow pages.
        "text": {"status": "generated",
                 "div": format!("<div>{}</div>", format!("{} ", family(n)).repeat(n % 7 * 60 + 1))}
    })
}

/// Which of `names` are readable, folded or not, in any file of `dir`.
fn readable(dir: &std::path::Path, names: &[String]) -> Vec<String> {
    let mut bytes = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        bytes.extend(std::fs::read(entry.expect("entry").path()).expect("read file"));
    }
    let text = String::from_utf8_lossy(&bytes).to_lowercase();
    names
        .iter()
        .filter(|name| text.contains(&name.to_lowercase()))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_purge_leaves_nothing_readable_in_the_database_files() {
    const PATIENTS: usize = 120;
    let (dir, store) = fresh("files").await;
    let audit = Audit::cli();
    for city in ["Lisbon", "Bergen"] {
        for n in 0..PATIENTS {
            store.put(&patient(n, city), &audit).await.expect("put");
        }
    }
    let (erased, kept): (Vec<usize>, Vec<usize>) = (0..PATIENTS).partition(|n| n % 5 == 2);
    let names = |of: &[usize]| of.iter().map(|n| family(*n)).collect::<Vec<_>>();
    assert_eq!(readable(&dir, &names(&erased)), names(&erased));

    // One of them had already been deleted.
    store
        .delete("Patient", &format!("p{:04}", erased[0]), &audit)
        .await
        .expect("delete");
    for n in &erased {
        let report = store
            .purge("Patient", &format!("p{n:04}"), &audit)
            .await
            .expect("purge");
        assert!(report.existed, "p{n:04}");
    }
    // While the store is open, so the write-ahead log counts too.
    assert_eq!(readable(&dir, &names(&erased)), Vec::<String>::new());
    assert_eq!(readable(&dir, &names(&kept)), names(&kept));
    drop(store);
    assert_eq!(readable(&dir, &names(&erased)), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An erasure logs the witness and does not walk all history: a break in
/// another patient's chain is for `verify_audit` to find.
#[tokio::test]
async fn a_purge_logs_the_witness_without_verifying_history() {
    use tracing::instrument::WithSubscriber as _;

    let (dir, store) = fresh("witness").await;
    let audit = Audit::cli();
    for n in 0..2 {
        store.put(&patient(n, "Lisbon"), &audit).await.expect("put");
    }
    // Deleted first: erasing what is left of it still needs a witness.
    store
        .delete("Patient", "p0000", &audit)
        .await
        .expect("delete");
    rusqlite::Connection::open(dir.join("fhir-r5.sqlite"))
        .expect("open the schema file")
        .execute_batch(
            "DROP TRIGGER patient_history_append_only_upd_trg_ix; \
             UPDATE patient_history SET actor = 'someone else' WHERE id = 'p0001'",
        )
        .expect("break a chain");
    assert!(!store.verify_audit().await.expect("verify").is_empty());

    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let report = store
        .purge("Patient", "p0000", &audit)
        .with_subscriber(subscriber)
        .await
        .expect("purge");
    assert!(report.existed);
    let logged = String::from_utf8_lossy(&sink.0.lock().expect("lock")).into_owned();
    let witness = store.chain_witness().await.expect("witness");
    assert!(
        logged.contains("audit_checkpoint")
            && logged.contains(&witness)
            && logged.contains("after-purge"),
        "no witness in the log:\n{logged}"
    );
    assert!(
        logged.contains("history not verified") && !logged.contains("BREAKS"),
        "{logged}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
