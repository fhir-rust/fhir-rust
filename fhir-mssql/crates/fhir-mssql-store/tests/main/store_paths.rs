//! Round trips through the less common table kinds, refusals for malformed
//! requests, and the all-or-nothing behaviour of `put`, `delete` and `purge`.
//!
//! Run with `--test-threads=1`.

use std::sync::Arc;

use fhir_mssql_map::canon::canonicalize;
use fhir_mssql_map::model::RelMap;
use fhir_mssql_store::mssql::MsSqlStore;
use fhir_mssql_store::{Audit, StoreError};
use serde_json::{Value, json};

use crate::common;

async fn install(schema: &str, want: &[&str]) -> Option<MsSqlStore> {
    let dsn = common::dsn()?;
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let mut m = RelMap::from_gz_bytes(&std::fs::read(path).expect("asset")).expect("relmap");
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    m.schema = schema.to_string();
    let store = MsSqlStore::connect(dsn, Arc::new(m))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("store-paths").await.expect("init");
    Some(store)
}

async fn round_trips(store: &MsSqlStore, resource: &Value) {
    let rtype = resource["resourceType"].as_str().expect("type");
    let id = resource["id"].as_str().expect("id");
    store.put(resource, &Audit::default()).await.expect("put");
    let got = store.get(rtype, id).await.expect("get").expect("present");
    assert_eq!(
        canonicalize(&got),
        canonicalize(resource),
        "{rtype}/{id} did not survive storage"
    );
}

