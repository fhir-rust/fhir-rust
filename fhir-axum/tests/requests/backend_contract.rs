//! The same R5 requests run on SQLite and each live server (SV1.10).
use axum_test::TestServer;
use serde_json::{json, Value};

async fn put(server: &TestServer, auth: &str, resource: Value) {
    let path = format!(
        "/r5/{}/{}",
        resource["resourceType"].as_str().unwrap(),
        resource["id"].as_str().unwrap()
    );
    let res = server
        .put(&path)
        .add_header("authorization", auth)
        .json(&resource)
        .content_type("application/fhir+json")
        .await;
    assert_eq!(res.status_code(), 201, "{path}: {}", res.text());
}

async fn matches(server: &TestServer, auth: &str, path: &str, expected: &[&str]) {
    let res = server
        .get(&format!("{path}&_total=accurate"))
        .add_header("authorization", auth)
        .await;
    assert_eq!(res.status_code(), 200, "{path}: {}", res.text());
    let bundle = res.json::<Value>();
    assert_eq!(bundle["type"], "searchset", "{path}");
    assert_eq!(bundle["total"], expected.len(), "{path}");
    let mut ids = Vec::new();
    if let Some(entries) = bundle.get("entry") {
        for entry in entries.as_array().expect("Bundle.entry") {
            assert_eq!(entry["search"]["mode"], "match", "{path}");
            ids.push(entry["resource"]["id"].as_str().expect("match id"));
        }
    }
    ids.sort_unstable();
    assert_eq!(ids, expected, "{path}");
}

