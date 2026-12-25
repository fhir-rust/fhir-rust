//! Reading a page of resources, what they refer to, and who has looked at one.

use std::sync::Arc;

use fhir_oracle_map::model::RelMap;
use fhir_oracle_store::chain::{ChainKey, KeyRing};
use fhir_oracle_store::{AccessRecord, Audit, Got, TxOp, oracle::OracleStore as Store};
use serde_json::{Value, json};

use crate::common;

fn map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("map");
    map.resources
        .retain(|k, _| k == "Patient" || k == "Organization");
    map.schema = "R5".to_string();
    map
}

async fn fresh() -> Option<Arc<Store>> {
    let connect = common::dsn()?.to_string();
    let user = std::env::var("FHIR_ORACLE_TEST_USER").ok()?;
    let password = std::env::var("FHIR_ORACLE_TEST_PASSWORD").ok()?;
    let map = map();
    let store = Store::connect(&user, &password, &connect, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.ok();
    store.init("reads").await.expect("init");
    Some(Arc::new(store))
}

fn patient(id: &str, n: i64) -> Value {
    json!({"resourceType": "Patient", "id": id, "name": [{"family": format!("F{n}")}]})
}

/// A patient with rows in every kind of table: elements, extensions, nesting below
/// the depth that has tables of its own, and a contained resource.
fn full(id: &str) -> Value {
    json!({
        "resourceType": "Patient",
        "id": id,
        "contained": [{"resourceType": "Organization", "id": "c", "name": format!("in {id}")}],
        "extension": [{"url": "http://example.org/a", "valueString": id}],
        "name": [
            {"family": format!("Family {id}"), "given": ["A", id]},
            {"family": "Other", "_family": {"extension": [
                {"url": "http://example.org/b", "valueString": id}
            ]}}
        ],
        "contact": [{"name": {"family": id, "period": {"start": "2020-01-01"}}}],
        "managingOrganization": {"reference": "#c"}
    })
}

fn ask(ids: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(rtype, id): &(&str, &str)| ((*rtype).to_string(), (*id).to_string());
    ids.iter().map(own).collect()
}

/// `db:R4.5`, `P6.7`: every resource comes back with its own rows and version, in
/// the order asked for.
#[tokio::test]
async fn a_page_is_read_in_order_and_each_resource_with_its_own_rows() {
    let Some(store) = fresh().await else { return };
    let audit = Audit::cli();
    let organization = json!({"resourceType": "Organization", "id": "a", "name": "Org"});
    for resource in [full("a"), full("b"), full("c"), organization.clone()] {
        store.put(&resource, &audit).await.expect("put");
    }
    store.put(&full("b"), &audit).await.expect("second version");
    store.delete("Patient", "c", &audit).await.expect("delete");

    let page = store
        .get_all(&ask(&[
            ("Patient", "b"),
            ("Patient", "c"),
            ("Organization", "a"),
            ("Patient", "never"),
            ("Patient", "a"),
            ("Patient", "b"),
        ]))
        .await
        .expect("page");
    let bodies: Vec<_> = page
        .iter()
        .map(|got| got.as_ref().map(|g| (g.resource.clone(), g.version_id)))
        .collect();
    assert_eq!(
        bodies,
        [
            Some((full("b"), 2)),
            None,
            Some((organization, 1)),
            None,
            Some((full("a"), 1)),
            Some((full("b"), 2)),
        ]
    );
    for (id, got) in [("b", &page[0]), ("a", &page[4])] {
        let newest = &store.history("Patient", id).await.expect("history")[0];
        let got = got.as_ref().expect("live");
        assert_eq!(got.last_updated, newest.last_updated);
        let alone: Got = store
            .get_versioned("Patient", id)
            .await
            .expect("read")
            .expect("live");
        assert_eq!(
            (&alone.resource, alone.version_id, &alone.last_updated),
            (&got.resource, got.version_id, &got.last_updated)
        );
    }
    let gone = store.get_versioned("Patient", "c").await.expect("read");
    assert!(gone.is_none());
    assert!(store.get_all(&[]).await.expect("nothing asked").is_empty());
    assert!(store.get_all(&ask(&[("Nothing", "a")])).await.is_err());

    // More ids than one statement takes, with a resource in the first and the last.
    let mut many: Vec<_> = (0..2000)
        .map(|n| ("Patient".to_string(), format!("m{n:04}")))
        .collect();
    many[0].1 = "a".to_string();
    many[1999].1 = "b".to_string();
    let found = store.get_all(&many).await.expect("many");
    let live: Vec<_> = (0..2000).filter(|n| found[*n].is_some()).collect();
    assert_eq!(live, [0, 1999]);
    assert_eq!(found[1999].as_ref().expect("live").resource, full("b"));
    store.drop_schema().await.expect("drop");
}

/// `db:R4.5`: a page is one moment. Two patients always written together are never
/// read at different versions, and a version is never paired with another's body.
#[tokio::test]
async fn a_page_is_read_from_one_moment() {
    let Some(store) = fresh().await else { return };
    let both = |n: i64| {
        ["x", "y"].map(|id| TxOp::Put {
            resource: patient(id, n),
            expected: None,
        })
    };
    store.transact(&both(1)).await.expect("seed");
    let writer = {
        let store = store.clone();
        tokio::spawn(async move {
            for n in 2..=60 {
                store.transact(&both(n)).await.expect("write");
            }
        })
    };
    let mut seen = 0;
    while !writer.is_finished() {
        let page = store
            .get_all(&ask(&[("Patient", "x"), ("Patient", "y")]))
            .await
            .expect("page");
        let [Some(x), Some(y)] = &page[..] else {
            panic!("a patient that is always there was missing");
        };
        assert_eq!(x.version_id, y.version_id);
        for (id, got) in [("x", x), ("y", y)] {
            assert_eq!(got.resource, patient(id, got.version_id));
        }
        seen += 1;
    }
    writer.await.expect("writer");
    assert!(seen > 3, "only {seen} pages were read beside the writer");
    store.drop_schema().await.expect("drop");
}

/// What `_include` follows: each target once, of the types the parameter allows.
#[tokio::test]
async fn references_of_a_page_are_found_by_search_parameter() {
    let Some(store) = fresh().await else { return };
    for (id, org, doctors) in [
        ("a", "o1", vec!["Practitioner/p1", "Organization/o9"]),
        ("b", "o1", vec!["Practitioner/p1", "Practitioner/p2"]),
        ("c", "o3", vec!["Practitioner/p3"]),
    ] {
        let doctors: Vec<_> = doctors.iter().map(|r| json!({"reference": r})).collect();
        let resource = json!({
            "resourceType": "Patient",
            "id": id,
            "managingOrganization": {"reference": format!("Organization/{org}")},
            "generalPractitioner": doctors
        });
        store.put(&resource, &Audit::cli()).await.expect("put");
    }
    store
        .put(&patient("d", 1), &Audit::cli())
        .await
        .expect("put");

    let ids = ["a", "b", "d", "never"].map(String::from);
    let of = |param: &'static str| store.refs_of("Patient", &ids, param);
    assert_eq!(
        of("organization").await.expect("organization"),
        ask(&[("Organization", "o1")])
    );
    assert_eq!(
        of("general-practitioner").await.expect("practitioner"),
        ask(&[
            ("Organization", "o9"),
            ("Practitioner", "p1"),
            ("Practitioner", "p2")
        ])
    );
    let none = store.refs_of("Patient", &[], "organization").await;
    assert!(none.expect("no ids").is_empty());
    let error = of("nothing").await.expect_err("no such parameter");
    assert!(error.to_string().contains("nothing"), "{error}");
    let error = of("family").await.expect_err("not a reference");
    assert!(error.to_string().contains("not a reference"), "{error}");
    assert!(store.refs_of("Nothing", &ids, "x").await.is_err());
    store.drop_schema().await.expect("drop");
}

/// `PR12.5`: who looked at this patient, newest first, and nobody else's readers.
#[tokio::test]
async fn the_disclosures_of_one_resource_can_be_listed() {
    let Some(store) = fresh().await else { return };
    let mut audit = Audit::principal("alice", "test");
    audit.request_id = Some("r-1".to_string());
    audit.client = Some("ward".to_string());
    audit.reason = Some("treatment".to_string());
    let record = |id: Option<&str>, interaction: &str, version_id| AccessRecord {
        audit: audit.clone(),
        interaction: interaction.to_string(),
        rtype: Some("Patient".to_string()),
        id: id.map(String::from),
        version_id,
        outcome: "ok".to_string(),
        result_count: Some(1),
    };
    let first = record(Some("p"), "read", Some(3));
    let second = record(Some("p"), "vread", None);
    store
        .log_access_batch(&[
            first.clone(),
            record(Some("q"), "read", Some(1)),
            record(None, "search", None),
            second.clone(),
        ])
        .await
        .expect("log");

    let listed = store.access_log_for("Patient", "p").await.expect("list");
    assert_eq!(format!("{listed:?}"), format!("{:?}", [second, first]));
    let other = store.access_log_for("Organization", "p").await;
    assert!(other.expect("other type").is_empty());
    store.drop_schema().await.expect("drop");
}

/// `M14.30`, `M3.16c`: what a server asks before it serves a schema.
#[tokio::test]
async fn an_installed_schema_says_which_map_and_which_key_it_has() {
    let Some(store) = fresh().await else { return };
    let installed = store
        .installed_map()
        .await
        .expect("map")
        .expect("installed");
    assert_eq!(
        serde_json::to_value(&installed).expect("installed"),
        serde_json::to_value(&**store.map()).expect("own")
    );
    assert_eq!(store.chain_key_id(), None);
    store.emit_witness("test").await;

    store.drop_schema().await.expect("drop");
    assert!(store.installed_map().await.expect("map").is_none());
    let store = Arc::into_inner(store).expect("only one");
    let key = ChainKey::from_hex("k1", &"ab".repeat(32)).expect("key");
    let store = store.with_chain_keys(KeyRing::new(vec![key]));
    assert_eq!(store.chain_key_id().as_deref(), Some("k1"));
}
