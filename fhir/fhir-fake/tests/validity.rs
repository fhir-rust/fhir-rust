//! Every resource type of every enabled release validates, over several seeds
//! and option presets; messages are well-formed; output is reproducible and
//! marked synthetic; and the walk is right first time nearly always, so the
//! retry loop is a safety net rather than the mechanism.
//!
//! Run all releases with `cargo test -p fhir-fake --all-features`.

use fhir_fake::{Error, FakeRelease, Generator, Options, SYNTHETIC_TAG_CODE, SYNTHETIC_TAG_SYSTEM};
use serde_json::Value;

/// The presets every type is drawn under.
fn presets() -> [Options; 3] {
    [Options::minimal(), Options::default(), Options::dense()]
}

/// Draw every type of `R` under every preset for `seeds` seeds.
fn every_type_validates<R: FakeRelease>(seeds: u64) {
    for (p, preset) in presets().into_iter().enumerate() {
        for seed in 0..seeds {
            let mut generator = Generator::<R>::with_options(seed * 7 + p as u64, preset);
            for name in R::resource_types() {
                let resource = generator.resource(name).unwrap_or_else(|e| {
                    panic!("{} {name} (seed {seed}, preset {p}): {e}", R::LABEL)
                });
                // `resource` already passed Validate inside the generator; check
                // the claim from outside, through a JSON round trip.
                let json = serde_json::to_value(&resource).expect("serialize");
                assert_eq!(json["resourceType"], *name);
                let back: R::Resource = serde_json::from_value(json).expect("re-parse");
                let issues = R::validate(&back);
                assert!(issues.is_empty(), "{} {name}: {issues:?}", R::LABEL);
            }
        }
    }
}

/// How often a single draw (no retries) fails, across every type and preset.
fn first_attempt_failure_rate<R: FakeRelease>() -> f64 {
    let (mut failed, mut total) = (0_u32, 0_u32);
    for (p, preset) in presets().into_iter().enumerate() {
        let mut generator =
            Generator::<R>::with_options(1000 + p as u64, preset.with_max_attempts(1));
        for name in R::resource_types() {
            total += 1;
            if generator.resource(name).is_err() {
                failed += 1;
            }
        }
    }
    f64::from(failed) / f64::from(total)
}

fn messages_are_well_formed<R: FakeRelease>() {
    let mut generator = Generator::<R>::new(9);
    for focus in 0..4 {
        let bundle = generator
            .message(focus)
            .unwrap_or_else(|e| panic!("{}: {e}", R::LABEL));
        let json = serde_json::to_value(&bundle).expect("serialize");
        assert_eq!(json["resourceType"], "Bundle");
        assert_eq!(json["type"], "message");
        let entries = json["entry"].as_array().expect("entries");
        assert_eq!(entries[0]["resource"]["resourceType"], "MessageHeader");
        let header = &entries[0]["resource"];
        let key = if header.get("data").is_some() {
            "data"
        } else {
            "focus"
        };
        let refs: Vec<&Value> = header[key]
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        assert_eq!(
            refs.len(),
            entries.len() - 1,
            "{}: every focus entry is referenced",
            R::LABEL
        );
        for (r, entry) in refs.iter().zip(&entries[1..]) {
            assert_eq!(r["reference"], entry["fullUrl"]);
            assert!(entry["fullUrl"].as_str().unwrap().starts_with("urn:uuid:"));
        }
    }
}

fn output_is_reproducible_and_marked<R: FakeRelease>() {
    let draw = |seed| {
        let mut generator = Generator::<R>::new(seed);
        (0..5)
            .map(|_| serde_json::to_string(&generator.any_resource().expect("draw")).expect("json"))
            .collect::<Vec<_>>()
    };
    assert_eq!(draw(3), draw(3), "{}: same seed, same stream", R::LABEL);
    assert_ne!(draw(3), draw(4), "{}: different seeds diverge", R::LABEL);

    for text in draw(5) {
        let json: Value = serde_json::from_str(&text).unwrap();
        let meta = &json["meta"];
        assert_eq!(meta["security"][0]["code"], "HTEST", "{}: {text}", R::LABEL);
        assert_eq!(meta["security"][0]["system"], R::ACT_REASON_SYSTEM);
        assert_eq!(meta["tag"][0]["system"], SYNTHETIC_TAG_SYSTEM);
        assert_eq!(meta["tag"][0]["code"], SYNTHETIC_TAG_CODE);
    }
}