pub async fn references_and_modifiers(server: &TestServer, auth: &str) {
    put(
        server,
        auth,
        json!({
            "resourceType": "Practitioner", "id": "shared-gp",
            "name": [{"family": "Cohort-GP"}]
        }),
    )
    .await;
    put(
        server,
        auth,
        json!({
            "resourceType": "Patient", "id": "shared-subj",
            "name": [{"family": "Ærø-Shared"}],
            "telecom": [
                {"system": "email", "value": "shared@example.org"},
                {"system": "phone", "value": "+1-555-0199"}
            ],
            "generalPractitioner": [{"reference": "Practitioner/shared-gp"}]
        }),
    )
    .await;
    put(
        server,
        auth,
        json!({
            "resourceType": "Patient", "id": "shared-cross-telecom",
            "deceasedDateTime": "2020-05-01",
            "telecom": [
                {"system": "email", "value": "other@example.org"},
                {"system": "phone", "value": "shared@example.org"}
            ]
        }),
    )
    .await;
    put(
        server,
        auth,
        json!({
            "resourceType": "Group", "id": "shared-subj",
            "type": "person", "membership": "enumerated", "name": "Shared cohort"
        }),
    )
    .await;
    for (id, status, subject) in [
        ("obs-patient", "entered-in-error", "Patient/shared-subj"),
        ("obs-group", "final", "Group/shared-subj"),
    ] {
        put(
            server,
            auth,
            json!({
                "resourceType": "Observation", "id": id, "status": status,
                "code": {"text": "test"}, "subject": {"reference": subject}
            }),
        )
        .await;
    }

    // L4, L16. Both the stored name and the query must use the same fold.
    for family in ["aero-shared", "ÆRØ-Shared"] {
        matches(
            server,
            auth,
            &format!("/r5/Patient?family={family}"),
            &["shared-subj"],
        )
        .await;
    }

    // P6.1, F-38. Restricted telecom filters must stay on the same row.
    matches(
        server,
        auth,
        "/r5/Patient?email=shared@example.org",
        &["shared-subj"],
    )
    .await;
    matches(
        server,
        auth,
        "/r5/Patient?phone=shared@example.org",
        &["shared-cross-telecom"],
    )
    .await;
    matches(
        server,
        auth,
        "/r5/Patient?phone=%2B1-555-0199",
        &["shared-subj"],
    )
    .await;

    // P6.1. Patient.deceased combines deceasedBoolean and deceasedDateTime.
    // `_id` keeps the answer to this contract's own patients, whatever else
    // the server holds.
    let ours = "/r5/Patient?_id=shared-subj,shared-cross-telecom";
    matches(
        server,
        auth,
        &format!("{ours}&deceased=true"),
        &["shared-cross-telecom"],
    )
    .await;
    matches(
        server,
        auth,
        &format!("{ours}&deceased=false"),
        &["shared-subj"],
    )
    .await;

    // Both ends of this chain live in child tables.
    matches(
        server,
        auth,
        "/r5/Patient?general-practitioner:Practitioner.family:contains=hort-gp",
        &["shared-subj"],
    )
    .await;

    // A shared logical id must not erase the resource type. The generic
    // subject parameter is the positive control for the Group observation.
    let patient = &["obs-patient"][..];
    let group = &["obs-group"][..];
    for (query, ids) in [
        ("patient=shared-subj", patient),
        ("patient=Patient/shared-subj", patient),
        ("patient=Group/shared-subj", &[]),
        ("patient:Group=shared-subj", &[]),
        ("subject=shared-subj", &["obs-group", "obs-patient"]),
        ("subject=Group/shared-subj", group),
        ("subject:Group=shared-subj", group),
        ("subject:Patient=shared-subj", patient),
        ("subject:Patient.family=aero-shared", patient),
        ("subject:Group.name:exact=shared%20cohort", &[]),
        ("subject:Group.name=shared%20cohort", group),
        ("patient:Group.name=shared%20cohort", &[]),
    ] {
        matches(server, auth, &format!("/r5/Observation?{query}"), ids).await;
    }

    // SV2.13, P6.5. Dropping :not would return an entered-in-error result.
    for path in [
        // Even when the type makes a match impossible, the suffix must be valid.
        "/r5/Observation?patient:Group.name:missing=false",
        "/r5/Observation?patient:Group.unknown=x",
        "/r5/Observation?patient:Group.member:Patient.family=x",
        "/r5/Observation?subject.family=x",
        "/r5/Observation?subject:Patient.general-practitioner:Practitioner.family=x",
        "/r5/Observation?status:not=entered-in-error",
        "/r5/Observation?status:missing=false",
        "/r5/Patient?family:above=A",
        "/r5/Patient?birthdate:exact=2000-01-01",
        "/r5/Observation?subject:not=Patient/shared-subj",
        "/r5/Patient?_id:exact=shared-subj",
        "/r5/Patient?_lastUpdated:missing=false",
        "/r5/Observation?value-quantity:not=5.0",
        "/r5/RiskAssessment?probability:missing=true",
    ] {
        let res = server.get(path).add_header("authorization", auth).await;
        assert_eq!(res.status_code(), 400, "{path}: {}", res.text());
        let oo = res.json::<Value>();
        assert_eq!(oo["resourceType"], "OperationOutcome", "{path}");
        assert_eq!(oo["issue"][0]["code"], "not-supported", "{path}");
    }
    includes(server, auth).await;
}

// SV2.16. Count only matches in total. Compare type and id, keeping duplicates
// visible without depending on the order in which the store finds references.
async fn includes(server: &TestServer, auth: &str) {
    let both = &["Observation/obs-group", "Observation/obs-patient"][..];
    let patient = &["Patient/shared-subj"][..];
    for (query, total, matched, included) in [
        (
            "Observation?subject=shared-subj&_include=Observation:subject&_include=Observation:patient",
            2,
            both,
            &["Group/shared-subj", "Patient/shared-subj"][..],
        ),
        (
            "Observation?subject=shared-subj&_include=Observation:subject:Patient",
            2,
            both,
            patient,
        ),
        (
            "Observation?subject=shared-subj&_include=Observation:patient",
            2,
            both,
            patient,
        ),
        (
            "Observation?subject=shared-subj&_count=1&_include=Observation:subject",
            2,
            &["Observation/obs-group"],
            &["Group/shared-subj"],
        ),
        (
            "Patient?_id=shared-subj&_revinclude=Observation:subject:Patient",
            1,
            patient,
            &["Observation/obs-patient"],
        ),
    ] {
        let res = server
            .get(&format!("/r5/{query}&_total=accurate"))
            .add_header("authorization", auth)
            .await;
        assert_eq!(res.status_code(), 200, "{query}: {}", res.text());
        let bundle = res.json::<Value>();
        assert_eq!(bundle["total"], total, "{query}");
        let mut matches = Vec::new();
        let mut includes = Vec::new();
        for entry in bundle["entry"].as_array().expect("search entries") {
            let resource = &entry["resource"];
            let key = format!(
                "{}/{}",
                resource["resourceType"].as_str().expect("type"),
                resource["id"].as_str().expect("id")
            );
            match entry["search"]["mode"].as_str() {
                Some("match") => matches.push(key),
                Some("include") => includes.push(key),
                mode => panic!("{query}: unexpected search mode {mode:?}"),
            }
        }
        matches.sort_unstable();
        includes.sort_unstable();
        assert_eq!(matches, matched, "{query}");
        assert_eq!(includes, included, "{query}");
    }
}

