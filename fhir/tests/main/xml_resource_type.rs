//! `resourceType` is also the name of ordinary elements: XML must keep them,
//! and must not read their parent as an embedded resource (R6.12).

#![cfg(feature = "xml")]

use serde_json::{Value, json};

macro_rules! round_trips {
    ($release:ident, $doc:expr) => {{
        let doc: Value = $doc;
        let name = doc["resourceType"].as_str().unwrap();
        let xml = fhir::xml::to_xml(&doc, name);
        let table = fhir::$release::meta::elements();
        let back = fhir::xml::xml_to_value(table, &xml).expect("well-formed XML");
        assert_eq!(back, doc, "\n{xml}");
    }};
}

#[cfg(feature = "r4")]
#[test]
fn a_string_element_called_resource_type_is_not_an_embedded_resource() {
    round_trips!(
        r4,
        json!({
            "resourceType": "ExampleScenario", "status": "draft",
            "instance": [{"resourceId": "p1", "resourceType": "Patient", "name": "Ann"}]
        })
    );
}

#[cfg(feature = "r5")]
#[test]
fn a_repeating_element_called_resource_type_is_not_dropped() {
    round_trips!(
        r5,
        json!({
            "resourceType": "Consent", "status": "active",
            "provision": [{"resourceType": [{"code": "Patient"}, {"code": "Observation"}]}]
        })
    );
}

#[cfg(feature = "r3")]
#[test]
fn a_coded_element_called_resource_type_is_not_dropped() {
    round_trips!(
        r3,
        json!({
            "resourceType": "Claim",
            "payee": {"resourceType": {"code": "organization"}}
        })
    );
}

/// Real embedded resources still get their wrapper element.
#[cfg(feature = "r4")]
#[test]
fn embedded_resources_are_still_wrapped() {
    let patient = json!({"resourceType": "Patient", "id": "p1", "active": true});
    for doc in [
        json!({"resourceType": "Bundle", "type": "collection",
               "entry": [{"resource": patient.clone()}]}),
        json!({"resourceType": "Bundle", "type": "batch-response",
               "entry": [{"response": {"status": "200", "outcome": patient.clone()}}]}),
        json!({"resourceType": "Observation", "status": "final", "code": {"text": "x"},
               "contained": [patient.clone()]}),
        json!({"resourceType": "Parameters",
               "parameter": [{"name": "a", "resource": patient.clone()}]}),
    ] {
        let name = doc["resourceType"].as_str().unwrap();
        let xml = fhir::xml::to_xml(&doc, name);
        assert!(xml.contains("<Patient>"), "{xml}");
        round_trips!(r4, doc);
    }
}
