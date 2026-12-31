//! The public store operations: install probes, writes and their refusals,
//! transactions, reads, history, conditional interactions, the disclosure log,
//! erasure, and the chain's behaviour when tampered with.

use fhir_postgresql_map::model::TableKind;
use fhir_postgresql_store::chain::{ChainKey, KeyRing, ResignPolicy};
use fhir_postgresql_store::{
    AccessRecord, Audit, CondCreate, CondDelete, ResourceStatus, Store, StoreError, TxOp, TxOutcome,
};
use serde_json::{Value, json};

use crate::support::{connect, fresh, params, raw, reduced_map, wait_until_blocked};

const TYPES: &[&str] = &["Patient", "QuestionnaireResponse"];

fn patient(id: &str, family: &str) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]})
}

fn clerk() -> Audit {
    Audit::principal("clerk-7", "header").with_reason(Some("registration".into()))
}

fn key(id: &str, byte: &str) -> ChainKey {
    ChainKey::from_hex(id, &byte.repeat(32)).expect("key")
}

async fn family(store: &Store, id: &str) -> Option<String> {
    let got = store.get("Patient", id).await.expect("get")?;
    Some(
        got.resource["name"][0]["family"]
            .as_str()
            .expect("family")
            .to_string(),
    )
}

#[tokio::test]
async fn install_probes_and_reinstall() {
    let Some(map) = reduced_map("cov_install", TYPES) else {
        return;
    };
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    store.ping().await.expect("ping");
    assert!(!store.installed().await.expect("installed"));
    assert_eq!(store.installed_checksum().await.expect("probe"), None);

    assert!(store.init("sum-1").await.expect("init"));
    assert!(store.installed().await.expect("installed"));
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("sum-1")
    );
    // Same map: a no-op. Different map: refused, and nothing changes.
    assert!(!store.init("sum-1").await.expect("re-init"));
    let err = store.init("sum-2").await.expect_err("different map");
    assert!(err.to_string().contains("different map"), "{err}");
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("sum-1")
    );
}

/// `fhir-axum` compares the installed map with its own before serving, so a
/// record it cannot read must be an error, never "not installed".
#[tokio::test]
async fn the_installed_map_is_read_back_or_refused() {
    let Some(map) = reduced_map("cov_installed_map", TYPES) else {
        return;
    };
    let types: Vec<String> = map.resources.keys().cloned().collect();
    let store = connect(map).await;
    store.drop_schema().await.expect("drop");
    assert!(store.installed_map().await.expect("absent").is_none());

    assert!(store.init("sum-1").await.expect("init"));
    let installed = store.installed_map().await.expect("read");
    let installed = installed.expect("installed");
    assert_eq!(installed.resources.into_keys().collect::<Vec<_>>(), types);

    let db = raw().await;
    let set = |value: &'static str| {
        let sql = "UPDATE \"cov_installed_map\".\"fhir_postgresql_meta\" \
                   SET \"value\" = $1 WHERE \"key\" = 'map_asset'";
        let db = &db;
        async move { assert_eq!(db.execute(sql, &[&value]).await.expect("damage"), 1) }
    };
    for (value, says) in [
        ("zz", "bad hex asset"),
        ("00", "stored map asset unreadable"),
    ] {
        set(value).await;
        let e = store.installed_map().await.expect_err(value).to_string();
        assert!(e.contains(says), "{e}");
    }
    let sql = "DELETE FROM \"cov_installed_map\".\"fhir_postgresql_meta\" \
               WHERE \"key\" = 'map_asset'";
    db.execute(sql, &[]).await.expect("remove");
    assert!(store.installed_map().await.expect("no record").is_none());
}

/// A version number that has reached its end is refused. It never wraps, and a
/// refused write leaves the resource and its history as they were.
#[tokio::test]
async fn a_version_past_the_last_number_is_refused_and_changes_nothing() {
    let Some(store) = fresh("cov_version_end", TYPES).await else {
        return;
    };
    store.put(&patient("p", "Kept")).await.expect("put");
    let db = raw().await;
    db.batch_execute(&format!(
        "SET session_replication_role = replica; SET search_path = cov_version_end; \
         UPDATE patient SET version_id = {0}; UPDATE patient_history SET version_id = {0}",
        i64::MAX
    ))
    .await
    .expect("the last version");

    let refused = |e: StoreError| {
        assert!(e.to_string().contains("version_id overflow"), "{e}");
    };
    refused(store.put(&patient("p", "Lost")).await.expect_err("put"));
    refused(store.delete("Patient", "p").await.expect_err("delete"));
    let audit = Audit::default();
    refused(
        store
            .purge("Patient", "p", &audit)
            .await
            .expect_err("purge"),
    );

    let kept = store.get("Patient", "p").await.expect("get").expect("kept");
    assert_eq!(kept.version_id, i64::MAX);
    assert_eq!(kept.resource["name"][0]["family"], "Kept");
    assert_eq!(
        store.history("Patient", "p").await.expect("history").len(),
        1
    );
}

