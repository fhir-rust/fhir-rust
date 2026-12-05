//! Maximal instances synthesized from the specification definitions.
//!
//! The committed examples populate only what HL7 happened to write down. These
//! instances are built from the same StructureDefinitions the generator reads,
//! with **every** element present and every `value[x]` variant taken in turn,
//! so a field that is misnamed, dropped, or not recursed into by `Validate`
//! has nowhere to hide. The wire names come from the specification, not from
//! the model under test.

use std::collections::BTreeMap;

use fhir::codegen::Version;
use fhir::codegen::spec::{ElementDefinition, StructureDefinition, read_structure_definitions};
use serde_json::{Map, Value, json};

/// How deeply complex datatypes are expanded before only required elements
/// are written.
const MAX_TYPE_DEPTH: usize = 2;

/// The primitive formats a poisoned instance violates, each with the prefixes
/// its validator's messages start with.
pub const CHECKS: &[(&str, &[&str])] = &[
    ("code", &["invalid FHIR code", "code \""]),
    ("id", &["invalid FHIR id"]),
    ("oid", &["FHIR oid must"]),
    ("uuid", &["FHIR uuid must"]),
    ("uri", &["FHIR uri must"]),
    (
        "canonical/url",
        &["must be non-empty and not surrounded by whitespace"],
    ),
    ("positiveInt", &["FHIR positiveInt must"]),
    ("unsignedInt", &["FHIR unsignedInt must"]),
];

/// The invalid value planted for `code`, and the [`CHECKS`] entry it counts
/// under. Two consecutive spaces are invalid in a FHIR `code`, and no value
/// set contains the string.
fn poison_for(code: &str) -> Option<(&'static str, Value)> {
    Some(match code {
        "code" => ("code", json!("zz  poison")),
        "id" => ("id", json!("bad id!")),
        "oid" => ("oid", json!("1.2.3")),
        "uuid" => ("uuid", json!("not-a-uuid")),
        "uri" => ("uri", json!(" padded ")),
        "canonical" | "url" => ("canonical/url", json!(" padded ")),
        "positiveInt" => ("positiveInt", json!(0)),
        "unsignedInt" => ("unsignedInt", json!(3_000_000_000_u32)),
        _ => return None,
    })
}

/// One release's definitions, indexed by type name.
pub struct Spec {
    definitions: BTreeMap<String, StructureDefinition>,
    /// The concrete resources the release defines.
    pub resources: Vec<String>,
}

/// An instance and what was planted in it.
pub struct Instance {
    /// The JSON document.
    pub json: Value,
    /// How many invalid values were planted, per [`CHECKS`] entry.
    pub planted: BTreeMap<&'static str, usize>,
}

struct Builder<'a> {
    spec: &'a Spec,
    /// Which variant of each choice element to take (modulo its length).
    round: usize,
    poison: bool,
    planted: BTreeMap<&'static str, usize>,
    /// Datatypes and content references currently being expanded.
    stack: Vec<String>,
}

impl Spec {
    /// Read a release's datatype and resource definitions.
    pub fn load(version: Version) -> Self {
        let mut definitions = BTreeMap::new();
        let mut resources = Vec::new();
        for path in [version.types_bundle(), version.resources_bundle()] {
            for sd in read_structure_definitions(&path).expect("definitions") {
                match sd.kind_name() {
                    "resource" if !sd.is_abstract => resources.push(sd.type_name().to_string()),
                    "complex-type" => {}
                    _ => continue,
                }
                // A constraint profile repeats its base type's name; the base
                // is the one whose `name` matches the type.
                let key = sd.type_name().to_string();
                if sd.name == key || !definitions.contains_key(&key) {
                    definitions.insert(key, sd);
                }
            }
        }
        resources.sort();
        resources.dedup();
        assert!(resources.len() > 50, "only {} resources", resources.len());
        Self {
            definitions,
            resources,
        }
    }

    /// The snapshot elements of a type, in the specification's order.
    pub fn elements(&self, type_name: &str) -> &[ElementDefinition] {
        &self.definitions[type_name]
            .snapshot
            .as_ref()
            .expect("snapshot")
            .element
    }

    /// How many instances it takes to visit every variant of every choice
    /// element declared by `type_name`.
    pub fn rounds(&self, type_name: &str) -> usize {
        self.elements(type_name)
            .iter()
            .filter(|e| e.is_choice())
            .map(|e| e.types.len())
            .max()
            .unwrap_or(1)
    }

    /// Whether the resource declares a `contained` element.
    pub fn has_contained_element(&self, resource: &str) -> bool {
        let path = format!("{resource}.contained");
        self.elements(resource).iter().any(|e| e.path == path)
    }

