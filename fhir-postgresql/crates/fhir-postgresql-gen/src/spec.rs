//! FHIR specification-package parsing: profiles-resources.json and
//! profiles-types.json → element definitions the builder can walk.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::GenError;

#[derive(Debug)]
pub struct Spec {
    pub fhir_version: String,
    /// Concrete resource definitions, by name.
    pub resources: BTreeMap<String, Def>,
    /// Concrete complex datatype definitions, by name.
    pub types: HashMap<String, Def>,
    /// Primitive type names (plus xhtml).
    pub primitives: HashSet<String>,
    /// Each `required` value set the definitions bind, expanded to its codes
    /// by system (`M3.7`). A value set the release cannot enumerate (one
    /// drawing on an external grammar, or a filter) is absent, and its
    /// elements are left unchecked.
    pub bound: HashMap<String, BTreeMap<String, Vec<String>>>,
}

/// One StructureDefinition's snapshot, indexed for child lookup.
#[derive(Debug)]
pub struct Def {
    pub name: String,
    pub elems: Vec<SpecElem>,
    /// Parent path → indexes into `elems` of its direct children,
    /// in snapshot order.
    pub children: HashMap<String, Vec<usize>>,
}

#[derive(Debug)]
pub struct SpecElem {
    /// Full dotted definition path ("Patient.contact.name"); choice paths
    /// keep the `[x]` suffix.
    pub path: String,
    /// Last path segment, `[x]` stripped.
    pub name: String,
    pub choice: bool,
    pub repeats: bool,
    /// max = "0": element removed.
    pub omitted: bool,
    /// min ≥ 1 (`V9.1`).
    pub required: bool,
    /// Type codes, deduplicated, in order.
    pub types: Vec<String>,
    /// "#Path" targets with the '#' stripped.
    pub content_ref: Option<String>,
    /// The value set of a `required` binding, its URL without a version.
    pub binding: Option<String>,
}

impl Def {
    pub fn kids(&self, path: &str) -> &[usize] {
        self.children.get(path).map(Vec::as_slice).unwrap_or(&[])
    }
}

pub fn load_spec(dir: &Path) -> Result<Spec, GenError> {
    let types_file = dir.join("profiles-types.json");
    let resources_file = dir.join("profiles-resources.json");
    let tv = read_json(&types_file)?;
    let rv = read_json(&resources_file)?;

    let mut primitives: HashSet<String> = HashSet::new();
    primitives.insert("xhtml".to_string());
    let mut types = HashMap::new();
    let mut fhir_version = String::new();

    for res in bundle_resources(&tv) {
        if res.get("resourceType").and_then(Value::as_str) != Some("StructureDefinition") {
            continue;
        }
        let name = res.get("name").and_then(Value::as_str).unwrap_or_default();
        let kind = res.get("kind").and_then(Value::as_str).unwrap_or_default();
        let abstract_ = res
            .get("abstract")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let derivation = res.get("derivation").and_then(Value::as_str).unwrap_or("");
        if kind == "primitive-type" {
            primitives.insert(name.to_string());
            continue;
        }
        if kind != "complex-type" || abstract_ || derivation == "constraint" {
            continue;
        }
        types.insert(name.to_string(), parse_def(name, res)?);
    }

    let mut resources = BTreeMap::new();
    for res in bundle_resources(&rv) {
        if res.get("resourceType").and_then(Value::as_str) != Some("StructureDefinition") {
            continue;
        }
        let name = res.get("name").and_then(Value::as_str).unwrap_or_default();
        let kind = res.get("kind").and_then(Value::as_str).unwrap_or_default();
        let abstract_ = res
            .get("abstract")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let derivation = res.get("derivation").and_then(Value::as_str).unwrap_or("");
        if kind != "resource" || abstract_ || derivation == "constraint" {
            continue;
        }
        if fhir_version.is_empty() {
            fhir_version = res
                .get("fhirVersion")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
        }
        resources.insert(name.to_string(), parse_def(name, res)?);
    }

    if resources.is_empty() {
        return Err(GenError::Spec("no resource definitions found".into()));
    }
    let wanted: BTreeSet<&str> = resources
        .values()
        .chain(types.values())
        .flat_map(|d| d.elems.iter().filter_map(|e| e.binding.as_deref()))
        .collect();
    let bound = if wanted.is_empty() {
        HashMap::new()
    } else {
        let terms = Terminology::load(dir)?;
        wanted
            .into_iter()
            .filter_map(|url| Some((url.to_string(), terms.expand(url, 0)?)))
            .collect()
    };
    Ok(Spec {
        fhir_version,
        resources,
        types,
        primitives,
        bound,
    })
}

fn read_json(path: &Path) -> Result<Value, GenError> {
    let bytes =
        std::fs::read(path).map_err(|e| GenError::Spec(format!("{}: {e}", path.display())))?;
    serde_json::from_slice(&bytes).map_err(|e| GenError::Spec(format!("{}: {e}", path.display())))
}

