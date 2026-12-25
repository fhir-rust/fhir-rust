//! What re-signing vouches for, and the checkpoint after an erasure (`M3.16c`,
//! `M3.16d`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fhir_mariadb_store::Audit;
use fhir_mariadb_store::chain::{ChainKey, KeyRing, ResignPolicy};
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::ssl::SslMode;
use mysql_async::prelude::Queryable;
use serde_json::json;

use crate::support::{connect, installed, one_connection_dsn, put, raw, sampled, scalar};

fn key(id: &str, byte: &str) -> ChainKey {
    ChainKey::from_hex(id, &byte.repeat(32)).expect("test key")
}

fn patient(id: &str) -> serde_json::Value {
    json!({"resourceType": "Patient", "id": id, "active": true})
}

fn countersigned(schema: &str) -> String {
    format!("SELECT COUNT(*) FROM `{schema}`.`fhir_mariadb_countersign`")
}

#[tokio::test]
async fn resigning_refuses_rows_no_held_key_vouches_for_until_they_are_accepted() {
    let map = sampled("fhir_mariadb_pol_counts", &["Patient"]);
    let Some(unkeyed) = installed(&map).await else {
        return;
    };
    // Two rows from before keying, one under a key that is then lost, one under
    // the key still held.
    put(&unkeyed, patient("a")).await;
    put(&unkeyed, patient("b")).await;
    let lost = connect(&map)
        .await
        .with_chain_keys(KeyRing::new(vec![key("lost", "11")]));
    put(&lost, patient("c")).await;
    let store = connect(&map)
        .await
        .with_chain_keys(KeyRing::new(vec![key("held", "22")]));
    put(&store, patient("d")).await;
    assert!(store.verify_audit().await.expect("verify").is_empty());

    let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
        absent,
        unverifiable,
    };
    for policy in [
        ResignPolicy::Strict,
        accept(1, 1),
        accept(3, 1),
        accept(2, 0),
    ] {
        let msg = store
            .resign_history(&Audit::default(), "test", policy)
            .await
            .expect_err("refused")
            .to_string();
        assert!(
            msg.contains("2 row(s) without a tag") && msg.contains("1 signed by"),
            "{policy:?}: {msg}"
        );
        assert_eq!(scalar(&countersigned(&map.schema)).await, 0, "{policy:?}");
    }
    let signed = store
        .resign_history(&Audit::default(), "test", accept(2, 1))
        .await
        .expect("the exact counts");
    assert_eq!(signed, 4);
    // Every row is vouched for now, so nothing needs accepting.
    let again = store
        .resign_history(&Audit::default(), "test", ResignPolicy::Strict)
        .await
        .expect("strict");
    assert_eq!(again, 4);
    store.drop_schema().await.expect("drop");
}

/// Only what was verified is signed: a row that arrives while the signatures are
/// being written is left alone.
#[tokio::test]
async fn a_row_written_during_resigning_is_not_signed() {
    let map = sampled("fhir_mariadb_pol_race", &["Patient"]);
    let Some(plain) = installed(&map).await else {
        return;
    };
    let ring = KeyRing::new(vec![key("held", "22")]);
    let store = Arc::new(connect(&map).await.with_chain_keys(ring));
    put(&store, patient("a")).await;

    // Holds up the first signature, after verification.
    let mut holder = raw().await;
    holder.query_drop("BEGIN").await.expect("begin");
    holder
        .query_drop(format!(
            "SELECT * FROM `{}`.`fhir_mariadb_countersign` FOR UPDATE",
            map.schema
        ))
        .await
        .expect("hold");
    let resign = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .resign_history(&Audit::default(), "test", ResignPolicy::Strict)
                .await
        }
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!resign.is_finished(), "nothing held it up");
    put(&plain, patient("b")).await;
    holder.query_drop("ROLLBACK").await.expect("release");

    assert_eq!(resign.await.expect("join").expect("resign"), 1);
    assert_eq!(scalar(&countersigned(&map.schema)).await, 1);
    store
        .resign_history(&Audit::default(), "test", ResignPolicy::Strict)
        .await
        .expect_err("the new row has no tag");
    store.drop_schema().await.expect("drop");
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

/// `M3.16c`: every erasure is followed by a checkpoint, a pool of one connection
/// is enough for it, and it does not verify the whole of history again.
#[tokio::test]
async fn a_purge_with_one_connection_logs_its_checkpoint() {
    let map = sampled("fhir_mariadb_pol_one", &["Patient"]);
    let Some(plain) = installed(&map).await else {
        return;
    };
    for id in ["gone", "live"] {
        put(&plain, patient(id)).await;
    }
    plain
        .delete("Patient", "gone", &Audit::default())
        .await
        .expect("delete");
    let store = MariaDbStore::connect_with(
        &one_connection_dsn(),
        plain.map().clone(),
        SslMode::Disabled,
    )
    .await
    .expect("connect")
    .with_chain_keys(KeyRing::new(vec![key("held", "22")]));

    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let guard = crate::redaction::capture_log(subscriber);
    let limit = Duration::from_secs(60);
    for id in ["gone", "live"] {
        let audit = Audit::default();
        let report = tokio::time::timeout(limit, store.purge("Patient", id, &audit))
            .await
            .expect("waited for a second connection")
            .expect("purge");
        assert!(report.existed, "{id}");
    }
    let accept = ResignPolicy::AcceptUnsigned {
        absent: 0,
        unverifiable: 0,
    };
    let audit = Audit::default();
    let resign = store.resign_history(&audit, "test", accept);
    tokio::time::timeout(limit, resign)
        .await
        .expect("waited for a second connection")
        .expect("resign");
    drop(guard);

    let log = String::from_utf8(sink.0.lock().expect("lock").clone()).expect("utf-8");
    let after_purge: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("audit_checkpoint") && l.contains("after-purge"))
        .collect();
    assert_eq!(after_purge.len(), 2, "{log}");
    for line in after_purge {
        assert!(
            line.contains("witness=held:") && line.contains("history not verified"),
            "{line}"
        );
    }
    store.drop_schema().await.expect("drop");
}
