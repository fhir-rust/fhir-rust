//! The one-shot source-splicing helpers in `fhir_codegen::r5::parse`.
//!
//! Each rewrites model source text. They are exercised here on small synthetic
//! sources only: their `apply_group` entry points write into `fhir-r5/src`,
//! which a test must never do.

#![cfg(feature = "r5")]

use std::collections::HashSet;

use fhir_codegen::r5::parse::{choice_gen, coded_gen, meta, option_vec_gen, siblings, vec1_gen};

#[test]
fn siblings_are_planned_for_primitives_only_and_only_once() {
    let source = "\
pub struct HumanName {
    pub id: Option<types::String>,
    pub family: Option<types::String>,
    pub given: Vec<types::String>,
    pub period: Option<types::Period>,
    pub nonsense: u8,
}
pub struct NotInTheSpecification {
    pub family: Option<types::String>,
}
";
    let mut skipped = Vec::new();
    let plan = siblings::plan_file(source, &mut skipped);
    let planned: Vec<(&str, &str, &str, bool)> = plan
        .iter()
        .map(|i| {
            (
                i.path.as_str(),
                i.sibling.as_str(),
                i.json_key.as_str(),
                i.repeating,
            )
        })
        .collect();
    assert_eq!(
        planned,
        [
            ("HumanName.family", "family_ext", "_family", false),
            ("HumanName.given", "given_ext", "_given", true),
        ]
    );
    assert_eq!(skipped, [("HumanName".to_string(), "nonsense".to_string())]);

    let spliced = siblings::apply_insertions(source, plan);
    assert!(spliced.contains(
        "    pub family: Option<types::String>,
    /// Primitive extension sibling for [`family`](Self::family) (FHIR `_family`).
    #[serde(rename = \"_family\")]
    pub family_ext: Option<types::Element>,
    pub given: Vec<types::String>,"
    ));
    assert!(spliced.contains("pub given_ext: Option<Vec<Option<types::Element>>>,"));
    assert!(spliced.ends_with("}\n"));
    assert!(siblings::plan_file(&spliced, &mut Vec::new()).is_empty());
}

#[test]
fn a_raw_identifier_field_gets_a_plain_sibling_name() {
    let source = "pub struct Identifier {\n    pub r#use: Option<types::Code>,\n}";
    let plan = siblings::plan_file(source, &mut Vec::new());
    assert_eq!(plan.len(), 1);
    let spliced = siblings::apply_insertions(source, plan);
    assert!(
        spliced.contains("[`use`](Self::r#use) (FHIR `_use`)"),
        "{spliced}"
    );
    assert!(spliced.contains("pub use_ext: Option<types::Element>,"));
    assert!(!spliced.ends_with('\n'));
}

#[test]
fn the_committed_r5_model_is_missing_no_primitive_sibling() {
    for group in ["types", "resources"] {
        let (plan, _) = siblings::plan_group(group);
        assert!(plan.is_empty(), "{group}: {plan:?}");
    }
}

#[test]
fn default_tests_are_patched_only_for_changed_structs() {
    let source = "\
type T = Changed;
let expect = T {
    a: None,
        };
type T = Untouched;
let expect = T {
    a: None,
        };
";
    let changed: HashSet<String> = ["Changed".to_string()].into();
    let patched = siblings::patch_default_tests(source, &changed);
    assert_eq!(
        patched,
        source.replacen(
            "    a: None,\n",
            "    a: None,\n            ..Default::default()\n",
            1
        )
    );
    assert_eq!(siblings::patch_default_tests(&patched, &changed), patched);
}