fn bundle_resources(bundle: &Value) -> impl Iterator<Item = &Value> {
    bundle
        .get("entry")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("resource"))
}

fn parse_def(name: &str, sd: &Value) -> Result<Def, GenError> {
    let snapshot = sd
        .pointer("/snapshot/element")
        .and_then(Value::as_array)
        .ok_or_else(|| GenError::Spec(format!("{name}: no snapshot")))?;
    let mut elems = Vec::with_capacity(snapshot.len());
    for el in snapshot.iter().skip(1) {
        let path = el
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| GenError::Spec(format!("{name}: element without path")))?
            .to_string();
        let max = el.get("max").and_then(Value::as_str).unwrap_or("1");
        let min = el.get("min").and_then(Value::as_u64).unwrap_or(0);
        let seg = path.rsplit('.').next().unwrap_or(&path);
        let choice = seg.ends_with("[x]");
        let ename = seg.trim_end_matches("[x]").to_string();
        let mut types = Vec::new();
        if let Some(ts) = el.get("type").and_then(Value::as_array) {
            for t in ts {
                let code = type_code(t);
                if let Some(code) = code
                    && !types.contains(&code)
                {
                    types.push(code);
                }
            }
        }
        let content_ref = el
            .get("contentReference")
            .and_then(Value::as_str)
            .map(|s| s.trim_start_matches('#').to_string());
        let binding = el
            .get("binding")
            .filter(|b| b.get("strength").and_then(Value::as_str) == Some("required"))
            .and_then(|b| {
                // R4 and later: `valueSet`. R3: `valueSetReference.reference`
                // or `valueSetUri`.
                b.get("valueSet")
                    .or_else(|| b.pointer("/valueSetReference/reference"))
                    .or_else(|| b.get("valueSetUri"))
                    .and_then(Value::as_str)
            })
            .map(|u| unversioned(u).to_string());
        elems.push(SpecElem {
            path,
            name: ename,
            choice,
            repeats: max != "0" && max != "1",
            omitted: max == "0",
            required: min >= 1 && max != "0",
            types,
            content_ref,
            binding,
        });
    }
    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in elems.iter().enumerate() {
        if let Some(dot) = e.path.rfind('.') {
            children
                .entry(e.path[..dot].to_string())
                .or_default()
                .push(i);
        }
    }
    Ok(Def {
        name: name.to_string(),
        elems,
        children,
    })
}

/// A canonical URL without its `|version` suffix.
fn unversioned(url: &str) -> &str {
    url.split('|').next().unwrap_or(url)
}

/// Nesting allowed between value sets that include one another.
const MAX_VS_DEPTH: usize = 8;

/// The release's own ValueSet and CodeSystem resources, by URL.
struct Terminology {
    value_sets: HashMap<String, Value>,
    code_systems: HashMap<String, Value>,
}

impl Terminology {
    /// `valuesets.json` is required once any binding is; the v2 and v3 code
    /// system bundles are read when the release ships them.
    fn load(dir: &Path) -> Result<Self, GenError> {
        let mut t = Terminology {
            value_sets: HashMap::new(),
            code_systems: HashMap::new(),
        };
        let mut bundles = vec![read_json(&dir.join("valuesets.json"))?];
        for extra in ["v3-codesystems.json", "v2-tables.json"] {
            let p = dir.join(extra);
            if p.exists() {
                bundles.push(read_json(&p)?);
            }
        }
        for b in &bundles {
            for r in bundle_resources(b) {
                let Some(url) = r.get("url").and_then(Value::as_str) else {
                    continue;
                };
                let slot = match r.get("resourceType").and_then(Value::as_str) {
                    Some("ValueSet") => &mut t.value_sets,
                    Some("CodeSystem") => &mut t.code_systems,
                    _ => continue,
                };
                slot.entry(url.to_string()).or_insert_with(|| r.clone());
            }
        }
        Ok(t)
    }

