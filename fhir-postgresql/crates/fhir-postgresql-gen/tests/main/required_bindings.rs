//! Required value-set bindings at write (`V9.4`, `M3.7`, audit **F-172**): a
//! `code`, `Coding` or `CodeableConcept` bound `required` to a value set the
//! release enumerates must carry a code from it, or the shredder refuses the
//! resource and names the path. Nothing is written on a refusal because
//! shredding happens before any statement runs. A stored resource is not
//! re-checked: `shred_stored`, which `upgrade` uses, skips the check
//! (`V9.4a`).
//!
//! Each refusal below was shown to fail with the check it exercises removed
//! from `shred` (`T11.10`).

use fhir_postgresql_map::error::ShredError;
use fhir_postgresql_map::model::RelMap;
use fhir_postgresql_map::shred::{shred, shred_in_map, shred_stored};
use serde_json::{Value, json};

fn map(release: &str) -> Option<RelMap> {
    let spec = std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../fhir/doc/fhir-specifications"
            ))
        });
    let defs = spec.join(release).join("fhir-definitions-json");
    if !defs.exists() {
        return None;
    }
    Some(fhir_postgresql_gen::generate(&defs, release).expect("generate"))
}

/// The refused path, if `v` was refused for a binding; panics on any other
/// error so a malformed fixture cannot pass as a binding refusal.
fn unbound_path(map: &RelMap, v: &Value) -> Option<String> {
    let rt = v["resourceType"].as_str().expect("resourceType");
    match shred(&map.resources[rt], v) {
        Ok(_) => None,
        Err(ShredError::At { path, msg }) if msg.contains("(V9.4)") => {
            assert!(
                !msg.contains("banana") && !msg.contains("bogus"),
                "the refused code is not echoed: {msg}"
            );
            Some(path)
        }
        Err(e) => panic!("unexpected error for {v}: {e}"),
    }
}

#[test]
fn required_bindings_are_enforced_on_write() {
    let Some(map) = map("r5") else {
        // T11.12: a skip says so. The model family ships these definitions in
        // this repository, so this only happens on a partial checkout.
        eprintln!("skipping: no R5 definitions");
        return;
    };

    // A code primitive: the audit's case.
    let patient = |g: &str| json!({"resourceType": "Patient", "id": "p", "gender": g});
    assert_eq!(unbound_path(&map, &patient("female")), None);
    assert_eq!(
        unbound_path(&map, &patient("banana")).as_deref(),
        Some("gender")
    );
    // Codes are case-sensitive.
    assert_eq!(
        unbound_path(&map, &patient("Female")).as_deref(),
        Some("gender")
    );

    // A code inside a datatype, inside a repeating element.
    let named = |u: &str| {
        json!({"resourceType": "Patient", "id": "p",
        "name": [{"family": "A"}, {"family": "B", "use": u}]})
    };
    assert_eq!(unbound_path(&map, &named("official")), None);
    assert_eq!(
        unbound_path(&map, &named("bogus")).as_deref(),
        Some("name.use")
    );

    // A repeating code primitive: every entry is checked.
    let sp = |base: Value| {
        json!({"resourceType": "SearchParameter", "id": "s",
        "url": "http://example.org/sp", "name": "x", "status": "draft",
        "description": "x", "code": "x", "base": base, "type": "token"})
    };
    assert_eq!(
        unbound_path(&map, &sp(json!(["Patient", "Observation"]))),
        None
    );
    assert_eq!(
        unbound_path(&map, &sp(json!(["Patient", "bogus"]))).as_deref(),
        Some("base")
    );

    // R5 binds Condition.clinicalStatus to a code system published by
    // terminology.hl7.org, which the R5 package does not carry, so R5 cannot
    // enumerate it and does not check it. R4 carries it: see the next test.
    let cs = "http://terminology.hl7.org/CodeSystem/condition-clinical";
    let unchecked = json!({"resourceType": "Condition", "id": "c",
        "clinicalStatus": {"coding": [{"system": cs, "code": "bogus"}]},
        "subject": {"reference": "Patient/p"}});
    assert_eq!(unbound_path(&map, &unchecked), None);

    // A Coding: its code must be in the set under its system.
    let appt = |day: &str| {
        json!({"resourceType": "Appointment", "id": "a", "status": "booked",
        "participant": [{"status": "accepted"}],
        "recurrenceTemplate": [{"recurrenceType": {"text": "monthly"},
            "monthlyTemplate": {"monthInterval": 1,
                "dayOfWeek": {"system": "http://hl7.org/fhir/days-of-week", "code": day}}}]})
    };
    assert_eq!(unbound_path(&map, &appt("mon")), None);
    assert_eq!(
        unbound_path(&map, &appt("bogus")).as_deref(),
        Some("recurrenceTemplate.monthlyTemplate.dayOfWeek")
    );

    // A value set the release cannot enumerate is not checked: Patient's
    // communication.language draws on BCP-47.
    let lang = json!({"resourceType": "Patient", "id": "p", "communication": [{"language":
        {"coding": [{"system": "urn:ietf:bcp:47", "code": "x-not-a-tag"}]}}]});
    assert_eq!(unbound_path(&map, &lang), None);
}

