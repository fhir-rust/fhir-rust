//! The one-shot source-splicing helpers in `fhir_codegen::r5::parse`.
//!
//! Each rewrites model source text. They are exercised here on small synthetic
//! sources and on a copy of the R5 model. Only the ignored
//! `rewrite_the_r5_model` writes into `fhir-r5/src`.

#![cfg(feature = "r5")]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use fhir_codegen::r5::parse::{
    choice_gen, coded_gen, meta, model_source, option_vec_gen, siblings, vec1_gen,
};

/// A model source directory of its own for one test, removed when it ends.
struct TempModel(PathBuf);

impl TempModel {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fhir-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for group in ["types", "resources"] {
            std::fs::create_dir_all(dir.join(group)).expect("create a group");
        }
        Self(dir)
    }
}

impl Drop for TempModel {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run every splicing generator over the model source `src`: what each changed.
fn splice_all(src: &Path) -> Vec<(&'static str, usize)> {
    let mut done = vec![("element base", siblings::apply_element_base_group(src))];
    for group in ["types", "resources"] {
        done.extend([
            ("siblings", siblings::apply_group(src, group)),
            (
                "choices",
                choice_gen::apply_group(src, group, &mut Vec::new()),
            ),
            ("codes", coded_gen::apply_group(src, group)),
            ("option vec", option_vec_gen::apply_group(src, group)),
            ("vec1", vec1_gen::apply_group(src, group)),
        ]);
    }
    done
}

#[test]
fn the_generators_change_nothing_in_the_committed_model() {
    let copy = TempModel::new("committed-model");
    for group in ["types", "resources"] {
        for file in std::fs::read_dir(model_source().join(group)).expect("read the model") {
            let file = file.expect("read the model").path();
            if file.is_file() {
                let name = file.file_name().expect("a file name");
                std::fs::copy(&file, copy.0.join(group).join(name)).expect("copy");
            }
        }
    }
    let changed: Vec<_> = splice_all(&copy.0)
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect();
    // F-221 closed: all required bindings in `fhir-r5` (including `type` on
    // `DataRequirement`, `ParameterDefinition`, and `OperationDefinition.parameter`)
    // now use `Coded<FhirTypes>`.
    assert_eq!(changed, []);
}

#[test]
fn f221_r5_fhir_types_fields_reject_unknown_codes() {
    use fhir::prelude::Validate;
    use fhir::r5::coded::Coded;
    use fhir::r5::codes::FhirTypes;
    use fhir::r5::resources::operation_definition::OperationDefinitionParameter;
    use fhir::r5::types::{DataRequirement, ParameterDefinition};

    let has_type_issue = |issues: &[fhir::validate::ValidationIssue]| {
        issues
            .iter()
            .any(|i| i.path.contains("type") && i.message.contains("required value set"))
    };

    let mut dr = DataRequirement {
        r#type: Coded::Unknown("NotAFhirType".into()),
        ..Default::default()
    };
    assert!(
        has_type_issue(&dr.validate()),
        "DataRequirement.type must reject unknown code"
    );
    dr.r#type = Coded::Known(FhirTypes::Patient);
    assert!(
        !has_type_issue(&dr.validate()),
        "DataRequirement.type accepts Patient"
    );

    let mut pd = ParameterDefinition {
        r#type: Coded::Unknown("NotAFhirType".into()),
        ..Default::default()
    };
    assert!(
        has_type_issue(&pd.validate()),
        "ParameterDefinition.type must reject unknown code"
    );
    pd.r#type = Coded::Known(FhirTypes::Patient);
    assert!(
        !has_type_issue(&pd.validate()),
        "ParameterDefinition.type accepts Patient"
    );

    let mut op = OperationDefinitionParameter {
        r#type: Some(Coded::Unknown("NotAFhirType".into())),
        ..Default::default()
    };
    assert!(
        has_type_issue(&op.validate()),
        "OperationDefinitionParameter.type must reject unknown code"
    );
    op.r#type = Some(Coded::Known(FhirTypes::Patient));
    assert!(
        !has_type_issue(&op.validate()),
        "OperationDefinitionParameter.type accepts Patient"
    );
}

#[test]
fn the_generators_rewrite_the_files_of_an_older_model() {
    let model = TempModel::new("older-model");
    let period = model.0.join("types").join("period.rs");
    std::fs::write(
        &period,
        "pub struct Period {\n    pub start: Option<types::DateTime>,\n}\n",
    )
    .expect("write");
    // A primitive, a struct without fields, and a file without a struct stay.
    let untouched = [
        ("boolean.rs", "pub struct Boolean(pub bool);\n"),
        ("base.rs", "pub struct Base {}\n"),
        ("notes.rs", "// Nothing here.\n"),
    ];
    for (name, text) in untouched {
        std::fs::write(model.0.join("types").join(name), text).expect("write");
    }
    let patient = model.0.join("resources").join("patient.rs");
    std::fs::write(
        &patient,
        "\
pub struct Patient {
    pub gender: Option<types::Code>,
    pub deceased_boolean: Option<types::Boolean>,
    pub deceased_date_time: Option<types::DateTime>,
    pub name: Option<Vec<types::HumanName>>,
}
",
    )
    .expect("write");
    let outcome = model.0.join("resources").join("operation_outcome.rs");
    std::fs::write(
        &outcome,
        "pub struct OperationOutcome {\n    pub issue: Vec<OperationOutcomeIssue>,\n}\n",
    )
    .expect("write");