/// A history row that cannot be read is named. It is not left out, and what it
/// holds is not repeated.
#[tokio::test]
async fn an_unreadable_history_row_is_an_error_that_names_it() {
    let Some(store) = fresh("cov_history_damage", TYPES).await else {
        return;
    };
    store.put(&patient("p", "Whole")).await.expect("put");
    let page = || store.history_page(Some("Patient"), 10, None);
    assert_eq!(page().await.expect("page").len(), 1);
    // Deeper than any reader follows.
    let deep = format!("{}\"SECRET\"{}", "[".repeat(500), "]".repeat(500));
    let db = raw().await;
    db.batch_execute(&format!(
        "SET session_replication_role = replica; \
         UPDATE cov_history_damage.patient_history SET resource = '{deep}'"
    ))
    .await
    .expect("damage");
    let e = page().await.expect_err("damaged").to_string();
    assert!(e.contains("Patient/p/1") && !e.contains("SECRET"), "{e}");
}

#[tokio::test]
async fn unknown_types_and_unusable_resources_are_refused() {
    let Some(store) = fresh("cov_refuse", TYPES).await else {
        return;
    };
    let ids = ["x".to_string()];
    let audit = clerk();
    let errors: Vec<StoreError> = vec![
        store.get("Nope", "x").await.map(drop).expect_err("get"),
        store
            .status("Nope", "x")
            .await
            .map(drop)
            .expect_err("status"),
        store
            .vread("Nope", "x", 1)
            .await
            .map(drop)
            .expect_err("vread"),
        store
            .history("Nope", "x")
            .await
            .map(drop)
            .expect_err("history"),
        store
            .history_page(Some("Nope"), 1, None)
            .await
            .map(drop)
            .expect_err("history_page"),
        store
            .delete("Nope", "x")
            .await
            .map(drop)
            .expect_err("delete"),
        store
            .purge("Nope", "x", &audit)
            .await
            .map(drop)
            .expect_err("purge"),
        store.ids("Nope").await.map(drop).expect_err("ids"),
        store
            .refs_of("Nope", &ids, "subject")
            .await
            .map(drop)
            .expect_err("refs_of"),
        store
            .raw_history_audit("Nope", "x")
            .await
            .map(drop)
            .expect_err("raw_history_audit"),
        store
            .conditional_delete("Nope", &[])
            .await
            .map(drop)
            .expect_err("conditional_delete"),
    ];
    for e in errors {
        assert!(
            matches!(&e, StoreError::Unsupported(m) if m == "unknown resource type"),
            "{e}"
        );
    }

    for (resource, why) in [
        (json!({"id": "x"}), "missing resourceType"),
        (json!({"resourceType": "Patient"}), "resource has no id"),
    ] {
        let err = store.put(&resource).await.expect_err("put");
        assert!(err.to_string().contains(why), "{resource}: {err}");
    }
    let err = store
        .put(&json!({"resourceType": "Nope", "id": "x"}))
        .await
        .expect_err("put");
    assert!(
        matches!(&err, StoreError::Unsupported(m) if m == "unknown resource type"),
        "{err}"
    );
    let err = store
        .put(&json!({"resourceType": "Patient", "id": "x", "notAnElement": 1}))
        .await
        .expect_err("unknown element");
    assert!(matches!(err, StoreError::Shred(_)), "{err}");
    assert!(store.ids("Patient").await.expect("ids").is_empty());
}

