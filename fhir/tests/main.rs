//! Single integration-test binary: every file under `tests/main/` is a module here.
//! Run one with `cargo test --test main <module>::`.

#[allow(dead_code)]
mod common;

#[path = "main/choice_type_prototype.rs"]
mod choice_type_prototype;
#[path = "main/client_r5.rs"]
mod client_r5;
#[path = "main/coded_bindings.rs"]
mod coded_bindings;
#[path = "main/coded_r5.rs"]
mod coded_r5;
#[path = "main/content_reference.rs"]
mod content_reference;
#[path = "main/convert_releases.rs"]
mod convert_releases;
#[path = "main/convert_type_changes.rs"]
mod convert_type_changes;
#[path = "main/facade_features.rs"]
mod facade_features;
#[path = "main/invariants_corpus.rs"]
mod invariants_corpus;
#[path = "main/mandatory_choices.rs"]
mod mandatory_choices;
#[path = "main/maximal_instances.rs"]
mod maximal_instances;
#[path = "main/parse_generators.rs"]
mod parse_generators;
#[path = "main/primitive_extensions_prototype.rs"]
mod primitive_extensions_prototype;
#[path = "main/proptest_roundtrip.rs"]
mod proptest_roundtrip;
#[path = "main/public_helpers.rs"]
mod public_helpers;
#[path = "main/r5_drift.rs"]
mod r5_drift;
#[path = "main/resource_id_validation.rs"]
mod resource_id_validation;
#[path = "main/roundtrip_r2_spec.rs"]
mod roundtrip_r2_spec;
#[path = "main/roundtrip_r3_examples.rs"]
mod roundtrip_r3_examples;
#[path = "main/roundtrip_r4_examples.rs"]
mod roundtrip_r4_examples;
#[path = "main/roundtrip_r4b_examples.rs"]
mod roundtrip_r4b_examples;
#[path = "main/roundtrip_r5_examples.rs"]
mod roundtrip_r5_examples;
#[path = "main/spec_synth.rs"]
mod spec_synth;
#[path = "main/xml_choices.rs"]
mod xml_choices;
#[path = "main/xml_depth.rs"]
mod xml_depth;
#[cfg(feature = "xml")]
#[path = "main/xml_element_order.rs"]
mod xml_element_order;
#[path = "main/xml_elements.rs"]
mod xml_elements;
#[path = "main/xml_narratives.rs"]
mod xml_narratives;
#[path = "main/xml_resource_type.rs"]
mod xml_resource_type;
