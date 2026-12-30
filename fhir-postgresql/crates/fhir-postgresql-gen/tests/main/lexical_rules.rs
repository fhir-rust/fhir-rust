//! Primitive lexical rules at write (`V9.1a`, audit **F-190**): a value outside
//! its FHIR primitive type's lexical space is refused by path, without being
//! echoed. A stored resource is not re-checked: `shred_stored`, which `upgrade`
//! uses, skips the check.
//!
//! Each refusal below was shown to fail with `check_lexical` removed from
//! `shred`, and each type's row with its arm removed from the generator's
//! `lexical_of` (`T11.10`).

use fhir_postgresql_map::error::ShredError;
use fhir_postgresql_map::model::{ElemKind, Lexical, RelMap};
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
        // T11.12: a skip says so.
        eprintln!("skipping: no {release} definitions");
        return None;
    }
    Some(fhir_postgresql_gen::generate(&defs, release).expect("generate"))
}

/// The refused path, if `v` was refused for a lexical rule; panics on any
/// other error, so a malformed fixture cannot pass as a lexical refusal.
fn refused_path(map: &RelMap, v: &Value) -> Option<String> {
    let rt = v["resourceType"].as_str().expect("resourceType");
    match shred(&map.resources[rt], v) {
        Ok(_) => None,
        Err(ShredError::At { path, msg }) if msg.contains("(V9.1a)") => {
            assert!(!msg.contains("banana"), "the value is not echoed: {msg}");
            shred_stored(&map.resources[rt], v).expect("a stored resource is carried");
            Some(path)
        }
        Err(e) => panic!("unexpected error for {v}: {e}"),
    }
}

/// Every type with a rule, through `Parameters.parameter.value[x]`, in every
/// release that has the type.
#[test]
fn each_primitive_type_is_checked_in_every_release() {
    // `json!(-0)` is `0`; only parsing keeps the sign.
    let negative_zero = serde_json::from_str("-0").expect("a JSON number");
    let cases = [
        ("Integer", negative_zero, json!(0), "r3 r4 r5"),
        ("PositiveInt", json!(0), json!(1), "r3 r4 r5"),
        ("UnsignedInt", json!(-1), json!(0), "r3 r4 r5"),
        ("Time", json!("banana"), json!("08:30:00"), "r3 r4 r5"),
        (
            "Instant",
            json!("2024-01-15"),
            json!("2024-01-15T08:30:00Z"),
            "r3 r4 r5",
        ),
        ("Uri", json!("ban ana"), json!("urn:x"), "r3 r4 r5"),
        ("Url", json!("ban ana"), json!("http://x.org"), "r4 r5"),
        (
            "Canonical",
            json!("ban ana"),
            json!("http://x.org|1"),
            "r4 r5",
        ),
        ("Oid", json!("1.2.3"), json!("urn:oid:1.2.3"), "r3 r4 r5"),
        (
            "Uuid",
            json!("banana"),
            json!("urn:uuid:c757873d-ec9a-4326-a141-556f43239520"),
            "r4 r5",
        ),
        ("Code", json!(" banana"), json!("a b"), "r3 r4 r5"),
        ("Id", json!("ban_ana"), json!("a-1"), "r3 r4 r5"),
        (
            "Base64Binary",
            json!("banana"),
            json!("SGVsbG8="),
            "r3 r4 r5",
        ),
        ("Integer64", json!("007"), json!("7"), "r5"),
        // No rule of their own (V9.1c).
        ("String", Value::Null, json!(" banana\t"), "r3 r4 r5"),
        ("Markdown", Value::Null, json!(" banana\t"), "r3 r4 r5"),
    ];
    for release in ["r3", "r4", "r5"] {
        let Some(map) = map(release) else { continue };
        for (ty, bad, good, releases) in &cases {
            if !releases.contains(release) {
                continue;
            }
            let key = format!("value{ty}");
            let doc = |v: &Value| {
                json!({"resourceType": "Parameters", "id": "p",
                    "parameter": [{"name": "n", key.as_str(): v}]})
            };
            assert_eq!(refused_path(&map, &doc(good)), None, "{release} {ty}");
            if !bad.is_null() {
                assert_eq!(
                    refused_path(&map, &doc(bad)),
                    Some(format!("parameter.{key}")),
                    "{release} {ty}"
                );
            }
        }
    }
}

/// The audit's two cases, and one in a repeating element.
#[test]
fn the_reported_values_are_refused() {
    let Some(map) = map("r5") else { return };
    let patient = |rank: i64| {
        json!({"resourceType": "Patient", "id": "p",
            "telecom": [{"value": "1"}, {"value": "2", "rank": rank}]})
    };
    assert_eq!(refused_path(&map, &patient(1)), None);
    assert_eq!(
        refused_path(&map, &patient(-5)).as_deref(),
        Some("telecom.rank")
    );
    let observation = json!({"resourceType": "Observation", "id": "o", "status": "final",
        "code": {"text": "x"}, "valueTime": "banana"});
    assert_eq!(
        refused_path(&map, &observation).as_deref(),
        Some("valueTime")
    );
    let questionnaire = json!({"resourceType": "Questionnaire", "id": "q", "status": "draft",
        "derivedFrom": ["http://example.org/a", "ban ana"]});
    assert_eq!(
        refused_path(&map, &questionnaire).as_deref(),
        Some("derivedFrom")
    );
}

