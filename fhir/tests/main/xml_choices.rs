#![cfg(all(feature = "xml", feature = "r5"))]

use fhir::r5::{meta, resources::Observation};
use fhir::xml::{from_xml, to_xml};
use serde_json::json;

#[test]
fn observation_choices_keep_their_selected_types_in_xml() {
    for (key, value) in [
        ("valueBoolean", json!(false)),
        ("valueInteger", json!(42)),
        ("valueString", json!("42")),
        ("valueCodeableConcept", json!({"coding": [{"code": "abc"}]})),
    ] {
        let observation: Observation = serde_json::from_value(json!({
            "status": "final",
            "code": {"text": "example"},
            (key): value,
        }))
        .unwrap();
        let xml = to_xml(&observation, "Observation");
        let parsed: Observation = from_xml(meta::elements(), &xml).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap()[key], value, "{key}");
    }
}