/// Cross-type recursion (an assigner's identifier's assigner) lands in the
/// deep table, contained
/// resources in their own, and each must come back where it was.
#[tokio::test]
async fn deep_nesting_contained_resources_and_long_strings_round_trip() {
    let Some(store) = install("fhir_mssql_paths_deep", &["Patient", "Questionnaire"]).await else {
        return;
    };

    let mut item = json!({"linkId": "leaf", "type": "boolean", "required": true,
                          "maxLength": 7,
                          "extension": [{"url": "urn:deep-ext", "valueDecimal": 1.5}]});
    for depth in 0..8 {
        item = json!({"linkId": format!("g{depth}"), "type": "group", "item": [item]});
    }
    round_trips(
        &store,
        &json!({"resourceType": "Questionnaire", "id": "deep", "status": "active",
                "item": [item]}),
    )
    .await;

    // Longer than the 450-character bound on the folded companion column.
    let family = "x".repeat(600);
    let patient = json!({"resourceType": "Patient", "id": "rich",
    "birthDate": "1980-05-17",
    "deceasedDateTime": "2020-02-29T23:59:59.5+01:00",
    "multipleBirthInteger": 2,
    "name": [{"family": family}],
    "contained": [
        {"resourceType": "Organization", "id": "o1", "name": "First"},
        {"resourceType": "Organization", "id": "o2", "name": "Second"}
    ],
    "managingOrganization": {"reference": "#o1"},
    "extension": [{"url": "urn:outer", "extension": [
        {"url": "urn:inner", "valueBoolean": false},
        {"url": "urn:n", "valueInteger": 42}
    ]}]});
    round_trips(&store, &patient).await;

    // Reference -> Identifier -> Reference is where the columns stop and the
    // deep table takes over, with every JSON scalar kind and array positions.
    round_trips(
        &store,
        &json!({"resourceType": "Patient", "id": "recursive",
        "managingOrganization": {"identifier": {"value": "a", "assigner": {
            "display": "outer",
            "identifier": {"system": "urn:s", "value": "b", "assigner": {
                "display": "inner",
                "identifier": {"value": "c", "type": {"coding": [
                    {"code": "first", "userSelected": true},
                    {"code": "second", "userSelected": false}
                ]}}
            }}
        }}}}),
    )
    .await;

    // The full value is stored; search sees it through the bounded column.
    let q = vec![("family".to_string(), "x".repeat(20))];
    assert_eq!(
        store.search("Patient", &q, 10, 0).await.expect("search"),
        ["rich"]
    );
    let q = vec![("organization".to_string(), "#o1".to_string())];
    assert_eq!(
        store.search("Patient", &q, 10, 0).await.expect("search"),
        ["rich"]
    );

    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

fn assert_unknown_type<T: std::fmt::Debug>(r: Result<T, StoreError>) {
    match r {
        Err(StoreError::Unsupported(m)) => {
            assert_eq!(m, "unknown resource type");
        }
        other => panic!("expected an unknown-type refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn malformed_requests_are_refused_and_absent_resources_are_not_invented() {
    let Some(store) = install("fhir_mssql_paths_refuse", &["Patient"]).await else {
        return;
    };
    let audit = Audit::default();

    assert_unknown_type(
        store
            .put(&json!({"resourceType": "Medication", "id": "m"}), &audit)
            .await,
    );
    assert_unknown_type(store.get("Medication", "m").await);
    assert_unknown_type(store.history("Medication", "m").await);
    assert_unknown_type(store.vread("Medication", "m", 1).await);
    assert_unknown_type(store.delete("Medication", "m", &audit).await);
    assert_unknown_type(store.purge("Medication", "m", &audit).await);

    let err = store.put(&json!({"id": "x"}), &audit).await.unwrap_err();
    assert!(err.to_string().contains("no resourceType"), "{err}");
    let err = store
        .put(&json!({"resourceType": "Patient"}), &audit)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no id"), "{err}");

    assert!(store.get("Patient", "ghost").await.expect("get").is_none());
    assert!(
        store
            .history("Patient", "ghost")
            .await
            .expect("h")
            .is_empty()
    );
    assert!(
        store
            .vread("Patient", "ghost", 1)
            .await
            .expect("v")
            .is_none()
    );
    assert_eq!(
        store.delete("Patient", "ghost", &audit).await.expect("d"),
        None
    );
    assert!(
        store
            .history("Patient", "ghost")
            .await
            .expect("h")
            .is_empty(),
        "deleting nothing must not write a tombstone"
    );

    // A second delete is a no-op, and a re-create continues the numbering.
    let p = json!({"resourceType": "Patient", "id": "p"});
    store.put(&p, &audit).await.expect("put");
    assert_eq!(
        store.delete("Patient", "p", &audit).await.expect("d"),
        Some(2)
    );
    assert_eq!(store.delete("Patient", "p", &audit).await.expect("d"), None);
    let again = store.put(&p, &audit).await.expect("re-create");
    assert!(again.created);
    assert_eq!(again.version_id, 3);

    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_malformed_dsn_is_reported_as_such() {
    let map = RelMap::from_gz_bytes(
        &std::fs::read(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz"),
        )
        .expect("asset"),
    )
    .expect("relmap");
    let err = MsSqlStore::connect("server=tcp:127.0.0.1,notaport", Arc::new(map))
        .await
        .expect_err("a nonsense port cannot connect");
    assert!(
        matches!(err, StoreError::Other(_) | StoreError::Pool(_)),
        "{err:?}"
    );
}

async fn versions(store: &MsSqlStore) -> Vec<(i64, char)> {
    store
        .history("Patient", "p")
        .await
        .expect("history")
        .iter()
        .map(|h| (h.version_id, h.op))
        .collect()
}

async fn family(store: &MsSqlStore) -> Value {
    store
        .get("Patient", "p")
        .await
        .expect("get")
        .expect("present")["name"][0]["family"]
        .clone()
}

/// Each write is one transaction: when a late statement fails, the earlier
/// ones must not survive it.
#[tokio::test]
async fn a_failure_part_way_through_a_write_changes_nothing() {
    let schema = "fhir_mssql_paths_atomic";
    let Some(store) = install(schema, &["Patient"]).await else {
        return;
    };
    let audit = Audit::default();
    let patient =
        |family: &str| json!({"resourceType": "Patient", "id": "p", "name": [{"family": family}]});
    store.put(&patient("Before"), &audit).await.expect("put");

    // `put` replaces the base row, then fails on a child row.
    store
        .exec_raw(&format!(
            "ALTER TABLE [{schema}].[patient_name] ADD CONSTRAINT ck_boom \
             CHECK ([family] <> N'Boom')"
        ))
        .await
        .expect("constraint");
    let err = store.put(&patient("Boom"), &audit).await.unwrap_err();
    assert!(err.to_string().contains("ck_boom"), "{err}");
    assert_eq!(family(&store).await, "Before");
    assert_eq!(versions(&store).await, [(1, 'C')]);

    // `delete` and `purge` remove rows, then fail writing their tombstone.
    store
        .exec_raw(&format!(
            "ALTER TABLE [{schema}].[patient_history] ADD CONSTRAINT ck_tomb \
             CHECK ([op] NOT IN (N'D', N'P'))"
        ))
        .await
        .expect("constraint");
    let err = store.delete("Patient", "p", &audit).await.unwrap_err();
    assert!(err.to_string().contains("ck_tomb"), "{err}");
    assert_eq!(family(&store).await, "Before");
    assert_eq!(versions(&store).await, [(1, 'C')]);

    let err = store.purge("Patient", "p", &audit).await.unwrap_err();
    assert!(err.to_string().contains("ck_tomb"), "{err}");
    assert_eq!(family(&store).await, "Before");
    assert_eq!(versions(&store).await, [(1, 'C')]);
    assert!(store.verify_audit().await.expect("verify").is_empty());

    // The failed purge must not leave a pooled connection allowed to delete.
    for _ in 0..4 {
        let err = store
            .exec_raw(&format!("DELETE FROM [{schema}].[patient_history]"))
            .await
            .expect_err("history is append-only");
        assert!(err.to_string().contains("append-only"), "{err}");
    }

    store.drop_schema().await.expect("drop");
}

/// `M14.14` / `M3.4a` (**F-177**): a 255-byte ordinal path (`VARBINARY(255)`)
/// stores and reconstructs intact, while 256 bytes fails before SQL with no
/// rows written.
#[tokio::test]
async fn ordinal_path_255_fits_and_256_fails_before_sql() {
    let schema = "fhir_mssql_paths_ords";
    let Some(store) = install(schema, &["QuestionnaireResponse"]).await else {
        return;
    };
    let build_qr = |id: &str, leaf_siblings: usize| {
        let children: Vec<Value> = (1..=leaf_siblings)
            .map(|n| json!({"linkId": format!("child-{n}")}))
            .collect();
        let mut item = json!({"linkId": "parent", "item": children});
        for lvl in (1..84).rev() {
            item = json!({"linkId": format!("lvl-{lvl}"), "item": [item]});
        }
        json!({
            "resourceType": "QuestionnaireResponse",
            "id": id,
            "status": "completed",
            "questionnaire": "http://example.test/q",
            "item": [item]
        })
    };

    round_trips(&store, &build_qr("ords-255", 9)).await;
    let err = store
        .put(&build_qr("ords-256", 10), &Audit::default())
        .await
        .expect_err("256 bytes must fail before SQL");
    assert!(
        matches!(&err, StoreError::Shred(e) if e.to_string().contains("256 bytes")),
        "{err:?}"
    );
    assert_eq!(
        store
            .history("QuestionnaireResponse", "ords-256")
            .await
            .expect("history")
            .len(),
        0
    );
    store.drop_schema().await.expect("drop");
}