/// A kind the generator never emits is a rule that never runs.
#[test]
fn every_kind_reaches_the_bundled_map() {
    for version in RelMap::bundled_versions() {
        let map = RelMap::bundled(version).expect("bundled map");
        for kind in [
            Lexical::PositiveInt,
            Lexical::UnsignedInt,
            Lexical::Time,
            Lexical::Instant,
            Lexical::Uri,
            Lexical::Oid,
            Lexical::Uuid,
            Lexical::Code,
            Lexical::Id,
            Lexical::Base64Binary,
        ] {
            // R3 defines `uuid` but no element or open choice uses it.
            if (*version, kind) == ("r3", Lexical::Uuid) {
                continue;
            }
            let used = |k: &ElemKind| matches!(k, ElemKind::Prim(pc) if pc.lexical == Some(kind));
            let found = map
                .resources
                .values()
                .flat_map(|rm| &rm.nodes)
                .flat_map(|n| &n.elems)
                .any(|e| match &e.kind {
                    ElemKind::Choice(vs) => vs.iter().any(|v| used(&v.kind)),
                    k => used(k),
                });
            assert!(found, "{version}: no element carries {kind:?}");
        }
    }
}

/// `V9.1a` inside extensions, nested extensions, and contained resources (**F-190**).
#[test]
fn extensions_and_contained_resources_are_checked_on_write_only() {
    let Some(map) = map("r5") else { return };
    let rm = &map.resources["Patient"];

    // 1. Bad primitive value inside a top-level extension.
    let bad_ext = json!({
        "resourceType": "Patient",
        "id": "p1",
        "extension": [{"url": "http://example.org/e", "valuePositiveInt": 0}]
    });
    let err = shred(rm, &bad_ext).expect_err("bad valuePositiveInt in extension");
    assert!(
        matches!(&err, ShredError::At { path, msg } if path == "extension[0].valuePositiveInt" && msg.contains("(V9.1a)")),
        "unexpected error: {err}"
    );
    shred_stored(rm, &bad_ext).expect("stored extension is carried");

    // 2. Partial instant inside a nested extension.
    let bad_nested = json!({
        "resourceType": "Patient",
        "id": "p2",
        "extension": [{
            "url": "http://example.org/outer",
            "extension": [{"url": "inner", "valueInstant": "2024-01-15T10:00:00"}]
        }]
    });
    let err = shred(rm, &bad_nested).expect_err("partial instant in nested extension");
    assert!(
        matches!(&err, ShredError::At { path, msg } if path == "extension[0].extension[0].valueInstant" && msg.contains("(V9.1a)")),
        "unexpected error: {err}"
    );
    shred_stored(rm, &bad_nested).expect("stored nested extension is carried");

    // 3. Invalid extension url (contains space).
    let bad_url = json!({
        "resourceType": "Patient",
        "id": "p3",
        "extension": [{"url": "http://example.org/bad url", "valueString": "ok"}]
    });
    let err = shred(rm, &bad_url).expect_err("bad url in extension");
    assert!(
        matches!(&err, ShredError::At { path, msg } if path == "extension[0].url" && msg.contains("(V9.1a)")),
        "unexpected error: {err}"
    );
    shred_stored(rm, &bad_url).expect("stored bad extension url is carried");

    // 4. Bad lexical value inside a contained resource (checked via shred_in_map).
    let bad_contained = json!({
        "resourceType": "Patient",
        "id": "p4",
        "contained": [{
            "resourceType": "Patient",
            "id": "c1",
            "telecom": [{"value": "555-1234", "rank": -5}]
        }]
    });
    let err = shred_in_map(&map, rm, &bad_contained).expect_err("bad rank in contained resource");
    assert!(
        matches!(&err, ShredError::At { path, msg } if path == "contained[0].telecom.rank" && msg.contains("(V9.1a)")),
        "unexpected error: {err}"
    );
    shred_stored(rm, &bad_contained).expect("stored contained resource is carried");

    // 5. Partial instant on a top-level `meta.lastUpdated` field.
    let bad_instant = json!({
        "resourceType": "Patient",
        "id": "p5",
        "meta": {"lastUpdated": "2024-01-15"}
    });
    let err = shred(rm, &bad_instant).expect_err("partial instant in meta.lastUpdated");
    assert!(
        matches!(&err, ShredError::At { path, msg } if path == "meta.lastUpdated" && msg.contains("(V9.1a)")),
        "unexpected error: {err}"
    );
    shred_stored(rm, &bad_instant).expect("stored partial instant is carried");

    // 6. Valid extension + valid contained resource + valid full instant pass.
    let good = json!({
        "resourceType": "Patient",
        "id": "p6",
        "meta": {"lastUpdated": "2024-01-15T10:20:30Z"},
        "extension": [{
            "url": "http://example.org/outer",
            "extension": [{"url": "inner", "valueInstant": "2024-01-15T10:20:30+02:00"}]
        }],
        "contained": [{
            "resourceType": "Patient",
            "id": "c1",
            "telecom": [{"value": "555-1234", "rank": 1}]
        }]
    });
    shred_in_map(&map, rm, &good).expect("valid resource passes");
}