fn unknown_types_are_reported<R: FakeRelease>() {
    let mut generator = Generator::<R>::new(0);
    match generator.resource("NotAResource") {
        Err(Error::UnknownResourceType { release, name }) => {
            assert_eq!(release, R::LABEL);
            assert_eq!(name, "NotAResource");
        }
        other => panic!("expected UnknownResourceType, got {other:?}"),
    }
    // Abstract bases cannot be instantiated.
    assert!(generator.resource("DomainResource").is_err());
}

macro_rules! release_tests {
    ($feature:literal, $module:ident, $marker:ident) => {
        #[cfg(feature = $feature)]
        mod $module {
            use fhir_fake::$module::$marker;

            #[test]
            fn every_resource_type_validates() {
                super::every_type_validates::<$marker>(3);
            }

            #[test]
            fn the_walk_is_right_first_time_nearly_always() {
                let rate = super::first_attempt_failure_rate::<$marker>();
                // Measured at 0% for every release when this was written. The
                // ceiling leaves room for the rare model/meta disagreement
                // (a typed field stricter than its cardinality) without
                // letting a broken walk hide behind retries.
                assert!(
                    rate <= 0.02,
                    "{}: {:.1}% of first draws failed",
                    stringify!($marker),
                    rate * 100.0
                );
            }

            #[test]
            fn messages_are_well_formed() {
                super::messages_are_well_formed::<$marker>();
            }

            #[test]
            fn output_is_reproducible_and_marked() {
                super::output_is_reproducible_and_marked::<$marker>();
            }

            #[test]
            fn unknown_types_are_reported() {
                super::unknown_types_are_reported::<$marker>();
            }
        }
    };
}

release_tests!("r2", r2, R2);
release_tests!("r3", r3, R3);
release_tests!("r4", r4, R4);
release_tests!("r4b", r4b, R4B);
release_tests!("r5", r5, R5);
release_tests!("r6", r6, R6);

/// Two R5 fields the specification makes optional (`0..*`) were typed as
/// required `Vec`s in the hand-tended model, so valid JSON omitting them did
/// not deserialize. This generator found both; this pins the fix.
#[cfg(feature = "r5")]
#[test]
fn r5_optional_lists_found_by_the_generator_stay_optional() {
    let json = serde_json::json!({
        "resourceType": "AdministrableProductDefinition",
        "status": "active",
        "routeOfAdministration": [{
            "code": { "text": "oral" },
            "targetSpecies": [{ "code": { "text": "cattle" } }]
        }]
    });
    let parsed: Result<fhir_fake::r5::resources::Resource, _> = serde_json::from_value(json);
    assert!(parsed.is_ok(), "{parsed:?}");

    let json = serde_json::json!({
        "resourceType": "MedicationKnowledge",
        "indicationGuideline": [{
            "dosingGuideline": [{ "treatmentIntent": { "text": "x" } }]
        }]
    });
    let parsed: Result<fhir_fake::r5::resources::Resource, _> = serde_json::from_value(json);
    assert!(parsed.is_ok(), "{parsed:?}");
}

#[test]
fn a_misspelt_type_is_refused_even_when_another_would_be_chosen() {
    for seed in 0..20 {
        let mut generator = Generator::<fhir_fake::r5::R5>::new(seed);
        let result = generator.one_of(&["Patient", "Pateint"]);
        assert!(
            matches!(result, Err(Error::UnknownResourceType { .. })),
            "seed {seed}"
        );
    }
}

#[test]
fn a_message_has_as_many_focus_resources_as_asked() {
    for seed in 0..100 {
        let mut generator = Generator::<fhir_fake::r5::R5>::with_options(seed, Options::minimal());
        let message = serde_json::to_value(generator.message(2).unwrap()).unwrap();
        assert_eq!(message["entry"].as_array().unwrap().len(), 3, "seed {seed}");
    }
}

#[test]
fn an_absurd_repeat_limit_set_directly_is_not_honoured() {
    let options = Options {
        fill: 0.2,
        max_depth: 1,
        max_repeat: usize::MAX,
        ..Options::default()
    };
    let mut generator = Generator::<fhir_fake::r5::R5>::with_options(1, options);
    generator.resource("Patient").unwrap();
}