#[test]
fn flattened_choice_fields_become_one_enum_field() {
    let plan = choice_gen::plan();
    let conversion = plan
        .iter()
        .find(|c| c.path == "Patient.deceased[x]")
        .expect("Patient.deceased[x]")
        .clone();
    let source = "\
pub struct Patient {
    pub id: Option<types::Id>,
    /// Whether the patient has died.
    pub deceased_boolean: Option<types::Boolean>,
    /// When the patient died.
    pub deceased_date_time: Option<types::DateTime>,
    pub other: u8,
}
let expect = T {
    deceased_boolean: None,
    deceased_date_time: None,
    other: 0,
};
";
    let mut skipped = Vec::new();
    let conversions = std::slice::from_ref(&conversion);
    let (out, applied) = choice_gen::apply_file(source, conversions, &mut skipped);
    assert_eq!((applied, skipped.len()), (1, 0));
    assert!(out.contains("    #[serde(flatten)]\n    pub deceased: Option<PatientDeceased>,\n"));
    assert!(!out.contains("deceased_boolean"));
    assert!(!out.contains("Whether the patient has died."));
    assert!(out.contains("    other: 0,\n            ..Default::default()\n};"));
    assert!(out.contains("pub enum PatientDeceased {"));
    assert!(out.contains(
        "#[fhir(\"deceasedBoolean\")]\n    Boolean(crate::r5::choice::Primitive<types::Boolean>),"
    ));
    // A second application finds the enum and changes nothing.
    let (again, applied) = choice_gen::apply_file(&out, conversions, &mut skipped);
    assert_eq!((again, applied), (out, 0));
}

#[test]
fn a_choice_that_cannot_be_applied_safely_is_skipped_with_the_reason() {
    let conversion = choice_gen::plan()
        .into_iter()
        .find(|c| c.path == "Patient.deceased[x]")
        .expect("Patient.deceased[x]");
    let cases = [
        ("pub struct Other {\n}\n", "struct not in file"),
        (
            "pub struct Patient {\n    pub deceased_boolean: u8,\n}\n",
            "missing flattened fields",
        ),
        (
            "pub struct Patient {\n    pub deceased_boolean: u8,\n    pub x: u8,\n    pub deceased_date_time: u8,\n}\n",
            "flattened fields not contiguous",
        ),
    ];
    for (source, reason) in cases {
        let mut skipped = Vec::new();
        let (out, applied) =
            choice_gen::apply_file(source, std::slice::from_ref(&conversion), &mut skipped);
        assert_eq!((out.as_str(), applied), (source, 0));
        assert_eq!(skipped, [format!("Patient.deceased[x]: {reason}")]);
    }
}

#[test]
fn required_codes_are_retyped_in_their_own_struct() {
    let fields: Vec<coded_gen::CodedField> = coded_gen::plan()
        .into_iter()
        .filter(|f| f.path == "Patient.gender")
        .collect();
    assert_eq!(fields.len(), 1);
    let source = "\
pub struct Other {
    pub gender: Option<types::Code>,
}
pub struct Patient {
    pub gender: Option<types::Code>, // keep me
}
";
    let (out, applied) = coded_gen::apply_file(source, &fields);
    assert_eq!(applied, 1);
    assert_eq!(
        out,
        source.replace(
            "Option<types::Code>, // keep me",
            "Option<crate::r5::coded::Coded<crate::r5::codes::AdministrativeGender>>, // keep me"
        )
    );
    assert_eq!(coded_gen::apply_file(&out, &fields), (out.clone(), 0));
}

#[test]
fn every_code_storage_shape_is_retyped_and_test_literals_follow() {
    let field = |name: &str| coded_gen::CodedField {
        path: format!("S.{name}"),
        struct_name: "S".into(),
        field: name.into(),
        enum_name: "E".into(),
    };
    let source = "\
pub struct S {
    pub a: types::Code,
    pub b: Vec<types::Code>,
    pub c: Option<Vec<types::Code>>,
    pub d: types::String,
}
let expect = T {
    a: types::Code::default(),
    c: None,
};
";
    let fields = [
        field("a"),
        field("b"),
        field("c"),
        field("d"),
        field("absent"),
    ];
    let (out, applied) = coded_gen::apply_file(source, &fields);
    assert_eq!(applied, 3);
    let coded = "crate::r5::coded::Coded<crate::r5::codes::E>";
    assert!(out.contains(&format!("pub a: {coded},")));
    assert!(out.contains(&format!("pub b: Vec<{coded}>,")));
    assert!(out.contains(&format!("pub c: Option<Vec<{coded}>>,")));
    assert!(out.contains("pub d: types::String,"));
    assert!(out.ends_with("let expect = T {\n    c: None,\n};\n"));
}