#[tokio::test]
async fn versions_transactions_and_reads() {
    let Some(store) = fresh("cov_versions", TYPES).await else {
        return;
    };

    // If-Match: 0 means "must not exist".
    let created = store
        .put_if(&patient("p", "v1"), Some(0))
        .await
        .expect("create");
    assert!(created.created);
    for stale in [0, 7] {
        let err = store
            .put_if(&patient("p", "lost"), Some(stale))
            .await
            .expect_err("stale");
        assert!(
            matches!(err, StoreError::Conflict { expected, found: 1 } if expected == stale),
            "{err}"
        );
    }
    assert_eq!(family(&store, "p").await.as_deref(), Some("v1"));
    let updated = store
        .put_if(&patient("p", "v2"), Some(1))
        .await
        .expect("update");
    assert_eq!((updated.version_id, updated.created), (2, false));

    // A transaction with one failing entry leaves no trace of the others.
    let err = store
        .transact(&[
            TxOp::Put {
                resource: patient("q", "new"),
                expected: None,
            },
            TxOp::Delete {
                rtype: "Patient".into(),
                id: "p".into(),
            },
            TxOp::Put {
                resource: patient("r", "bad"),
                expected: Some(9),
            },
        ])
        .await
        .expect_err("conflict aborts the bundle");
    assert!(matches!(err, StoreError::Conflict { .. }), "{err}");
    assert_eq!(store.ids("Patient").await.expect("ids"), ["p"]);
    assert_eq!(
        store.history("Patient", "p").await.expect("history").len(),
        2
    );

    let out = store
        .transact_audited(
            &[
                TxOp::Put {
                    resource: patient("q", "new"),
                    expected: Some(0),
                },
                TxOp::Delete {
                    rtype: "Patient".into(),
                    id: "p".into(),
                },
                TxOp::Delete {
                    rtype: "Patient".into(),
                    id: "ghost".into(),
                },
            ],
            &clerk(),
        )
        .await
        .expect("bundle");
    assert!(matches!(&out[0], TxOutcome::Put(p) if p.created && p.id == "q"));
    assert!(matches!(out[1], TxOutcome::Delete(true)));
    assert!(matches!(out[2], TxOutcome::Delete(false)));
    for (id, version) in [("q", 1), ("p", 3)] {
        let rows = store.raw_history_audit("Patient", id).await.expect("audit");
        let last = rows.last().expect("row");
        assert_eq!((last.0, last.1.as_str()), (version, "clerk-7"), "{id}");
        assert_eq!(last.5.as_deref(), Some("registration"));
    }

    // Status distinguishes gone from never-existed.
    assert_eq!(
        store.status("Patient", "q").await.expect("status"),
        ResourceStatus::Active(1)
    );
    assert_eq!(
        store.status("Patient", "p").await.expect("status"),
        ResourceStatus::Deleted(3)
    );
    assert_eq!(
        store.status("Patient", "ghost").await.expect("status"),
        ResourceStatus::Unknown
    );
    assert!(
        store
            .history("Patient", "ghost")
            .await
            .expect("history")
            .is_empty()
    );
    assert!(!store.delete("Patient", "p").await.expect("delete twice"));
    let marker = store
        .vread("Patient", "p", 3)
        .await
        .expect("vread")
        .expect("marker");
    assert_eq!((marker.op, marker.resource), ('D', None));
    assert!(
        store
            .vread("Patient", "p", 99)
            .await
            .expect("vread")
            .is_none()
    );

    // get_all answers in the order asked, with None for the missing.
    let got = store
        .get_all(&[
            ("Patient".into(), "p".into()),
            ("Patient".into(), "q".into()),
        ])
        .await
        .expect("get_all");
    assert!(got[0].is_none());
    assert_eq!(got[1].as_ref().expect("q").resource, patient("q", "new"));
    assert!(store.get_all(&[]).await.expect("empty").is_empty());
}

#[tokio::test]
async fn history_pages_are_newest_first_bounded_and_filtered() {
    let Some(store) = fresh("cov_history", TYPES).await else {
        return;
    };
    store.put(&patient("h1", "one")).await.expect("put");
    store
        .put(&json!({"resourceType": "QuestionnaireResponse", "id": "qr",
                     "status": "completed", "questionnaire": "http://example.org/q"}))
        .await
        .expect("put");
    store.put(&patient("h1", "two")).await.expect("put");
    store.delete("Patient", "h1").await.expect("delete");

    let page = async |rtype: Option<&str>, count: i64, since: Option<&str>| {
        store
            .history_page(rtype, count, since)
            .await
            .expect("history_page")
            .into_iter()
            .map(|(t, i, e)| (t, i, e.version_id, e.op, e.resource.is_some()))
            .collect::<Vec<_>>()
    };
    let row = |t: &str, i: &str, v: i64, op: char| (t.to_string(), i.to_string(), v, op, op != 'D');
    let all = [
        row("Patient", "h1", 3, 'D'),
        row("Patient", "h1", 2, 'U'),
        row("QuestionnaireResponse", "qr", 1, 'C'),
        row("Patient", "h1", 1, 'C'),
    ];
    // Merged across types in time order.
    assert_eq!(page(None, 1000, None).await, all);
    assert_eq!(page(None, 2, None).await, all[..2]);
    assert_eq!(
        page(Some("QuestionnaireResponse"), 10, None).await,
        all[2..3]
    );

    // `since` is inclusive.
    let stamp = store
        .vread("Patient", "h1", 2)
        .await
        .expect("vread")
        .expect("v2")
        .last_updated;
    assert_eq!(page(None, 10, Some(&stamp)).await, all[..2]);
    assert!(
        page(None, 10, Some("2999-01-01T00:00:00Z"))
            .await
            .is_empty()
    );
    assert!(
        store.history_page(None, 10, Some("soon")).await.is_err(),
        "an unparseable instant must not compare as text"
    );
    for count in [0, -1, 1001] {
        let err = store
            .history_page(None, count, None)
            .await
            .expect_err("out of range");
        assert!(matches!(err, StoreError::Unsupported(_)), "{count}: {err}");
        assert!(err.to_string().contains("between 1 and 1000"), "{err}");
    }
}

