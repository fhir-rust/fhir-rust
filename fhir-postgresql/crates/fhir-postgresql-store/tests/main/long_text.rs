//! Text longer than an index entry can hold (P6.4a, M14.23a). FHIR does not
//! limit it, so it must be stored, found and returned like any other.

use serde_json::json;

use crate::support::{fresh, noise, params};

const LATIN: (u32, u32) = ('a' as u32, 26);
/// Four bytes a character in UTF-8: the widest an index entry can get.
const WIDE: (u32, u32) = (0x2_0000, 40_000);

#[tokio::test]
async fn long_searchable_text_is_stored_found_and_returned() {
    let Some(store) = fresh("cov_long", &["Patient", "ValueSet"]).await else {
        return;
    };
    let description = noise(1, 8_000, LATIN.0, LATIN.1);
    // The same first 300 characters, then different.
    let sibling = format!(
        "{}{}",
        &description[..300],
        noise(2, 7_700, LATIN.0, LATIN.1)
    );
    let url = format!("http://example.org/{}", noise(3, 5_000, LATIN.0, LATIN.1));
    let system = noise(4, 1_000, WIDE.0, WIDE.1);
    let value = noise(5, 1_000, WIDE.0, WIDE.1);
    let organization = noise(6, 5_000, LATIN.0, LATIN.1);
    let docs = [
        json!({"resourceType": "ValueSet", "id": "one", "status": "draft",
               "url": url, "description": description,
               "identifier": [{"system": system, "value": value}]}),
        json!({"resourceType": "ValueSet", "id": "two", "status": "draft",
               "url": format!("{url}x"), "description": sibling,
               "identifier": [{"system": system, "value": format!("{value}x")}]}),
        json!({"resourceType": "Patient", "id": "p",
               "managingOrganization": {"reference": format!("Organization/{organization}")}}),
    ];
    for doc in &docs {
        store.put(doc).await.expect("put");
        let id = doc["id"].as_str().expect("id");
        let rtype = doc["resourceType"].as_str().expect("type");
        let got = store.get(rtype, id).await.expect("get").expect("stored");
        assert_eq!(&got.resource, doc);
    }

    let short = &description[..20];
    let edge = &description[..256];
    let long = &description[..400];
    let past = format!("{}!", &description[..400]);
    let head = url[..200].to_string();
    for (rtype, name, query, want) in [
        ("ValueSet", "description", short, &["one", "two"][..]),
        (
            "ValueSet",
            "description",
            &edge.to_uppercase(),
            &["one", "two"],
        ),
        ("ValueSet", "description", long, &["one"]),
        ("ValueSet", "description", &description, &["one"]),
        ("ValueSet", "description", &past, &[]),
        ("ValueSet", "description:exact", &sibling, &["two"]),
        (
            "ValueSet",
            "description:contains",
            &description[7_000..],
            &["one"],
        ),
        ("ValueSet", "url", &url, &["one"]),
        ("ValueSet", "url", &head, &[]),
        ("ValueSet", "identifier", &value, &["one"]),
        (
            "ValueSet",
            "identifier",
            &format!("{system}|{value}"),
            &["one"],
        ),
        (
            "ValueSet",
            "identifier",
            &format!("{system}|"),
            &["one", "two"],
        ),
        ("ValueSet", "identifier", &format!("|{value}"), &[]),
        (
            "Patient",
            "organization",
            &format!("Organization/{organization}"),
            &["p"],
        ),
        ("Patient", "organization", &organization[..256], &[]),
    ] {
        let got = store
            .search(rtype, &params(&[(name, query)]), 10, 0)
            .await
            .expect("search");
        assert_eq!(
            got,
            want,
            "{rtype}?{name} ({} characters)",
            query.chars().count()
        );
    }
}

/// Every kind of text search still reaches its index under a generic plan
/// (P6.6a), and so does a chain into the referring table.
#[tokio::test]
async fn text_searches_use_the_prefix_indexes() {
    let Some(store) = fresh("cov_longplan", &["Observation", "Patient", "ValueSet"]).await else {
        return;
    };
    let long = "x".repeat(300);
    for (rtype, name, value) in [
        ("ValueSet", "description", "abc"),
        ("ValueSet", "description", long.as_str()),
        ("ValueSet", "url", "http://example.org/vs"),
        ("ValueSet", "url", long.as_str()),
        ("Patient", "identifier", "urn:mrn|1"),
        ("Patient", "identifier", "|1"),
        ("Patient", "identifier", "urn:mrn|"),
        ("Observation", "subject", "Patient/p"),
        ("Observation", "patient", "p"),
        ("Observation", "subject:Patient.family", "abc"),
    ] {
        let plan = store
            .explain_generic_for_test(rtype, &params(&[(name, value)]))
            .await
            .expect("explain")
            .join("\n");
        assert!(
            plan.contains("Index Cond: ") && plan.contains(", 256)"),
            "{rtype}?{name} does not use a prefix index:\n{plan}"
        );
    }
}