    /// Every code of a code system whose content is complete, nested
    /// concepts included; `None` when the release does not carry it whole.
    fn system_codes(&self, url: &str) -> Option<Vec<String>> {
        fn walk(concepts: &[Value], out: &mut Vec<String>) {
            for c in concepts {
                if let Some(code) = c.get("code").and_then(Value::as_str) {
                    out.push(code.to_string());
                }
                if let Some(kids) = c.get("concept").and_then(Value::as_array) {
                    walk(kids, out);
                }
            }
        }
        let cs = self.code_systems.get(url)?;
        if cs
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|c| c != "complete")
        {
            return None;
        }
        let mut out = Vec::new();
        walk(cs.get("concept").and_then(Value::as_array)?, &mut out);
        (!out.is_empty()).then_some(out)
    }

    /// A value set's codes by system, or `None` when any part of its
    /// definition cannot be enumerated from the release: a filter, an
    /// external or partial code system, an include that is both a system and
    /// value sets, an exclude other than listed concepts, or a missing
    /// value set. Partial enumeration would refuse valid codes, so it is all
    /// or nothing.
    fn expand(&self, url: &str, depth: usize) -> Option<BTreeMap<String, Vec<String>>> {
        if depth > MAX_VS_DEPTH {
            return None;
        }
        let compose = self.value_sets.get(unversioned(url))?.get("compose")?;
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for inc in compose.get("include").and_then(Value::as_array)? {
            if inc.get("filter").is_some() {
                return None;
            }
            let system = inc.get("system").and_then(Value::as_str);
            let nested = inc.get("valueSet").and_then(Value::as_array);
            match (system, nested) {
                (Some(_), Some(_)) | (None, None) => return None,
                (None, Some(vss)) => {
                    for vs in vss {
                        for (sys, codes) in self.expand(vs.as_str()?, depth + 1)? {
                            out.entry(sys).or_default().extend(codes);
                        }
                    }
                }
                (Some(sys), None) => {
                    let codes = match inc.get("concept").and_then(Value::as_array) {
                        Some(cs) => cs
                            .iter()
                            .map(|c| c.get("code").and_then(Value::as_str).map(str::to_string))
                            .collect::<Option<Vec<_>>>()?,
                        None => self.system_codes(sys)?,
                    };
                    out.entry(sys.to_string()).or_default().extend(codes);
                }
            }
        }
        for exc in compose
            .get("exclude")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let sys = exc.get("system").and_then(Value::as_str)?;
            if exc.get("filter").is_some() || exc.get("valueSet").is_some() {
                return None;
            }
            for c in exc.get("concept").and_then(Value::as_array)? {
                let code = c.get("code").and_then(Value::as_str)?;
                if let Some(set) = out.get_mut(sys) {
                    set.remove(code);
                }
            }
        }
        out.retain(|_, codes| !codes.is_empty());
        (!out.is_empty()).then(|| {
            out.into_iter()
                .map(|(s, c)| (s, c.into_iter().collect()))
                .collect()
        })
    }
}

/// Extract the effective type code of one `element.type` entry. FHIRPath
/// system types (R4+) carry the FHIR type in an extension; R3 uses plain
/// codes throughout.
fn type_code(t: &Value) -> Option<String> {
    let code = t.get("code").and_then(Value::as_str)?;
    if let Some(sys) = code.strip_prefix("http://hl7.org/fhirpath/System.") {
        if let Some(exts) = t.get("extension").and_then(Value::as_array) {
            for e in exts {
                if e.get("url").and_then(Value::as_str)
                    == Some("http://hl7.org/fhir/StructureDefinition/structuredefinition-fhir-type")
                    && let Some(v) = e
                        .get("valueUrl")
                        .or_else(|| e.get("valueUri"))
                        .and_then(Value::as_str)
                {
                    return Some(v.to_string());
                }
            }
        }
        // Fall back to the System type's obvious FHIR analogue.
        return Some(
            match sys {
                "String" => "string",
                "Boolean" => "boolean",
                "Integer" => "integer",
                "Decimal" => "decimal",
                "Date" => "date",
                "DateTime" => "dateTime",
                "Time" => "time",
                other => other,
            }
            .to_string(),
        );
    }
    Some(code.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn type_code_and_parse_def_handle_fhirpath_fallbacks_and_errors() {
        for (sys, want) in [
            ("String", "string"),
            ("Boolean", "boolean"),
            ("Integer", "integer"),
            ("Decimal", "decimal"),
            ("Date", "date"),
            ("DateTime", "dateTime"),
            ("Time", "time"),
            ("Custom", "Custom"),
        ] {
            let v = json!({"code": format!("http://hl7.org/fhirpath/System.{sys}")});
            assert_eq!(type_code(&v).as_deref(), Some(want));
        }
        let with_ext = json!({
            "code": "http://hl7.org/fhirpath/System.String",
            "extension": [{
                "url": "http://hl7.org/fhir/StructureDefinition/structuredefinition-fhir-type",
                "valueUri": "code"
            }]
        });
        assert_eq!(type_code(&with_ext).as_deref(), Some("code"));
        // Another extension says nothing about the type.
        let other_ext = json!({
            "code": "http://hl7.org/fhirpath/System.String",
            "extension": [{"url": "http://example.org/other", "valueUri": "code"}]
        });
        assert_eq!(type_code(&other_ext).as_deref(), Some("string"));

        assert!(parse_def("Bad", &json!({})).is_err());
        assert!(
            parse_def(
                "Bad",
                &json!({"snapshot": {"element": [{"path": "Bad"}, {}]}})
            )
            .is_err()
        );
    }
}