#[tokio::test]
async fn conditional_interactions_distinguish_none_one_and_many() {
    let Some(store) = fresh("cov_cond", TYPES).await else {
        return;
    };
    let smith = params(&[("family", "Smith")]);

    let first = store
        .conditional_create("Patient", &smith, &patient("c1", "Smith"))
        .await
        .expect("create");
    assert!(matches!(first, CondCreate::Created(ref p) if p.id == "c1"));
    let again = store
        .conditional_create("Patient", &smith, &patient("c2", "Smith"))
        .await
        .expect("existing");
    assert!(matches!(again, CondCreate::Existing(ref id) if id == "c1"));
    assert_eq!(store.ids("Patient").await.expect("ids"), ["c1"]);

    // No match, but the id is taken: "create" must not overwrite it.
    let err = store
        .conditional_create(
            "Patient",
            &params(&[("family", "Jones")]),
            &patient("c1", "Jones"),
        )
        .await
        .expect_err("id collision");
    assert!(
        matches!(
            err,
            StoreError::Conflict {
                expected: 0,
                found: 1
            }
        ),
        "{err}"
    );
    assert_eq!(family(&store, "c1").await.as_deref(), Some("Smith"));

    store.put(&patient("c2", "Smith")).await.expect("second");
    assert!(matches!(
        store
            .conditional_create("Patient", &smith, &patient("c3", "Smith"))
            .await
            .expect("multiple"),
        CondCreate::Multiple
    ));
    assert_eq!(
        store
            .conditional_delete("Patient", &smith)
            .await
            .expect("delete"),
        CondDelete::Multiple
    );
    assert_eq!(store.ids("Patient").await.expect("ids"), ["c1", "c2"]);
    assert_eq!(
        store
            .conditional_delete("Patient", &params(&[("family", "Nobody")]))
            .await
            .expect("delete"),
        CondDelete::NoMatch
    );
    assert_eq!(
        store
            .conditional_delete_audited("Patient", &params(&[("_id", "c2")]), &clerk())
            .await
            .expect("delete"),
        CondDelete::Deleted
    );
    assert_eq!(store.ids("Patient").await.expect("ids"), ["c1"]);
    let rows = store
        .raw_history_audit("Patient", "c2")
        .await
        .expect("audit");
    assert_eq!(rows.last().expect("marker").1, "clerk-7");

    // H5.4e: a deleted id has no current row, so conditional create brings it
    // back at the next version and keeps the history before it.
    let outcome = store
        .conditional_create(
            "Patient",
            &params(&[("family", "Jones")]),
            &patient("c2", "Jones"),
        )
        .await
        .expect("conditional create at a deleted id");
    assert!(
        matches!(&outcome, CondCreate::Created(put) if put.version_id == 3 && put.created),
        "{outcome:?}"
    );
    assert_eq!(store.ids("Patient").await.expect("ids"), ["c1", "c2"]);
    let versions = store.history("Patient", "c2").await.expect("history");
    assert_eq!(versions.len(), 3, "{versions:?}");

    // An unsupported criterion refuses; it must not widen the match.
    let err = store
        .conditional_delete("Patient", &params(&[("nope", "x")]))
        .await
        .expect_err("unsupported");
    assert!(matches!(err, StoreError::Unsupported(_)), "{err}");
}

/// The criteria are for one type and the body is of another: the criteria would go
/// on matching nothing, and every repetition would create one more (`H5.4g`).
#[tokio::test]
async fn a_conditional_create_refuses_a_resource_of_another_type() {
    let Some(store) = fresh("cov_cond_type", TYPES).await else {
        return;
    };
    let body = json!({"resourceType": "QuestionnaireResponse", "id": "q", "status": "completed",
        "questionnaire": "http://example.org/q"});
    let smith = params(&[("family", "Smith")]);
    let refused = store.conditional_create("Patient", &smith, &body).await;
    assert!(
        matches!(refused, Err(StoreError::Unsupported(_))),
        "{refused:?}"
    );
    let history = store.history("QuestionnaireResponse", "q").await;
    assert!(history.expect("history").is_empty());
    // With a match nothing is written, so the body does not matter.
    store.put(&patient("a", "Smith")).await.expect("put");
    let existing = store.conditional_create("Patient", &smith, &body).await;
    assert!(matches!(existing, Ok(CondCreate::Existing(id)) if id == "a"));
}

#[tokio::test]
async fn the_disclosure_log_keeps_single_and_batched_records() {
    let Some(store) = fresh("cov_access", TYPES).await else {
        return;
    };
    let record = |actor: &str, interaction: &str, outcome: &str| AccessRecord {
        audit: Audit::principal(actor, "header"),
        interaction: interaction.into(),
        rtype: Some("Patient".into()),
        id: Some("p".into()),
        version_id: Some(1),
        outcome: outcome.into(),
        result_count: Some(1),
    };
    store.log_access_batch(&[]).await.expect("empty batch");
    assert_eq!(store.access_log_len().await.expect("len"), 0);
    store
        .log_access(&record("ann", "read", "ok"))
        .await
        .expect("log");
    store
        .log_access_batch(&[
            record("bob", "vread", "denied"),
            record("cat", "history", "not-found"),
        ])
        .await
        .expect("batch");
    assert_eq!(store.access_log_len().await.expect("len"), 3);
    let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(
        store.access_log_for("Patient", "p").await.expect("log"),
        [
            s("ann", "read", "ok"),
            s("bob", "vread", "denied"),
            s("cat", "history", "not-found"),
        ]
    );
    assert!(
        store
            .access_log_for("Patient", "other")
            .await
            .expect("log")
            .is_empty()
    );
}