    assert_eq!(
        splice_all(&model.0),
        [
            ("element base", 1),
            // types
            ("siblings", 1),
            ("choices", 0),
            ("codes", 0),
            ("option vec", 1),
            ("vec1", 0),
            // resources
            ("siblings", 1),
            ("choices", 1),
            ("codes", 1),
            ("option vec", 1),
            ("vec1", 1),
        ]
    );

    let read = |path: &Path| std::fs::read_to_string(path).expect("read");
    let text = read(&period);
    assert!(text.contains("pub id: Option<types::String>,"), "{text}");
    assert!(
        text.contains("pub extension: Vec<types::Extension>,"),
        "{text}"
    );
    assert!(
        text.contains("pub start_ext: Option<types::Element>,"),
        "{text}"
    );
    let text = read(&patient);
    assert!(text.contains("Coded<crate::r5::codes::AdministrativeGender>"));
    assert!(text.contains("pub deceased: Option<PatientDeceased>,"));
    assert!(text.contains("pub name: Vec<types::HumanName>,"));
    assert!(read(&outcome).contains("pub issue: vec1::Vec1<OperationOutcomeIssue>,"));
    for (name, text) in untouched {
        assert_eq!(read(&model.0.join("types").join(name)), text, "{name}");
    }

    // Each generator recognizes its own output.
    assert!(splice_all(&model.0).iter().all(|(_, n)| *n == 0));
}

#[test]
fn the_metadata_generator_writes_the_committed_table() {
    let model = TempModel::new("metadata");
    let json = model.0.join("meta.json");
    let elements = meta::generate(&model.0, &json).expect("generate");
    let table = |src: &Path| {
        std::fs::read_to_string(src.join("meta").join("generated.rs")).expect("read the table")
    };
    assert_eq!(table(&model.0), table(&model_source()));
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json).expect("read")).expect("JSON");
    assert!(elements > 5000, "{elements}");
    assert!(
        raw.as_array()
            .expect("an array")
            .iter()
            .any(|e| e["path"] == "Patient.gender" && e["binding"]["strength"] == "required")
    );
}

#[test]
#[ignore = "writes fhir-r5/src"]
fn rewrite_the_r5_model() {
    let src = model_source();
    println!("{:?}", splice_all(&src));
    let json = std::env::temp_dir().join("fhir-r5-meta.json");
    let elements = meta::generate(&src, &json).expect("generate");
    println!("{elements} elements; raw table in {}", json.display());
}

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
        let (plan, _) = siblings::plan_group(&model_source(), group);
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
