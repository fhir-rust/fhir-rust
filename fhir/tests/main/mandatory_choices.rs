//! A `value[x]` element the specification makes mandatory is `Option` in the
//! model (R11.2), so `Validate` has to report its absence (R7.12).

#![cfg(any(feature = "r2", feature = "r4", feature = "r5"))]

use fhir::validate::Validate;
use serde_json::json;

fn missing(issues: &[fhir::validate::ValidationIssue], path: &str) -> bool {
    issues
        .iter()
        .any(|i| i.path == path && i.message.starts_with("cardinality: "))
}

#[cfg(feature = "r5")]
#[test]
fn r5_reports_an_absent_mandatory_choice_at_its_path() {
    use fhir::r5::types::UsageContext;
    let absent: UsageContext = serde_json::from_value(json!({"code": {"code": "focus"}})).unwrap();
    assert!(
        missing(&absent.validate(), "value"),
        "{:?}",
        absent.validate()
    );

    let present: UsageContext = serde_json::from_value(
        json!({"code": {"code": "focus"}, "valueReference": {"reference": "Group/1"}}),
    )
    .unwrap();
    assert!(
        !missing(&present.validate(), "value"),
        "{:?}",
        present.validate()
    );
}

/// `Observation.value[x]` is `0..1`.
#[cfg(feature = "r5")]
#[test]
fn an_optional_choice_may_be_absent() {
    let observation = fhir::r5::resources::observation::Observation::default();
    assert!(!missing(&observation.validate(), "value"));
}

#[cfg(feature = "r4")]
#[test]
fn r4_prescription_with_no_medication_is_not_valid() {
    use fhir::r4::resources::medication_request::MedicationRequest;
    let request: MedicationRequest = serde_json::from_value(json!({
        "resourceType": "MedicationRequest", "status": "active", "intent": "order",
        "subject": {"reference": "Patient/1"}
    }))
    .unwrap();
    assert!(
        missing(&request.validate(), "medication"),
        "{:?}",
        request.validate()
    );
}

#[cfg(feature = "r2")]
#[test]
fn r2_order_with_no_medication_is_not_valid() {
    let order = fhir::r2::resources::medication_order::MedicationOrder::default();
    assert!(
        missing(&order.validate(), "medication"),
        "{:?}",
        order.validate()
    );
}

/// A backbone element, deep enough that rustfmt wraps the field's type.
#[cfg(feature = "r4")]
#[test]
fn a_mandatory_choice_inside_a_backbone_element_is_reported() {
    use fhir::r4::resources::medication_knowledge::MedicationKnowledgeAdministrationGuidelinesPatientCharacteristics as Characteristics;
    let absent = Characteristics::default();
    assert!(
        missing(&absent.validate(), "characteristic"),
        "{:?}",
        absent.validate()
    );
}

#[cfg(feature = "r5")]
#[test]
fn a_choice_that_is_not_an_object_is_refused_by_name() {
    let e = serde_json::from_value::<fhir::r5::types::annotation::AnnotationAuthor>(
        serde_json::json!(7),
    )
    .expect_err("a number")
    .to_string();
    assert!(e.contains("AnnotationAuthor choice element"), "{e}");
}