/// R5 supplies a relative expression for this repeating Period (P6.1, P6.2a).
pub async fn requested_period(server: &TestServer, auth: &str) {
    for (id, periods) in [
        ("appt-open", json!([{"start": "2030-03-01"}])),
        ("appt-ended", json!([{"end": "2030-02"}])),
        ("appt-none", Value::Null),
        (
            "appt-two",
            json!([
                {"start": "2030-01-01", "end": "2030-01-15"},
                {"start": "2030-03-15", "end": "2030-03-24"}
            ]),
        ),
    ] {
        let mut resource = json!({
            "resourceType": "Appointment", "id": id, "status": "proposed",
            "participant": [{"actor": {"reference": "Patient/appt"}, "status": "needs-action"}]
        });
        if !periods.is_null() {
            resource["requestedPeriod"] = periods;
        }
        put(server, auth, resource).await;
    }

    // A date between the two requested periods must miss both. A date
    // inside the second must find the appointment exactly once.
    for (term, expected) in [
        ("2030-02-28", &["appt-ended"][..]),
        ("2030-03-01", &["appt-open"]),
        ("2030-03-20", &["appt-open", "appt-two"]),
        ("2030", &["appt-ended", "appt-open", "appt-two"]),
    ] {
        matches(
            server,
            auth,
            &format!("/r5/Appointment?requested-period={term}"),
            expected,
        )
        .await;
    }
}

pub async fn numeric_precision(server: &TestServer, auth: &str) {
    const UCUM: &str = "http://unitsofmeasure.org";
    for (id, value, system, code) in [
        ("q-below", "4.94", UCUM, "mg"),
        ("q-lower", "4.95", UCUM, "mg"),
        ("q-mid", "5.00", UCUM, "mg"),
        ("q-near", "5.04", UCUM, "mg"),
        ("q-upper", "5.05", UCUM, "mg"),
        ("q-unit", "5.00", UCUM, "kg"),
        ("q-system", "5.00", "urn:example:other", "mg"),
    ] {
        let value: Value = serde_json::from_str(value).unwrap();
        put(
            server,
            auth,
            json!({
                "resourceType": "Observation", "id": id, "status": "final",
                "code": {"coding": [{"code": "search-precision"}]},
                "valueQuantity": {"value": value, "system": system, "code": code}
            }),
        )
        .await;
    }

    // Scope to this fixture even on the SQLite suite's shared database.
    // The half-open interval for 5.0 includes 4.95 and excludes 5.05.
    let interval = &["q-lower", "q-mid", "q-near"][..];
    for (term, ids) in [
        (
            "5",
            &["q-below", "q-lower", "q-mid", "q-near", "q-upper"][..],
        ),
        ("5.0", interval),
        ("eq5.0", interval),
        ("5.00", &["q-mid"]),
        ("ne5.0", &["q-below", "q-upper"]),
    ] {
        let path =
            format!("/r5/Observation?code=search-precision&value-quantity={term}%7C{UCUM}%7Cmg");
        matches(server, auth, &path, ids).await;
    }

    // The Number target has a separate SQL branch and lives in a child table.
    for (id, probability) in [
        ("risk-lower", 0.45),
        ("risk-near", 0.54),
        ("risk-upper", 0.55),
    ] {
        put(
            server,
            auth,
            json!({
                "resourceType": "RiskAssessment", "id": id, "status": "final",
                "subject": {"reference": "Patient/precision"},
                "prediction": [{"probabilityDecimal": probability}]
            }),
        )
        .await;
    }
    matches(
        server,
        auth,
        "/r5/RiskAssessment?probability=eq0.5",
        &["risk-lower", "risk-near"],
    )
    .await;
    matches(
        server,
        auth,
        "/r5/RiskAssessment?probability=ne0.5",
        &["risk-upper"],
    )
    .await;
}