    /// A fully populated instance of `resource`.
    pub fn instance(&self, resource: &str, round: usize, poison: bool) -> Instance {
        let mut builder = Builder {
            spec: self,
            round,
            poison,
            planted: BTreeMap::new(),
            stack: Vec::new(),
        };
        let mut object = builder
            .object(resource, resource, 0)
            .unwrap_or_else(|| panic!("{resource} requires itself without end"));
        object.insert("resourceType".into(), json!(resource));
        Instance {
            json: Value::Object(object),
            planted: builder.planted,
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

/// FHIRPath system types, written by R4 onwards on infrastructure elements.
fn type_code(code: &str) -> &str {
    match code.strip_prefix("http://hl7.org/fhirpath/System.") {
        Some("Boolean") => "boolean",
        Some("Integer") => "integer",
        Some("Decimal") => "decimal",
        Some(_) => "string",
        None => code,
    }
}

impl Builder<'_> {
    /// The members of the element at `owner` within `root`'s snapshot, or
    /// `None` when a required member could only be supplied by recursing for
    /// ever, so the (optional) ancestor must be left out instead.
    fn object(&mut self, root: &str, owner: &str, depth: usize) -> Option<Map<String, Value>> {
        let spec = self.spec;
        let mut object = Map::new();
        for element in spec.elements(root) {
            if element.owner_path() != Some(owner) || element.max.as_deref() == Some("0") {
                continue;
            }
            if depth > MAX_TYPE_DEPTH && element.min == 0 {
                continue;
            }
            let planted = self.planted.clone();
            if !self.element(root, element, depth, &mut object) {
                // Whatever was planted in the abandoned subtree is not there.
                self.planted = planted;
                if element.min > 0 {
                    return None;
                }
            }
        }
        Some(object)
    }

    fn element(
        &mut self,
        root: &str,
        element: &ElementDefinition,
        depth: usize,
        object: &mut Map<String, Value>,
    ) -> bool {
        let leaf = element.leaf();
        let path = element.base_path();
        let multiple = element.is_multiple();

        if let Some(target) = element.content_reference_path() {
            if self.recursed(target, element.min) {
                return false;
            }
            self.stack.push(target.to_string());
            let inner = self.object(root, target, depth);
            self.stack.pop();
            let Some(inner) = inner else { return false };
            object.insert(leaf.into(), wrap(Value::Object(inner), multiple));
            return true;
        }
        // DSTU2 names the repeated element instead, which the definition
        // reader does not expose; such an element has no type here.
        let Some(first) = element.types.first() else {
            return false;
        };

        let (code, key) = if element.is_choice() {
            let mut codes: Vec<&str> = element.types.iter().map(|t| type_code(&t.code)).collect();
            codes.dedup();
            let code = codes[self.round % codes.len()];
            (code, format!("{leaf}{}", capitalize(code)))
        } else {
            (type_code(&first.code), leaf.to_string())
        };

        let prefix = format!("{path}.");
        let has_children = self
            .spec
            .elements(root)
            .iter()
            .any(|e| e.path.starts_with(&prefix));
        if has_children && !element.is_choice() {
            let Some(inner) = self.object(root, path, depth) else {
                return false;
            };
            object.insert(key, wrap(Value::Object(inner), multiple));
            return true;
        }

        if code.starts_with(|c: char| c.is_ascii_lowercase()) {
            let system = element.is_system_element();
            let value = self.primitive(code, system);
            object.insert(key.clone(), wrap(value, multiple));
            if !system && code != "xhtml" {
                object.insert(format!("_{key}"), wrap(json!({ "id": "e1" }), multiple));
            }
            return true;
        }

        let value = match code {
            "Resource" | "DomainResource" => json!({ "resourceType": "Patient", "id": "c1" }),
            // Extensions on everything but an Extension itself stay small.
            "Extension" => json!({ "url": "http://example.org/e", "valueBoolean": true }),
            _ => {
                if !self.spec.definitions.contains_key(code) {
                    return false;
                }
                if self.recursed(code, element.min) {
                    return false;
                }
                self.stack.push(code.to_string());
                // A choice's datatype is the subject of its round, so it is
                // expanded as if it were at the top.
                let next = if element.is_choice() { 1 } else { depth + 1 };
                let inner = self.object(code, code, next);
                self.stack.pop();
                match inner {
                    Some(inner) if !inner.is_empty() || element.min > 0 => Value::Object(inner),
                    _ => return false,
                }
            }
        };
        object.insert(key, wrap(value, multiple));
        true
    }

    /// Whether expanding `name` again would only recurse. A required element is
    /// followed once more than an optional one, and never further.
    fn recursed(&self, name: &str, min: u32) -> bool {
        let seen = self.stack.iter().filter(|s| *s == name).count();
        seen > usize::from(min > 0)
    }

    fn primitive(&mut self, code: &str, system: bool) -> Value {
        if self.poison
            && !system
            && let Some((check, value)) = poison_for(code)
        {
            *self.planted.entry(check).or_default() += 1;
            return value;
        }
        match code {
            "boolean" => json!(true),
            "integer" | "positiveInt" | "unsignedInt" => json!(7),
            "integer64" => json!("9007199254740993"),
            "decimal" => serde_json::from_str("1.50").expect("decimal"),
            "date" => json!("2020-01-02"),
            "dateTime" => json!("2020-01-02T03:04:05Z"),
            "instant" => json!("2020-01-02T03:04:05.006Z"),
            "time" => json!("03:04:05"),
            "uri" | "url" | "canonical" => json!("http://example.org/x"),
            "oid" => json!("urn:oid:1.2.3"),
            "uuid" => json!("urn:uuid:c757873d-ec9a-4326-a141-556f43239520"),
            "base64Binary" => json!("aGk="),
            "id" => json!("a1"),
            "xhtml" => json!("<div xmlns=\"http://www.w3.org/1999/xhtml\">x</div>"),
            _ => json!("text"),
        }
    }
}

fn wrap(value: Value, multiple: bool) -> Value {
    if multiple {
        Value::Array(vec![value])
    } else {
        value
    }
}