#[test]
fn a_required_codeable_concept_needs_one_coding_in_the_set() {
    let Some(map) = map("r4") else {
        eprintln!("skipping: no R4 definitions");
        return;
    };
    // A CodeableConcept: at least one coding must be in the set, under its
    // system. Text alone is not refused.
    let cs = "http://terminology.hl7.org/CodeSystem/condition-clinical";
    let condition = |status: Value| {
        json!({"resourceType": "Condition", "id": "c",
        "clinicalStatus": status, "subject": {"reference": "Patient/p"}})
    };
    assert_eq!(
        unbound_path(
            &map,
            &condition(json!({"coding": [{"system": cs, "code": "active"}]}))
        ),
        None
    );
    assert_eq!(
        unbound_path(
            &map,
            &condition(json!({"coding": [
                {"system": "http://example.org/local", "code": "x"},
                {"system": cs, "code": "resolved"}
            ]}))
        ),
        None,
        "one coding in the set is enough; the others are translations"
    );
    assert_eq!(
        unbound_path(&map, &condition(json!({"text": "Active"}))),
        None
    );
    assert_eq!(
        unbound_path(
            &map,
            &condition(json!({"coding": [{"system": cs, "code": "bogus"}]}))
        )
        .as_deref(),
        Some("clinicalStatus")
    );
    assert_eq!(
        unbound_path(
            &map,
            &condition(
                json!({"coding": [{"system": "http://example.org/other", "code": "active"}]})
            )
        )
        .as_deref(),
        Some("clinicalStatus"),
        "a code in the set under another system is not in the set"
    );

    // Malformed CodeableConcept / Coding structure must surface its structural
    // error from `walk_obj`, never `(V9.4)`.
    for (bad, want) in [
        (
            json!({"coding": [{"system": cs, "code": 5}]}),
            "expected a string",
        ),
        (json!({"coding": ["not-an-object"]}), "expected objects"),
    ] {
        let err = shred(&map.resources["Condition"], &condition(bad))
            .expect_err("malformed coded element");
        let msg = err.to_string();
        assert!(!msg.contains("(V9.4)"), "misclassified as V9.4: {msg}");
        assert!(msg.contains(want), "unexpected error: {msg}");
    }
}

#[test]
fn a_stored_resource_is_not_rechecked_on_upgrade() {
    let Some(map) = map("r5") else {
        eprintln!("skipping: no R5 definitions");
        return;
    };
    let rm = &map.resources["Patient"];
    // db:R4.6a and V9.4a: what a store already holds moves to a new schema
    // even if a write would now refuse it.
    let held = json!({"resourceType": "Patient", "id": "bad id", "gender": "banana"});
    assert!(shred(rm, &held).is_err());
    let out = shred_stored(rm, &held).expect("a stored resource is carried");
    assert_eq!(out.id.as_deref(), Some("bad id"));
    // Every other check still applies.
    let malformed = json!({"resourceType": "Patient", "id": "p", "gender": 5});
    assert!(shred_stored(rm, &malformed).is_err());
}

#[test]
fn a_contained_resource_is_checked_for_required_bindings() {
    let Some(map) = map("r5") else {
        eprintln!("skipping: no R5 definitions");
        return;
    };
    // V9.4b: a resource in `contained` is checked as a resource of its type.
    let rm = &map.resources["Observation"];
    let observation = |gender: &str| {
        json!({"resourceType": "Observation", "id": "o", "status": "final",
        "code": {"text": "x"},
        "contained": [{"resourceType": "Patient", "id": "p", "gender": gender}]})
    };
    shred_in_map(&map, rm, &observation("female")).expect("a code in the set");

    let bad = observation("banana");
    let err = shred_in_map(&map, rm, &bad).expect_err("a code outside the set");
    assert!(
        matches!(&err, ShredError::At { path, msg }
            if path == "contained[0].gender" && msg.contains("(V9.4)") && !msg.contains("banana")),
        "got {err:?}"
    );
    shred_stored(rm, &bad).expect("a stored resource is carried");
}

/// `V9.1a`: what would be stored unchecked is refused (audit of 2026-12-31).
#[test]
fn nesting_that_no_check_reaches_is_refused() {
    let Some(map) = map("r5") else {
        eprintln!("skipping: no R5 definitions");
        return;
    };
    let rm = &map.resources["Patient"];
    let patient = |key: &str, value: Value| {
        let mut p = json!({"resourceType": "Patient", "id": "p"});
        p[key] = value;
        p
    };
    for (doc, path) in [
        (
            patient(
                "contained",
                json!([{"resourceType": "Patient", "id": "a",
                    "contained": [{"resourceType": "Patient", "id": "b", "gender": "banana"}]}]),
            ),
            "contained[0].contained",
        ),
        (
            patient(
                "extension",
                json!([{"url": "http://ex/a", "extension": [{"valueString": "x"}]}]),
            ),
            "extension[0].extension[0]",
        ),
        (
            patient(
                "extension",
                json!([{"url": "http://ex/a", "extension": {"url": "http://ex/b"}}]),
            ),
            "extension[0].extension",
        ),
    ] {
        match shred_in_map(&map, rm, &doc) {
            Err(ShredError::At { path: at, .. }) => assert_eq!(at, path, "{doc}"),
            other => panic!("{doc} must be refused, got {other:?}"),
        }
        shred_stored(rm, &doc).expect("a stored resource is carried");
    }
}