/// Compare each live reconstruction with its input, then require history and
/// vread to return that same version after deletion (SV2.17a, SV2.21, SV2.21a).
pub async fn history_and_reconstruction(server: &TestServer, auth: &str) {
    const PATH: &str = "/r5/Observation/hist-1";
    let mut versions = Vec::new();
    for (version, status, decimal, expected_status) in
        [("1", "final", "9.60", 201), ("2", "amended", "10.020", 200)]
    {
        let value: Value = serde_json::from_str(decimal).unwrap();
        let mut expected = json!({
            "resourceType": "Observation", "id": "hist-1", "status": status,
            "meta": {"tag": [{"system": "urn:example:source", "code": "synthetic"}]},
            "code": {"text": "Synthetic assay"},
            "valueQuantity": {"value": value, "unit": "mg/dL"},
            "component": [
                {"code": {"text": "Second"}, "valueString": "B"},
                {"code": {"text": "First"}, "valueString": "A"}
            ]
        });
        let written = server
            .put(PATH)
            .add_header("authorization", auth)
            .json(&expected)
            .content_type("application/fhir+json")
            .await;
        assert_eq!(
            written.status_code(),
            expected_status,
            "write {version}: {}",
            written.text()
        );

        let read = server.get(PATH).add_header("authorization", auth).await;
        assert_eq!(read.status_code(), 200);
        let resource = read.json::<Value>();
        // The server assigns the timestamp. Preserve it for comparison across
        // interactions without depending on the clock or its resolution.
        let stamp = resource["meta"]["lastUpdated"]
            .as_str()
            .expect("lastUpdated");
        assert!(stamp.ends_with('Z'), "{stamp}");
        expected["meta"]["versionId"] = json!(version);
        expected["meta"]["lastUpdated"] = json!(stamp);
        assert_eq!(resource["valueQuantity"]["value"].to_string(), decimal);
        assert_eq!(resource, expected, "reconstruction of version {version}");
        versions.push(expected);
    }

    let deleted = server.delete(PATH).add_header("authorization", auth).await;
    assert_eq!(deleted.status_code(), 204);
    let history = format!("{PATH}/_history");
    let res = server.get(&history).add_header("authorization", auth).await;
    assert_eq!(res.status_code(), 200);
    let bundle = res.json::<Value>();
    assert_eq!(bundle["type"], "history");
    assert_eq!(bundle["total"], 3);
    let entries = bundle["entry"].as_array().expect("history entries");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["request"]["method"], "DELETE");
    assert!(entries[0].get("resource").is_none());
    assert_eq!(entries[0]["response"]["etag"], "W/\"3\"");

    for (entry, expected, method) in [
        (&entries[1], &versions[1], "PUT"),
        (&entries[2], &versions[0], "POST"),
    ] {
        let version = expected["meta"]["versionId"].as_str().unwrap();
        assert_eq!(entry["request"]["method"], method);
        assert_eq!(entry["response"]["etag"], format!("W/\"{version}\""));
        assert_eq!(
            entry["response"]["lastModified"],
            expected["meta"]["lastUpdated"]
        );
        assert_eq!(&entry["resource"], expected, "history version {version}");
        let read = server
            .get(&format!("{history}/{version}"))
            .add_header("authorization", auth)
            .await;
        assert_eq!(read.status_code(), 200);
        assert_eq!(&read.json::<Value>(), expected, "vread version {version}");
    }
    for (version, status) in [(3, 410), (99, 404)] {
        let res = server
            .get(&format!("{history}/{version}"))
            .add_header("authorization", auth)
            .await;
        assert_eq!(res.status_code(), status, "vread version {version}");
    }
}