#[tokio::test]
async fn erasure_removes_content_and_leaves_a_signed_tombstone() {
    let Some(store) = fresh("cov_purge", TYPES).await else {
        return;
    };
    let store = store.with_chain_keys(KeyRing::new(vec![key("k1", "11")]));
    assert_eq!(store.chain_key_id(), Some("k1"));

    let absent = store
        .purge("Patient", "ghost", &clerk())
        .await
        .expect("purge");
    assert_eq!((absent.existed, absent.versions_erased), (false, 0));
    assert!(
        store
            .history("Patient", "ghost")
            .await
            .expect("history")
            .is_empty()
    );

    store.put(&patient("gone", "Secret")).await.expect("put");
    store.put(&patient("gone", "Secreter")).await.expect("put");
    store.put(&patient("kept", "Stays")).await.expect("put");
    let before = store.chain_witness().await.expect("witness");
    assert!(before.starts_with("k1:"), "keyed witness: {before}");

    let report = store
        .purge("Patient", "gone", &clerk())
        .await
        .expect("purge");
    assert_eq!((report.existed, report.versions_erased), (true, 2));
    assert_eq!(family(&store, "gone").await, None);
    assert_eq!(family(&store, "kept").await.as_deref(), Some("Stays"));
    let hist = store.history("Patient", "gone").await.expect("history");
    assert_eq!(hist.len(), 1);
    assert_eq!(
        (hist[0].version_id, hist[0].op, hist[0].resource.is_none()),
        (3, 'X', true)
    );
    let audit = store
        .raw_history_audit("Patient", "gone")
        .await
        .expect("audit");
    assert_eq!(audit[0].1, "clerk-7");
    assert_ne!(before, store.chain_witness().await.expect("witness"));
    assert!(store.verify_audit().await.expect("verify").is_empty());

    // The id can be reused; numbering and the chain continue past the hole.
    let reborn = store.put(&patient("gone", "New")).await.expect("put");
    assert_eq!(reborn.version_id, 4);
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

#[tokio::test]
async fn keys_countersigning_and_missing_chain_tables() {
    let Some(store) = fresh("cov_keys", TYPES).await else {
        return;
    };
    let unkeyed = connect(store.map().clone())
        .await
        .with_chain_keys(KeyRing::new(Vec::new()));
    assert_eq!(unkeyed.chain_key_id(), None);
    unkeyed.put(&patient("k", "One")).await.expect("put");
    let err = unkeyed
        .resign_history(&clerk(), "rotation", ResignPolicy::Strict)
        .await
        .expect_err("no key");
    assert!(err.to_string().contains("signing key"), "{err}");
    let plain = unkeyed.chain_witness().await.expect("witness");
    assert!(plain.starts_with("1:"), "one chain, unkeyed: {plain}");

    // A tag signed by a key this process does not hold is not a break; the
    // unkeyed digests still verify the row.
    let signed = connect(store.map().clone())
        .await
        .with_chain_keys(KeyRing::new(vec![key("k1", "11")]));
    signed.put(&patient("k", "Two")).await.expect("put");
    assert!(unkeyed.verify_audit().await.expect("verify").is_empty());
    assert!(signed.verify_audit().await.expect("verify").is_empty());
    assert_eq!(
        signed
            .resign_history(
                &clerk(),
                "rotation",
                // The row written before keying was enabled.
                ResignPolicy::AcceptUnsigned {
                    absent: 1,
                    unverifiable: 0
                }
            )
            .await
            .expect("resign"),
        2
    );

    // A schema predating the countersign table still verifies.
    signed
        .execute_raw_for_test("DROP TABLE fhir_postgresql_countersign")
        .await
        .expect("drop countersign");
    assert!(signed.verify_audit().await.expect("verify").is_empty());

    // A checkpoint that cannot be taken logs rather than panics, and the
    // witness itself reports the failure.
    signed
        .execute_raw_for_test("DROP TABLE patient_history")
        .await
        .expect("drop history");
    assert!(signed.chain_witness().await.is_err());
    assert!(signed.verify_audit().await.is_err());
    signed.emit_checkpoint("broken").await;
}

/// M3.16d: a row that no held key vouches for is counter-signed only when the
/// caller states how many there are, and a malformed tag never is.
#[tokio::test]
async fn resigning_needs_every_row_vouched_for_or_counted() {
    let Some(store) = fresh("cov_vouch", TYPES).await else {
        return;
    };
    let keyed = |ring| {
        let map = store.map().clone();
        async move { connect(map).await.with_chain_keys(KeyRing::new(ring)) }
    };
    let k1 = keyed(vec![key("k1", "11")]).await;
    for id in ["a", "b", "c"] {
        k1.put(&patient(id, "One")).await.expect("put");
    }
    let set_tag = |id: &'static str, tag: &'static str| {
        let sql = format!(
            "ALTER TABLE patient_history DISABLE TRIGGER ALL;
             UPDATE patient_history SET row_mac = {tag} WHERE id = '{id}';
             ALTER TABLE patient_history ENABLE TRIGGER ALL;"
        );
        let store = &store;
        async move { store.execute_raw_for_test(&sql).await.expect("set tag") }
    };
    let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
        absent,
        unverifiable,
    };
    let refused = |store: &Store, policy| {
        let map = store.map().clone();
        async move {
            let err = connect(map)
                .await
                .with_chain_keys(KeyRing::new(vec![key("k2", "22"), key("k1", "11")]))
                .resign_history(&clerk(), "rotation", policy)
                .await
                .expect_err("must refuse");
            err.to_string()
        }
    };

    set_tag("a", "NULL").await;
    set_tag("b", "'lost:00'").await;
    // The digests still verify: only the tags say that nobody vouches.
    assert!(store.verify_audit().await.expect("verify").is_empty());
    for policy in [
        ResignPolicy::Strict,
        accept(1, 0),
        accept(0, 1),
        accept(2, 1),
    ] {
        let text = refused(&store, policy).await;
        assert!(
            text.contains("1 row(s) without a tag, 1 signed by a key not held"),
            "{policy:?}: {text}"
        );
    }
    set_tag("c", "'no colon'").await;
    let text = refused(&store, accept(1, 1)).await;
    assert!(text.contains("1 with a malformed tag"), "{text}");

    let watch = raw().await;
    let signatures = || async {
        watch
            .query_one(
                "SELECT count(*) FROM cov_vouch.fhir_postgresql_countersign",
                &[],
            )
            .await
            .expect("count")
            .get::<_, i64>(0)
    };
    assert_eq!(signatures().await, 0, "a refusal signs nothing");

    set_tag("c", "NULL").await;
    let k2 = keyed(vec![key("k2", "22"), key("k1", "11")]).await;
    let signed = k2
        .resign_history(&clerk(), "rotation", accept(2, 1))
        .await
        .expect("the stated counts are right");
    assert_eq!((signed, signatures().await), (3, 3));
    // Now every row is vouched for, so nothing needs accepting.
    k2.resign_history(&clerk(), "again", ResignPolicy::Strict)
        .await
        .expect("strict");
}

