//! Small public helpers that nothing else in the workspace calls.

#![cfg(feature = "r5")]

use fhir::r5::extension_ext::HasExtension;
use fhir::r5::types::{self, Annotation, Extension, Reference, annotation::AnnotationAuthor};
#[cfg(any(feature = "r2", feature = "r4"))]
use fhir::release::Release;
use serde_json::json;

#[test]
#[expect(deprecated, reason = "the deprecated accessors are what is under test")]
fn an_annotation_author_is_read_through_the_accessor_of_its_kind() {
    let annotation = |author: &str| -> Annotation {
        serde_json::from_value(json!({"text": "x", author: if author == "authorString" {
            json!("Dr. Example")
        } else {
            json!({"reference": "Practitioner/1"})
        }}))
        .expect("an Annotation")
    };
    let free_text = annotation("authorString");
    assert_eq!(
        free_text.author_string(),
        Some(&types::String("Dr. Example".into()))
    );
    assert_eq!(free_text.author_reference(), None);

    let referenced = annotation("authorReference");
    assert_eq!(referenced.author_string(), None);
    let Some(AnnotationAuthor::Reference(expected)) = &referenced.author else {
        panic!("{:?}", referenced.author)
    };
    assert_eq!(referenced.author_reference(), Some(&**expected));
}

#[test]
fn a_reference_has_extensions() {
    let mut reference: Reference = Reference::default();
    assert!(reference.extension_slice().is_empty());
    let extension: Extension =
        serde_json::from_value(json!({"url": "http://example.org/x", "valueBoolean": true}))
            .expect("an Extension");
    reference.extension_mut().push(extension.clone());
    assert_eq!(reference.extension_slice(), [extension]);
}

#[cfg(feature = "r2")]
#[test]
fn only_dstu2_uses_the_older_json_media_type() {
    assert_eq!(fhir::r2::R2::json_media_type(), "application/json+fhir");
    assert_eq!(fhir::r5::R5::json_media_type(), "application/fhir+json");
}

#[cfg(feature = "r4")]
#[test]
fn a_typed_resource_converts_like_its_json() {
    use fhir::convert;
    use fhir::r4::R4;
    use fhir::r5::{R5, resources::Resource};

    let json = json!({"resourceType": "Patient", "id": "a", "gender": "female"});
    let typed: Resource = serde_json::from_value(json.clone()).expect("a Patient");
    let converted = convert::from_typed::<R5, R4>(&typed);
    assert_eq!(converted.value, convert::between::<R5, R4>(&json).value);
    assert_eq!(converted.value, json);
}
