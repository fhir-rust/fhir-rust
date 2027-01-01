//! A `required` binding is honoured whether or not the model made an enum of
//! its value set (audit 2026-12-31, finding 15). `Validate` sees only the
//! enums, so these lists come from the FHIR® specification, not from the model:
//! the database stores check the same ones on write.

use fhir_fake::{FakeRelease, Generator, Options};
use serde_json::Value;

/// Every value at the dotted `path` below `value`, through arrays.
fn at<'a>(value: &'a Value, path: &str) -> Vec<&'a Value> {
    match value {
        Value::Array(items) => items.iter().flat_map(|v| at(v, path)).collect(),
        _ if path.is_empty() => vec![value],
        _ => {
            let (head, rest) = path.split_once('.').unwrap_or((path, ""));
            value.get(head).map_or_else(Vec::new, |v| at(v, rest))
        }
    }
}

/// Draw `resource_type` over many seeds and require every value at `path` to be
/// one of `allowed`.
fn drawn_from<R: FakeRelease>(resource_type: &str, path: &str, allowed: &[&str]) {
    let mut seen = 0;
    for seed in 0..60 {
        let mut generator = Generator::<R>::with_options(seed, Options::dense());
        let resource = generator.resource(resource_type).expect(resource_type);
        let json = serde_json::to_value(&resource).expect("serializes");
        for code in at(&json, path) {
            seen += 1;
            assert!(
                code.as_str().is_some_and(|c| allowed.contains(&c)),
                "{} {resource_type}.{path}: {code} is not in {allowed:?}",
                R::LABEL
            );
        }
    }
    assert!(
        seen > 0,
        "{} {resource_type}.{path} was never drawn",
        R::LABEL
    );
}

#[cfg(feature = "r5")]
#[test]
fn a_code_with_no_enum_is_taken_from_its_value_set() {
    use fhir_fake::r5::R5;
    drawn_from::<R5>(
        "Immunization",
        "status",
        &["completed", "entered-in-error", "not-done"],
    );
    drawn_from::<R5>(
        "AdverseEvent",
        "status",
        &["in-progress", "completed", "entered-in-error", "unknown"],
    );
    drawn_from::<R5>(
        "CarePlan",
        "intent",
        &["proposal", "plan", "order", "option", "directive"],
    );
    drawn_from::<R5>(
        "AppointmentResponse",
        "participantStatus",
        &[
            "accepted",
            "declined",
            "tentative",
            "needs-action",
            "entered-in-error",
        ],
    );
}

#[cfg(feature = "r5")]
#[test]
fn a_bound_codeable_concept_names_a_code_of_its_value_set() {
    use fhir_fake::r5::R5;
    drawn_from::<R5>(
        "Condition",
        "clinicalStatus.coding.code",
        &[
            "active",
            "recurrence",
            "relapse",
            "inactive",
            "remission",
            "resolved",
            "unknown",
        ],
    );
    drawn_from::<R5>(
        "Condition",
        "clinicalStatus.coding.system",
        &["http://terminology.hl7.org/CodeSystem/condition-clinical"],
    );
}
