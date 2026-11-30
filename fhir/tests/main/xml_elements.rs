#![cfg(all(feature = "xml", feature = "r5"))]

use fhir::r5::{meta, resources::Patient};
use fhir::xml::{from_xml, to_xml, xml_to_value};
use serde_json::json;

#[test]
fn an_empty_patient_round_trips() {
    let patient = Patient::default();
    let xml = to_xml(&patient, "Patient");
    let parsed: Patient = from_xml(meta::elements(), &xml).unwrap();
    assert_eq!(parsed, patient);
    assert_eq!(
        xml_to_value(meta::elements(), &xml).unwrap(),
        json!({"resourceType": "Patient"})
    );
}

#[test]
fn explicitly_closed_primitives_keep_their_values_and_siblings() {
    let xml = r#"<Patient xmlns="http://hl7.org/fhir">
        <active value="false"></active>
        <name><given value="A"></given><given value="B"/></name>
    </Patient>"#;
    let patient: Patient = from_xml(meta::elements(), xml).unwrap();
    assert_eq!(
        serde_json::to_value(patient).unwrap(),
        json!({"active": false, "name": [{"given": ["A", "B"]}]})
    );
}

#[test]
fn an_unclosed_resource_or_primitive_is_an_error() {
    for xml in ["<Patient>", r#"<Patient><active value="false">"#] {
        assert!(xml_to_value(meta::elements(), xml).is_err(), "{xml}");
    }
}

#[test]
fn xml_attributes_preserve_text_and_extension_urls() {
    let patient: Patient = serde_json::from_value(json!({
        "name": [{"text": "A & B < \"C\">\tD\r\nE &amp;"}],
        "extension": [{
            "url": "https://example.org/extension?a=1&b=2",
            "valueString": "O'Brien"
        }]
    }))
    .unwrap();
    let xml = to_xml(&patient, "Patient");
    assert_eq!(
        from_xml::<Patient>(meta::elements(), &xml).unwrap(),
        patient
    );
}

#[test]
fn references_are_decoded_once_before_primitive_coercion() {
    let xml = "<Patient><active value='&#x66;alse'/><name id='n&#49;'>\
               <text value='A\r\nB&#10;C&amp;lt;'/></name></Patient>";
    assert_eq!(
        xml_to_value(meta::elements(), xml).unwrap(),
        json!({"resourceType": "Patient", "active": false, "name": [{"id": "n1", "text": "A B\nC&lt;"}]})
    );
}

#[test]
fn literal_line_separators_follow_the_declared_xml_version() {
    for (version, expected) in [("1.0", "A\u{2028}B"), ("1.1", "A B")] {
        let xml = format!(
            "<?xml version='{version}'?><Patient><name><text value='A\u{2028}B'/></name></Patient>"
        );
        let value = xml_to_value(meta::elements(), &xml).unwrap();
        assert_eq!(value["name"][0]["text"], expected);
    }
}

#[test]
fn malformed_attributes_return_an_xml_error() {
    for xml in [
        "<Patient id='first' id='second'/>",
        "<Patient><name><text value='&unknown;'/></name></Patient>",
    ] {
        assert!(matches!(
            xml_to_value(meta::elements(), xml),
            Err(fhir::xml::XmlError::Xml(_))
        ));
    }
}

#[test]
fn nested_questionnaire_items_keep_their_types_and_cardinalities() {
    use fhir::r5::resources::Questionnaire;

    let questionnaire: Questionnaire = serde_json::from_value(json!({
        "status": "active",
        "item": [{"linkId": "group", "type": "group", "item": [
            {"linkId": "subgroup", "type": "group", "item": [
                {"linkId": "question", "type": "string", "required": true, "maxLength": 20}
            ]}
        ]}]
    }))
    .unwrap();
    let xml = to_xml(&questionnaire, "Questionnaire");
    let parsed: Questionnaire = from_xml(meta::elements(), &xml).unwrap();
    assert_eq!(parsed, questionnaire);
}

#[test]
fn test_script_operations_use_the_definition_from_setup() {
    use fhir::r5::resources::TestScript;

    let script: TestScript = serde_json::from_value(json!({
        "name": "Example", "status": "draft",
        "test": [{"action": [{"operation": {
            "encodeRequestUrl": false,
            "requestHeader": [{"field": "Accept", "value": "application/fhir+json"}]
        }}]}]
    }))
    .unwrap();
    let xml = to_xml(&script, "TestScript");
    let parsed: TestScript = from_xml(meta::elements(), &xml).unwrap();
    assert_eq!(parsed, script);
}

#[test]
fn embedded_resources_in_bundle_and_contained_round_trip() {
    use fhir::r5::resources::Bundle;

    let bundle: Bundle = serde_json::from_value(json!({
        "type": "collection",
        "entry": [{
            "resource": {
                "resourceType": "Patient",
                "id": "p1",
                "active": true,
                "contained": [{
                    "resourceType": "Organization",
                    "id": "org1",
                    "name": "Clinic"
                }]
            }
        }]
    }))
    .unwrap();
    let xml = to_xml(&bundle, "Bundle");
    assert!(xml.contains("<resource><Patient>"), "{xml}");
    assert!(xml.contains("<id value=\"p1\"/>"), "{xml}");
    assert!(
        xml.contains("<contained><Organization><id value=\"org1\"/>"),
        "{xml}"
    );
    let parsed: Bundle = from_xml(meta::elements(), &xml).unwrap();
    assert_eq!(parsed, bundle);
}

#[test]
fn primitive_id_and_extensions_round_trip_singular_and_repeating() {
    let patient: Patient = serde_json::from_value(json!({
        "birthDate": "1980-01-01",
        "_birthDate": {
            "id": "bd1",
            "extension": [{
                "url": "https://example.org/ext",
                "valueString": "approx"
            }]
        },
        "name": [{
            "given": ["Alice", null, "Carol"],
            "_given": [
                null,
                {"extension": [{"url": "https://example.org/data-absent", "valueCode": "masked"}]},
                {"id": "g3"}
            ]
        }]
    }))
    .unwrap();
    let xml = to_xml(&patient, "Patient");
    assert!(
        xml.contains("<birthDate id=\"bd1\" value=\"1980-01-01\">"),
        "{xml}"
    );
    let parsed: Patient = from_xml(meta::elements(), &xml).unwrap();
    assert_eq!(parsed, patient);
}
