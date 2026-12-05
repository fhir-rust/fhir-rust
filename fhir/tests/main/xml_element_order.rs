//! FHIR® XML requires an element's children in the order its definition lists
//! them (model R6.15). The documents are read with `quick_xml` directly, not
//! with this repository's reader, and the order comes from the specification.

use fhir::codegen::spec::ElementDefinition;
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};

use crate::spec_synth::Spec;

/// An XML element's name and its element children.
#[derive(Default)]
struct Node {
    name: String,
    children: Vec<Node>,
}

fn tree(xml: &str) -> Node {
    let mut reader = Reader::from_str(xml);
    let mut open = vec![Node::default()];
    loop {
        let event = reader.read_event().expect("well-formed XML");
        let (start, empty) = match event {
            Event::Start(start) => (start, false),
            Event::Empty(start) => (start, true),
            Event::End(_) => {
                let done = open.pop().expect("open element");
                open.last_mut().expect("parent").children.push(done);
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let node = Node {
            name: start.name().as_ref().to_string(),
            children: Vec::new(),
        };
        // Attributes must parse too, though only element names are compared.
        for attribute in start.attributes() {
            attribute
                .expect("attribute")
                .normalized_value(XmlVersion::Implicit1_0)
                .expect("attribute value");
        }
        if empty {
            open.last_mut().expect("parent").children.push(node);
        } else {
            open.push(node);
        }
    }
    open.pop().and_then(|mut d| d.children.pop()).expect("root")
}

/// Whether `element` is the one written as `tag`.
fn written_as(element: &ElementDefinition, tag: &str) -> Option<String> {
    let leaf = element.leaf();
    if !element.is_choice() {
        let code = element.types.first().map(|t| t.code.clone());
        return (leaf == tag).then(|| code.unwrap_or_default());
    }
    let suffix = tag.strip_prefix(leaf)?;
    element
        .types
        .iter()
        .find(|t| t.code.eq_ignore_ascii_case(suffix))
        .map(|t| t.code.clone())
}

/// Check `node`, whose definition is the element `owner` of the type `root`.
fn check(spec: &Spec, node: &Node, root: &str, owner: &str, failures: &mut Vec<String>) {
    let members: Vec<&ElementDefinition> = spec
        .elements(root)
        .iter()
        .filter(|e| e.owner_path() == Some(owner))
        .collect();
    let mut last = 0;
    for child in &node.children {
        let Some((at, code)) = members
            .iter()
            .enumerate()
            .find_map(|(i, e)| written_as(e, &child.name).map(|code| (i, code)))
        else {
            failures.push(format!("{owner}.{}: not in the definition", child.name));
            continue;
        };
        if at < last {
            failures.push(format!(
                "{owner}.{}: written after {}",
                child.name,
                members[last].leaf()
            ));
        }
        last = last.max(at);
        let element = members[at];
        let path = element.base_path();
        let prefix = format!("{path}.");
        if let Some(target) = element.content_reference_path() {
            check(spec, child, root, target, failures);
        } else if !element.is_choice()
            && spec
                .elements(root)
                .iter()
                .any(|e| e.path.starts_with(&prefix))
        {
            check(spec, child, root, path, failures);
        } else if code == "Resource" || code == "DomainResource" {
            for resource in &child.children {
                check(spec, resource, &resource.name, &resource.name, failures);
            }
        } else if code.starts_with(|c: char| c.is_ascii_uppercase()) {
            check(spec, child, &code, &code, failures);
        }
    }
}

macro_rules! release_test {
    ($module:ident, $feature:literal, $version:ident) => {
        #[cfg(feature = $feature)]
        #[test]
        fn $module() {
            use fhir::$module::resources::Resource;

            crate::common::with_large_stack(|| {
                let spec = Spec::load(fhir::codegen::Version::$version);
                let mut failures = std::collections::BTreeSet::new();
                for name in &spec.resources {
                    for round in 0..spec.rounds(name) {
                        let json = spec.instance(name, round, false).json;
                        let resource: Resource =
                            serde_json::from_value(json).expect("maximal instance");
                        let xml = fhir::$module::xml::to_xml(&resource, name);
                        let mut found = Vec::new();
                        check(&spec, &tree(&xml), name, name, &mut found);
                        failures.extend(found);
                    }
                }
                assert!(
                    failures.is_empty(),
                    "{} elements out of order, e.g. {:?}",
                    failures.len(),
                    failures.iter().take(15).collect::<Vec<_>>()
                );
            });
        }
    };
}

release_test!(r2, "r2", R2);
release_test!(r3, "r3", R3);
release_test!(r4, "r4", R4);
release_test!(r4b, "r4b", R4B);
release_test!(r5, "r5", R5);
release_test!(r6, "r6", R6);

/// A resource passed as JSON, which does not keep the order, is ordered by its
/// typed form.
#[cfg(feature = "r5")]
#[test]
fn a_resource_held_as_json_keeps_the_order() {
    let json = serde_json::json!({
        "resourceType": "Observation", "id": "o", "status": "final",
        "code": {"coding": [{"code": "c", "system": "http://example.org"}]}
    });
    let xml = fhir::r5::xml::to_xml(&json, "Observation");

    let spec = Spec::load(fhir::codegen::Version::R5);
    let mut failures = Vec::new();
    check(
        &spec,
        &tree(&xml),
        "Observation",
        "Observation",
        &mut failures,
    );
    assert!(failures.is_empty(), "{failures:?}\n{xml}");
}

/// The paths the synthesized instances barely reach: whole resources inside
/// `contained` and `Bundle.entry`, and extensions on a primitive.
#[cfg(feature = "r5")]
#[test]
fn embedded_resources_and_primitive_extensions_keep_the_order() {
    use fhir::r5::resources::Resource;

    let patient = serde_json::json!({
        "resourceType": "Patient", "id": "p", "active": true,
        "_active": {"id": "a", "extension": [
            {"url": "http://example.org/e", "id": "x", "valueString": "v",
             "extension": [{"url": "http://example.org/n", "valueBoolean": true}]}
        ]},
        "contained": [{
            "resourceType": "Observation", "id": "o", "status": "final",
            "code": {"text": "t", "coding": [{"code": "c", "system": "http://example.org"}]}
        }]
    });
    let bundle: Resource = serde_json::from_value(serde_json::json!({
        "resourceType": "Bundle", "type": "collection", "id": "b",
        "entry": [{"resource": patient, "fullUrl": "http://example.org/Patient/p"}]
    }))
    .expect("bundle");
    let xml = fhir::r5::xml::to_xml(&bundle, "Bundle");

    let spec = Spec::load(fhir::codegen::Version::R5);
    let mut failures = Vec::new();
    check(&spec, &tree(&xml), "Bundle", "Bundle", &mut failures);
    assert!(failures.is_empty(), "{failures:?}\n{xml}");
    // The check must have had something to look at.
    for tag in [
        "<fullUrl ",
        "<Observation>",
        "<status ",
        "<coding>",
        "<valueBoolean ",
    ] {
        assert!(xml.contains(tag), "{tag} is missing: {xml}");
    }
}