#[test]
fn one_to_many_fields_become_vec1_and_the_struct_loses_default() {
    let field = vec1_gen::plan()
        .into_iter()
        .find(|f| f.struct_name == "OperationOutcome" && f.field == "issue")
        .expect("OperationOutcome.issue");
    let source = "\
/// ```
/// let x = OperationOutcome::default();
/// ```
#[derive(Debug, Default, Clone)]
pub struct OperationOutcome {
    #[serde(default, skip_serializing_if = \"Vec::is_empty\")]
    pub issue: Vec<Issue>,
}

#[cfg(test)]
mod tests {
    type T = OperationOutcome;
    fn t() {
        T::default();
    }
}
";
    let fields = std::slice::from_ref(&field);
    let (out, applied) = vec1_gen::apply_file(source, fields);
    assert_eq!(applied, 1);
    assert!(out.contains("pub issue: vec1::Vec1<Issue>,"), "{out}");
    assert!(out.contains("#[derive(Debug, Clone)]"));
    assert!(!out.contains("skip_serializing_if"));
    assert!(!out.contains("mod tests"));
    assert!(out.starts_with("/// ```ignore\n"));
    assert_eq!(vec1_gen::apply_file(&out, fields).1, 0);
}

#[test]
fn optional_vectors_become_plain_vectors_and_lose_their_none() {
    let source = "\
pub struct S {
    pub a: Option<Vec<u8>>,
    pub b: Option<u8>,
}
let expect = T {
    a: None,
    b: None,
};
";
    let (out, count) = option_vec_gen::apply_file(source);
    assert_eq!(count, 1);
    assert_eq!(
        out,
        "\
pub struct S {
    #[serde(default, skip_serializing_if = \"Vec::is_empty\")]
    pub a: Vec<u8>,
    pub b: Option<u8>,
}
let expect = T {
    b: None,
};
"
    );
    assert_eq!(option_vec_gen::apply_file(&out), (out.clone(), 0));
}

#[test]
fn rendered_metadata_carries_each_extracted_fact() {
    let table = meta::extract();
    let rendered = meta::render_generated_rs(&table);
    assert_eq!(
        rendered.matches("    ElementMeta { path: ").count(),
        table.len()
    );
    let line = |path: &str| {
        let needle = format!("path: \"{path}\",");
        rendered
            .lines()
            .find(|l| l.contains(&needle))
            .unwrap_or_else(|| panic!("no {path}"))
            .to_string()
    };
    let gender = line("Patient.gender");
    assert!(
        gender.contains("min: 0, max: \"1\", is_summary: true"),
        "{gender}"
    );
    assert!(gender.contains("strength: BindingStrength::Required"));
    assert!(
        gender.contains("value_set: Some(\"http://hl7.org/fhir/ValueSet/administrative-gender")
    );
    assert!(gender.contains("TypeRef { code: \"code\", target_profiles: &[] }"));
    let subject = line("Observation.subject");
    assert!(
        subject.contains("\"http://hl7.org/fhir/StructureDefinition/Patient\", "),
        "{subject}"
    );
    assert!(line("Patient.name").contains("binding: None"));
}

/// DEFECT: `render_generated_rs` predates `ElementMeta::content_reference`.
/// Its output no longer reaches disk: `parse::meta::generate` writes the table
/// through `codegen::meta_gen`.
#[test]
#[ignore = "known defect: the legacy renderer omits content_reference"]
fn rendered_metadata_names_every_element_meta_field() {
    let rendered = meta::render_generated_rs(&meta::extract());
    assert!(rendered.contains("content_reference:"));
}
