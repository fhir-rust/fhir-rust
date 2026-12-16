//! `T50b`: `Resource.id` syntax validation (`[A-Za-z0-9\-.]{1,64}`) vs `Element.id`.

#![cfg(feature = "r5")]

use fhir::r5::resources::{Patient, StructureDefinition};
use fhir::r5::types;
use fhir::r5::validate::Validate;

#[test]
fn resource_id_accepts_valid_ids_and_rejects_invalid_ones() {
    for good in ["pat-1.a", "0", "A.b-9", &"a".repeat(64)] {
        let p = Patient {
            id: Some(types::String(good.to_string())),
            ..Default::default()
        };
        let issues = p.validate();
        assert!(
            issues.is_empty(),
            "expected valid id {good:?} to pass, got {issues:?}"
        );
    }

    for bad in [
        "",
        "bad/slash",
        "bad space",
        "bad_underscore",
        &"a".repeat(65),
    ] {
        let p = Patient {
            id: Some(types::String(bad.to_string())),
            ..Default::default()
        };
        let issues = p.validate();
        assert!(
            issues.iter().any(|i| i.path == "id"),
            "expected invalid id {bad:?} to fail at path 'id', got {issues:?}"
        );
    }
}

#[test]
fn element_definition_slice_id_is_not_rejected_by_resource_id_rule() {
    // FHIR types `Element.id` as `System.String`, not `id`, and official
    // StructureDefinitions carry slice ids such as `Composition.section:procedure`.
    let sd: StructureDefinition = serde_json::from_value(serde_json::json!({
        "resourceType": "StructureDefinition",
        "id": "sd-1",
        "url": "http://example.org/sd",
        "name": "Example",
        "status": "draft",
        "kind": "resource",
        "abstract": false,
        "type": "Composition",
        "differential": {
            "element": [{
                "id": "Composition.section:procedure",
                "path": "Composition.section"
            }]
        }
    }))
    .expect("deserialize StructureDefinition");
    let issues: Vec<_> = sd
        .validate()
        .into_iter()
        .filter(|i| i.path == "id")
        .collect();
    assert!(
        issues.is_empty(),
        "resource id check must not fire on ElementDefinition.id: {issues:?}"
    );
}