/// M3.16d: verification and signing see the same rows. One written while the
/// signatures wait is not signed.
#[tokio::test]
async fn a_row_written_during_resigning_is_not_signed() {
    let Some(store) = fresh("cov_slip", TYPES).await else {
        return;
    };
    let keyed = connect(store.map().clone())
        .await
        .with_chain_keys(KeyRing::new(vec![key("k1", "11")]));
    keyed.put(&patient("p", "One")).await.expect("put");

    let mut holder = raw().await;
    let watch = raw().await;
    let pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("pid")
        .get(0);
    let hold = holder.transaction().await.expect("begin");
    hold.batch_execute("LOCK TABLE cov_slip.fhir_postgresql_countersign IN SHARE MODE")
        .await
        .expect("signatures wait");
    let resigning = tokio::spawn(async move {
        keyed
            .resign_history(&clerk(), "rotation", ResignPolicy::Strict)
            .await
    });
    wait_until_blocked(&watch, pid, 1).await;
    // A type that is verified after `Patient`.
    connect(store.map().clone())
        .await
        .with_chain_keys(KeyRing::new(Vec::new()))
        .put(
            &json!({"resourceType": "QuestionnaireResponse", "id": "late",
                     "status": "completed", "questionnaire": "http://example.org/q"}),
        )
        .await
        .expect("an untagged row");
    hold.rollback().await.expect("release");
    assert_eq!(resigning.await.expect("join").expect("resign"), 1);
    let late: i64 = watch
        .query_one(
            "SELECT count(*) FROM cov_slip.fhir_postgresql_countersign WHERE id = 'late'",
            &[],
        )
        .await
        .expect("count")
        .get(0);
    assert_eq!(late, 0, "a row nobody verified was signed");
}

