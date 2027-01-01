//! The codes each `required` value set of a release admits.
//!
//! The model generator makes an enum only from a code system
//! ([`super::codes_gen`]), so many `required` value sets have none and their
//! fields stay a plain `code`. Two things still need to know what those
//! fields accept: `fhir-fake`, which must not invent a code, and the
//! cross-release converter, which must not pass one that the target release
//! does not list.
//!
//! A value set is listed only when every part of it can be enumerated from the
//! release's own definitions. A filter, an external or partial code system, or
//! a missing value set leaves it out altogether: part of a list would refuse
//! valid codes. The stores' generator (`fhir-<engine>-gen`) follows the same
//! rule for what a write checks.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ::serde_json::Value;

use super::version::Version;

/// Nesting allowed between value sets that include one another.
const MAX_DEPTH: usize = 8;

/// A value set's codes, by code system URL.
pub type Expansion = BTreeMap<String, BTreeSet<String>>;

/// One release's `ValueSet` and `CodeSystem` resources, by URL.
#[derive(Debug, Default)]
pub struct Terminology {
    value_sets: HashMap<String, Value>,
    code_systems: HashMap<String, Value>,
}

impl Terminology {
    /// Read `valuesets.json`, and the v2 and v3 code system bundles where the
    /// release ships them.
    ///
    /// # Errors
    ///
    /// Any I/O or JSON error from reading a bundle.
    pub fn load(version: Version) -> std::io::Result<Self> {
        let mut bundles = version.code_system_bundles();
        for extra in ["v3-codesystems.json", "v2-tables.json"] {
            let path = version.definitions_dir().join(extra);
            if path.exists() {
                bundles.push(path);
            }
        }
        let mut terminology = Self::default();
        for path in bundles {
            let file = std::io::BufReader::new(std::fs::File::open(&path)?);
            let bundle: Value = ::serde_json::from_reader(file)
                .map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))?;
            terminology.add(&bundle);
        }
        Ok(terminology)
    }

    /// Take from `older` the code systems this release names and does not ship
    /// (R5 and R6 leave HL7's own `terminology.hl7.org` systems, such as
    /// `condition-clinical`, to a separate package). An older release's list
    /// may lack newer codes, so this suits drawing a code, not refusing one.
    pub fn borrow_code_systems(&mut self, older: Self) {
        for (url, system) in older.code_systems {
            self.code_systems.entry(url).or_insert(system);
        }
    }

    /// File a bundle's resources. The first one to claim a URL keeps it.
    fn add(&mut self, bundle: &Value) {
        let entries = bundle["entry"].as_array().map_or(&[][..], Vec::as_slice);
        for resource in entries.iter().map(|e| &e["resource"]) {
            // DSTU2 has no `CodeSystem` resource: a value set declares its
            // codes inline, under the system URL the codes belong to.
            if let Some(inline) = resource.get("codeSystem")
                && let Some(url) = inline["system"].as_str()
            {
                self.code_systems
                    .entry(url.to_string())
                    .or_insert_with(|| inline.clone());
            }
            let Some(url) = resource["url"].as_str() else {
                continue;
            };
            let slot = match resource["resourceType"].as_str() {
                Some("ValueSet") => &mut self.value_sets,
                Some("CodeSystem") => &mut self.code_systems,
                _ => continue,
            };
            slot.entry(url.to_string())
                .or_insert_with(|| resource.clone());
        }
    }

    /// Every code of a code system the release carries whole, nested concepts
    /// included.
    fn system_codes(&self, url: &str) -> Option<BTreeSet<String>> {
        fn walk(concepts: &[Value], out: &mut BTreeSet<String>) {
            for concept in concepts {
                if let Some(code) = concept["code"].as_str() {
                    out.insert(code.to_string());
                }
                if let Some(children) = concept["concept"].as_array() {
                    walk(children, out);
                }
            }
        }
        let system = self.code_systems.get(url)?;
        if system["content"].as_str().is_some_and(|c| c != "complete") {
            return None;
        }
        let mut out = BTreeSet::new();
        walk(system["concept"].as_array()?, &mut out);
        (!out.is_empty()).then_some(out)
    }

    /// The codes of the value set at `url` (without a `|version`), or `None`
    /// when they cannot all be listed.
    #[must_use]
    pub fn expand(&self, url: &str) -> Option<Expansion> {
        self.expand_at(url, 0)
    }

    fn expand_at(&self, url: &str, depth: usize) -> Option<Expansion> {
        if depth > MAX_DEPTH {
            return None;
        }
        let url = url.split('|').next().unwrap_or(url);
        let value_set = self.value_sets.get(url)?;
        let mut out = Expansion::new();
        // DSTU2: the inline codes are members of the value set.
        if let Some(system) = value_set["codeSystem"]["system"].as_str() {
            out.entry(system.to_string())
                .or_default()
                .extend(self.system_codes(system)?);
        }
        let compose = &value_set["compose"];
        // DSTU2 spells a nested value set `compose.import`.
        for import in compose["import"].as_array().into_iter().flatten() {
            self.include_value_set(import.as_str()?, depth, &mut out)?;
        }
        for include in compose["include"].as_array().into_iter().flatten() {
            if include.get("filter").is_some() {
                return None;
            }
            let system = include["system"].as_str();
            match (system, include["valueSet"].as_array()) {
                (Some(_), Some(_)) | (None, None) => return None,
                (None, Some(nested)) => {
                    for url in nested {
                        self.include_value_set(url.as_str()?, depth, &mut out)?;
                    }
                }
                (Some(system), None) => {
                    let codes = match include["concept"].as_array() {
                        Some(concepts) => concepts
                            .iter()
                            .map(|c| c["code"].as_str().map(str::to_string))
                            .collect::<Option<BTreeSet<_>>>()?,
                        None => self.system_codes(system)?,
                    };
                    out.entry(system.to_string()).or_default().extend(codes);
                }
            }
        }
        for exclude in compose["exclude"].as_array().into_iter().flatten() {
            let system = exclude["system"].as_str()?;
            if exclude.get("filter").is_some() || exclude.get("valueSet").is_some() {
                return None;
            }
            for concept in exclude["concept"].as_array()? {
                let code = concept["code"].as_str()?;
                if let Some(codes) = out.get_mut(system) {
                    codes.remove(code);
                }
            }
        }
        out.retain(|_, codes| !codes.is_empty());
        (!out.is_empty()).then_some(out)
    }

    fn include_value_set(&self, url: &str, depth: usize, out: &mut Expansion) -> Option<()> {
        for (system, codes) in self.expand_at(url, depth + 1)? {
            out.entry(system).or_default().extend(codes);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::serde_json::json;

    fn terminology(resources: &[Value]) -> Terminology {
        let mut out = Terminology::default();
        let entries: Vec<Value> = resources.iter().map(|r| json!({ "resource": r })).collect();
        out.add(&json!({ "entry": entries }));
        out
    }

    fn codes(t: &Terminology, url: &str) -> Option<Vec<String>> {
        Some(t.expand(url)?.into_values().flatten().collect())
    }

    #[test]
    fn a_composition_is_listed_whole_or_not_at_all() {
        let t = terminology(&[
            json!({ "resourceType": "CodeSystem", "url": "urn:s", "content": "complete",
                    "concept": [{ "code": "a", "concept": [{ "code": "b" }] }, { "code": "c" }] }),
            json!({ "resourceType": "CodeSystem", "url": "urn:part", "content": "fragment",
                    "concept": [{ "code": "p" }] }),
            json!({ "resourceType": "ValueSet", "url": "urn:all",
                    "compose": { "include": [{ "system": "urn:s" }],
                                 "exclude": [{ "system": "urn:s", "concept": [{ "code": "c" }] }] } }),
            json!({ "resourceType": "ValueSet", "url": "urn:nested",
                    "compose": { "include": [{ "valueSet": ["urn:all|1"] },
                                             { "system": "urn:x", "concept": [{ "code": "z" }] }] } }),
            json!({ "resourceType": "ValueSet", "url": "urn:filtered",
                    "compose": { "include": [{ "system": "urn:s", "filter": [{}] }] } }),
            json!({ "resourceType": "ValueSet", "url": "urn:partial",
                    "compose": { "include": [{ "system": "urn:s" }, { "system": "urn:part" }] } }),
            json!({ "resourceType": "ValueSet", "url": "urn:external",
                    "compose": { "include": [{ "system": "urn:ietf:bcp:13" }] } }),
        ]);
        assert_eq!(codes(&t, "urn:all").expect("listed"), ["a", "b"]);
        assert_eq!(codes(&t, "urn:nested|2").expect("listed"), ["a", "b", "z"]);
        for url in ["urn:filtered", "urn:partial", "urn:external", "urn:missing"] {
            assert!(t.expand(url).is_none(), "{url}");
        }
    }

    #[test]
    fn a_code_system_a_release_does_not_ship_can_be_borrowed() {
        let mut t = terminology(&[json!({ "resourceType": "ValueSet", "url": "urn:vs",
                    "compose": { "include": [{ "system": "urn:s" }] } })]);
        assert!(t.expand("urn:vs").is_none());
        t.borrow_code_systems(terminology(&[
            json!({ "resourceType": "CodeSystem", "url": "urn:s", "content": "complete",
                    "concept": [{ "code": "a" }] }),
        ]));
        assert_eq!(codes(&t, "urn:vs").expect("listed"), ["a"]);
    }

    #[test]
    fn dstu2_inline_codes_and_imports_are_listed() {
        let t = terminology(&[
            json!({ "resourceType": "ValueSet", "url": "urn:inline",
                    "codeSystem": { "system": "urn:s", "concept": [{ "code": "a" }] } }),
            json!({ "resourceType": "ValueSet", "url": "urn:importer",
                    "compose": { "import": ["urn:inline"],
                                 "include": [{ "system": "urn:s" }] } }),
        ]);
        assert_eq!(codes(&t, "urn:inline").expect("listed"), ["a"]);
        assert_eq!(codes(&t, "urn:importer").expect("listed"), ["a"]);
    }
}