/// Nested resources keep their keys sorted, so a seed gives the same bytes
/// whether or not the build enables `serde_json/preserve_order`. Run with
/// that feature to see this test bite.
#[test]
fn nested_resources_have_sorted_keys() {
    fn check(value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                assert!(
                    map.keys().is_sorted(),
                    "{:?}",
                    map.keys().collect::<Vec<_>>()
                );
                map.values().for_each(check);
            }
            serde_json::Value::Array(items) => items.iter().for_each(check),
            _ => {}
        }
    }
    let mut generator = Generator::<fhir_fake::r5::R5>::new(5);
    let bundle = generator.message(2).unwrap();
    let json = serde_json::to_value(&bundle).unwrap();
    for entry in json["entry"].as_array().unwrap() {
        check(&entry["resource"]);
    }
}

/// Every value bound `required` to a value set the release lists is one of the
/// listed codes, in every resource of the release, whatever `Validate` sees.
fn every_bound_value_is_listed<R: FakeRelease>() {
    let table = R::elements();
    let mut checked = 0;
    for seed in 0..2 {
        let mut generator = Generator::<R>::with_options(seed, Options::dense());
        for name in R::resource_types() {
            let resource = generator.resource(name).expect(name);
            let json = serde_json::to_value(&resource).expect("serializes");
            check_bound::<R>(table, &json, name, &mut checked);
        }
    }
    assert!(checked > 100, "{}: only {checked} bound values", R::LABEL);
}

/// Walk the members of `value`, which sits at `context` in the element table.
fn check_bound<R: FakeRelease>(
    table: &'static [fhir_core::meta::ElementMeta],
    value: &Value,
    context: &str,
    checked: &mut usize,
) {
    use fhir_core::meta::{self, BindingStrength};
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, child) in object {
        let path = format!("{context}.{key}");
        let Some(element) = meta::resolve(table, &path, context, key) else {
            continue;
        };
        let code_type = if element.is_choice() {
            let suffix = meta::choice_suffix(element, key).expect(key);
            element
                .type_codes()
                .find(|c| c.eq_ignore_ascii_case(suffix))
        } else {
            element.type_codes().next()
        };
        let next = match element.content_reference {
            Some(target) => target,
            None => match code_type {
                Some(code) if meta::is_datatype(code) => code,
                _ => element.path,
            },
        };
        let required = element
            .binding
            .filter(|b| b.strength == BindingStrength::Required)
            .and_then(|b| b.value_set);
        let items = child
            .as_array()
            .map_or(std::slice::from_ref(child), Vec::as_slice);
        for item in items {
            if let Some(value_set) = required {
                match (code_type, item.as_str()) {
                    (Some("code"), Some(code)) => {
                        if let Some(codes) = R::codes(value_set) {
                            *checked += 1;
                            assert!(codes.contains(&code), "{} {path}: {code}", R::LABEL);
                        }
                    }
                    (Some("Coding" | "CodeableConcept" | "CodeableReference"), _) => {
                        // A `CodeableReference` may be a reference alone.
                        let concept = item.get("concept").unwrap_or(item);
                        if let Some(codings) = R::codings(value_set)
                            && item.get("reference").is_none()
                        {
                            let list = concept["coding"]
                                .as_array()
                                .map_or(std::slice::from_ref(concept), Vec::as_slice);
                            let listed = list.iter().any(|c| {
                                codings
                                    .iter()
                                    .any(|(s, code)| c["system"] == *s && c["code"] == *code)
                            });
                            *checked += 1;
                            assert!(listed, "{} {path}: {item}", R::LABEL);
                        }
                    }
                    _ => {}
                }
            }
            check_bound::<R>(table, item, next, checked);
        }
    }
}

#[cfg(feature = "r2")]
#[test]
fn r2_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r2::R2>();
}

#[cfg(feature = "r3")]
#[test]
fn r3_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r3::R3>();
}

#[cfg(feature = "r4")]
#[test]
fn r4_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r4::R4>();
}

#[cfg(feature = "r4b")]
#[test]
fn r4b_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r4b::R4B>();
}

#[cfg(feature = "r5")]
#[test]
fn r5_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r5::R5>();
}

#[cfg(feature = "r6")]
#[test]
fn r6_bound_values_are_listed() {
    every_bound_value_is_listed::<fhir_fake::r6::R6>();
}