/// M3.17, M14.19: `TRUNCATE` is refused like `UPDATE` and `DELETE`, also where
/// a purge may delete, and a purge still works.
#[tokio::test]
async fn history_cannot_be_truncated() {
    let Some(store) = fresh("cov_truncate", TYPES).await else {
        return;
    };
    store.put(&patient("p", "One")).await.expect("put");
    for sql in [
        "TRUNCATE patient_history",
        "TRUNCATE patient CASCADE; TRUNCATE patient_history CASCADE",
        "SET LOCAL fhir_postgresql.erasure = 'on'; TRUNCATE patient_history",
    ] {
        let err = store.execute_raw_for_test(sql).await.expect_err(sql);
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
    assert_eq!(
        store.history("Patient", "p").await.expect("history").len(),
        1
    );
    let report = store.purge("Patient", "p", &clerk()).await.expect("purge");
    assert_eq!(report.versions_erased, 1);
}

/// Contained resources, primitive and modifier extensions, content nested
/// past the table depth, and more rows than one insert statement carries.
#[tokio::test]
async fn irregular_content_round_trips_exactly() {
    let Some(store) = fresh("cov_roundtrip", TYPES).await else {
        return;
    };
    let many: Vec<Value> = (0..3100)
        .map(|n| json!({"url": "http://example.org/n", "valueInteger": n}))
        .collect();
    let rich = json!({
        "resourceType": "Patient", "id": "rich",
        "contained": [{"resourceType": "Organization", "id": "org", "name": "Inside"}],
        "extension": many,
        "modifierExtension": [{"url": "http://example.org/m", "valueBoolean": true}],
        "birthDate": "1970-01-01",
        "_birthDate": {"extension": [{"url": "http://example.org/t", "valueDecimal": 1.50}]},
        "managingOrganization": {"reference": "#org"}
    });
    store.put(&rich).await.expect("put rich");
    let got = store
        .get("Patient", "rich")
        .await
        .expect("get")
        .expect("rich");
    assert_eq!(got.resource, rich);

    // Self-recursive items, deeply nested and numerous.
    let leaves: Vec<Value> = (0..1600)
        .map(|n| json!({"linkId": format!("l{n}"), "text": "leaf"}))
        .collect();
    let mut item = json!({"linkId": "bottom", "item": leaves});
    for depth in (0..12).rev() {
        item = json!({"linkId": format!("d{depth}"), "item": [item]});
    }
    let deep = json!({"resourceType": "QuestionnaireResponse", "id": "deep",
                      "status": "completed", "questionnaire": "http://example.org/q",
                      "item": [item]});
    store.put(&deep).await.expect("put deep");
    let got = store
        .get("QuestionnaireResponse", "deep")
        .await
        .expect("get")
        .expect("deep");
    assert_eq!(got.resource, deep);

    // A type cycle (Identifier.assigner.identifier) has no table of its own
    // and spills into the deep table.
    let spilled = json!({
        "resourceType": "Patient", "id": "spilled",
        "managingOrganization": {"identifier": {"value": "outer", "assigner": {
            "identifier": {"value": "inner", "assigner": {"display": "root"}}}}}
    });
    store.put(&spilled).await.expect("put spilled");
    let deep_table = store.map().resources["Patient"]
        .find_table(TableKind::Deep)
        .expect("deep table")
        .1
        .name
        .clone();
    store
        .execute_raw_for_test(&format!(
            "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM cov_roundtrip.\"{deep_table}\" \
             WHERE rid = 'spilled') THEN RAISE EXCEPTION 'nothing spilled'; END IF; END $$"
        ))
        .await
        .expect("content is in the deep table");
    let got = store
        .get("Patient", "spilled")
        .await
        .expect("get")
        .expect("spilled");
    assert_eq!(got.resource, spilled);

    // An update leaves none of the previous version's rows behind.
    store.put(&patient("rich", "Plain")).await.expect("update");
    let got = store
        .get("Patient", "rich")
        .await
        .expect("get")
        .expect("rich");
    assert_eq!(got.resource, patient("rich", "Plain"));
}

/// PostgreSQL binds `ords` as `smallint[]`, so paths past the 255-byte limit
/// of the bounded ports round-trip intact (`M3.4a`, F-177).
#[tokio::test]
async fn ordinal_paths_past_255_bytes_round_trip() {
    let Some(store) = fresh("cov_ords_unbounded", &["QuestionnaireResponse"]).await else {
        return;
    };
    let build_qr = |id: &str, outer_levels: usize, leaf_siblings: usize| {
        let mut item = if leaf_siblings == 0 {
            json!({"linkId": "leaf"})
        } else {
            let children: Vec<Value> = (1..=leaf_siblings)
                .map(|n| json!({"linkId": format!("child-{n}")}))
                .collect();
            json!({"linkId": "parent", "item": children})
        };
        for lvl in (1..outer_levels).rev() {
            item = json!({"linkId": format!("lvl-{lvl}"), "item": [item]});
        }
        json!({
            "resourceType": "QuestionnaireResponse",
            "id": id,
            "status": "completed",
            "questionnaire": "http://example.org/q",
            "item": [item]
        })
    };
    for (id, outer, leaves) in [
        ("ords-255", 84, 9),
        ("ords-256", 84, 10),
        ("ords-300", 100, 0),
    ] {
        let doc = build_qr(id, outer, leaves);
        store.put(&doc).await.expect("put");
        let got = store
            .get("QuestionnaireResponse", id)
            .await
            .expect("get")
            .expect("present");
        assert_eq!(got.resource, doc, "{id} did not round-trip intact");
    }
}

/// M3.18a: a tombstone records who erased what and why, so a later purge of
/// the same id must not erase it.
#[tokio::test]
async fn a_second_purge_keeps_the_first_tombstone() {
    let Some(store) = fresh("cov_purge_twice", TYPES).await else {
        return;
    };
    let store = store.with_chain_keys(KeyRing::new(vec![key("k1", "11")]));
    let read = || async {
        store
            .history("Patient", "gone")
            .await
            .expect("history")
            .into_iter()
            .map(|h| (h.version_id, h.op, h.last_updated))
            .collect::<Vec<_>>()
    };
    store.put(&patient("gone", "Secret")).await.expect("put");
    store
        .purge("Patient", "gone", &clerk())
        .await
        .expect("purge");
    let first = read().await;
    assert_eq!(first.len(), 1);

    // Nothing left to erase: nothing is written or removed.
    let again = store
        .purge("Patient", "gone", &clerk())
        .await
        .expect("again");
    assert_eq!((again.existed, again.versions_erased), (false, 0));
    assert_eq!(read().await, first);

    // The id used again, then erased again: both erasures stay on record.
    store.put(&patient("gone", "Reused")).await.expect("reused");
    let third = store
        .purge("Patient", "gone", &clerk())
        .await
        .expect("third");
    assert_eq!((third.existed, third.versions_erased), (true, 1));
    let after = read().await;
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(after.contains(&first[0]), "{after:?}");
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

/// H5.4d: criteria that narrow nothing must not pick the one resource there is.
#[tokio::test]
async fn conditional_operations_refuse_criteria_that_narrow_nothing() {
    let Some(store) = fresh("cov_cond_empty", TYPES).await else {
        return;
    };
    store.put(&patient("only", "Okafor")).await.expect("seed");
    for criteria in [
        &[][..],
        &[("family", "")],
        &[("family", "Okafor,")],
        &[("family", "Okafor"), ("_id", "")],
    ] {
        let criteria: Vec<(String, String)> = criteria
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let deleted = store.conditional_delete("Patient", &criteria).await;
        assert!(
            matches!(
                deleted,
                Err(fhir_postgresql_store::StoreError::Unsupported(_))
            ),
            "{criteria:?}: {deleted:?}"
        );
        let created = store
            .conditional_create("Patient", &criteria, &patient("other", "New"))
            .await;
        assert!(
            matches!(
                created,
                Err(fhir_postgresql_store::StoreError::Unsupported(_))
            ),
            "{criteria:?}: {created:?}"
        );
    }
    assert!(store.get("Patient", "only").await.expect("get").is_some());
}

/// M14.33: what this engine cannot hold is refused by path before any SQL runs,
/// in columns, extensions and contained resources alike.
#[tokio::test]
async fn a_value_this_engine_cannot_hold_is_refused_by_path() {
    let Some(store) = crate::support::fresh("cov_storable", &["Observation"]).await else {
        return;
    };
    let with = |field: &str, value: &str| -> serde_json::Value {
        serde_json::from_str(&format!(
            r#"{{"resourceType":"Observation","id":"o","status":"final",
                "code":{{"text":"x"}},"{field}":{value}}}"#
        ))
        .expect("JSON")
    };
    let refused = [
        ("valueQuantity", r#"{"value":1e100}"#, "valueQuantity.value"),
        (
            "valueQuantity",
            r#"{"value":1.5E-100}"#,
            "valueQuantity.value",
        ),
        (
            "valueQuantity",
            r#"{"value":1e999999999999999999999}"#,
            "valueQuantity.value",
        ),
        (
            "extension",
            r#"[{"url":"u","valueDecimal":-1e101}]"#,
            "extension.valueDecimal",
        ),
        (
            "contained",
            r#"[{"resourceType":"Basic","x":[0,1e200]}]"#,
            "contained.x",
        ),
        ("valueString", r#""a\u0000b""#, "valueString"),
        (
            "contained",
            r#"[{"resourceType":"Basic","a\u0000":1}]"#,
            "contained",
        ),
    ];
    for (field, value, path) in refused {
        let err = store.put(&with(field, value)).await.expect_err(value);
        match err {
            StoreError::Shred(fhir_postgresql_map::ShredError::At { path: at, msg }) => {
                assert_eq!(at, path, "{value}");
                assert!(msg.contains("(M14.33)"), "{msg}");
            }
            other => panic!("{value}: {other}"),
        }
    }
    assert!(store.get("Observation", "o").await.expect("get").is_none());

    for (value, back) in [("6.02e23", "602000000000000000000000"), ("1.10", "1.10")] {
        let field = format!(r#"{{"value":{value}}}"#);
        store
            .put(&with("valueQuantity", &field))
            .await
            .expect(value);
        let got = store.get("Observation", "o").await.expect("get");
        let got = got.expect("stored").resource;
        assert_eq!(got["valueQuantity"]["value"].to_string(), back);
    }
}

/// A search value this engine cannot hold matches nothing or is the caller's
/// error, never a failure of the server.
#[tokio::test]
async fn a_search_value_this_engine_cannot_hold_is_not_a_database_error() {
    let Some(store) = crate::support::fresh("cov_storable_q", &["Observation"]).await else {
        return;
    };
    for (name, value) in [
        ("value-quantity", "1e131071"),
        ("value-quantity", "1e999999999"),
        ("value-quantity", "1e-999999999"),
        ("value-string", "a\0b"),
        ("code", "a\0b"),
        ("code", "a\0|b"),
        ("subject", "Patient/a\0b"),
        ("_id", "a\0b"),
        ("value-string:exact", "a\0b"),
        ("value-string:contains", "a\0b"),
        ("status", "a\0b"),
        ("identifier", "a\0b"),
    ] {
        let got = store
            .search(
                "Observation",
                &crate::support::params(&[(name, value)]),
                10,
                0,
            )
            .await;
        match got {
            Ok(ids) => assert!(ids.is_empty(), "{name}"),
            Err(StoreError::Unsupported(_)) => {}
            Err(other) => panic!("{name}={value:?}: {other}"),
        }
    }
}
