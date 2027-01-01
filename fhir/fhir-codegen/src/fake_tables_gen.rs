//! Generating the lookup tables `fhir-fake` needs and the model cannot give it.
//!
//! `fhir-fake` builds instances by walking each release's compiled-in
//! `meta` table, which says what elements exist and how many of each. Two facts
//! are missing from that table, and both are needed to produce instances that
//! pass `Validate`:
//!
//! 1. **Which codes a `required` binding accepts.** A field bound `required` to
//!    a value set that this generator turned into a `codes` enum is typed
//!    `Coded<E>`, and `Coded::Unknown` is a validation issue. The model has no
//!    run-time list of an enum's variants (serde's derive keeps it private), so
//!    the codes are written out here, keyed by the binding's value-set URL —
//!    exactly the string the `meta` table carries in `BindingMeta::value_set`,
//!    minus any `|version` suffix. A value set with no enum is listed too
//!    ([`super::terminology`]): `Validate` does not see its codes, but the
//!    stores refuse an invented one. A bound `Coding` or `CodeableConcept`
//!    needs each code's system as well.
//! 2. **Which type names are concrete resources.** The `meta` table mixes
//!    resources, datatypes, and abstract bases (`DomainResource`), and nothing
//!    in a path says which is which.
//!
//! The output is one file per release, `fhir-fake/src/tables/<release>.rs`,
//! committed like every other generated file and checked for drift by this
//! crate's tests.
//!
//! ```sh
//! cargo run -p fhir-codegen -- r4 --fake-tables   # writes fhir-fake/src/tables/r4.rs
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use super::codes_gen::CodeEnum;
use super::terminology::Terminology;
use super::version::Version;
use super::{meta_gen, naming, spec};

/// The tables for one release.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tables {
    /// Every concrete (non-abstract) resource type, sorted and deduplicated.
    pub resource_types: Vec<String>,
    /// Value-set URL (without `|version`) to the codes a `required` binding to
    /// it accepts ([`code_lists`]).
    pub value_sets: BTreeMap<String, Vec<String>>,
    /// Value-set URL to the `(system, code)` pairs, for the value sets that a
    /// `Coding` or `CodeableConcept` is bound to with `required` strength.
    pub codings: BTreeMap<String, Vec<(String, String)>>,
}

/// Where a release's tables are written: `fhir-fake/src/tables/<module>.rs`.
#[must_use]
pub fn default_path(version: Version) -> PathBuf {
    crate::workspace_root()
        .join("fhir-fake")
        .join("src")
        .join("tables")
        .join(format!("{}.rs", version.module()))
}

/// Every `required` value set of a release whose codes can be listed, as
/// value-set URL (without `|version`) to codes.
///
/// Where the model has a `codes` enum, the list is the enum's codes, narrowed
/// to those the value set also lists, so that both `Validate` and a check of
/// the value set accept every one of them. A one-variant enum is not used by
/// the model (T36), so it counts only when nothing else lists the codes.
///
/// # Errors
///
/// Any I/O or JSON error from reading the specification bundles.
pub fn code_lists(version: Version) -> std::io::Result<BTreeMap<String, Vec<String>>> {
    code_lists_from(version, &Terminology::load(version)?)
}

/// [`code_lists`] against the given definitions.
fn code_lists_from(
    version: Version,
    terminology: &Terminology,
) -> std::io::Result<BTreeMap<String, Vec<String>>> {
    let enums = crate::plan_code_enums(version)?;
    let by_name: BTreeMap<&str, &CodeEnum> = enums.iter().map(|e| (e.name.as_str(), e)).collect();

    let mut lists = BTreeMap::new();
    for element in meta_gen::collect(version)?.values() {
        let Some(url) = required_value_set(element) else {
            continue;
        };
        // The same name resolution `plan::Context::code_enum_for` applies when
        // it decides a field is `Coded<E>`: the URL's last segment names the enum.
        let Some(slug) = url.rsplit('/').next() else {
            continue;
        };
        let variants: Option<Vec<String>> = by_name
            .get(naming::enum_name(slug).as_str())
            .map(|e| e.variants.iter().map(|v| v.code.clone()).collect());
        let listed: Option<Vec<String>> = terminology.expand(url).map(|expansion| {
            let unique: BTreeSet<String> = expansion.into_values().flatten().collect();
            unique.into_iter().collect()
        });
        let codes = match (variants, listed) {
            (Some(variants), Some(listed)) if variants.len() > 1 => {
                let both: Vec<String> = variants
                    .iter()
                    .filter(|code| listed.binary_search(code).is_ok())
                    .cloned()
                    .collect();
                if both.is_empty() { variants } else { both }
            }
            (Some(variants), None) => variants,
            (_, Some(listed)) => listed,
            (None, None) => continue,
        };
        lists.entry(url.to_string()).or_insert(codes);
    }
    Ok(lists)
}

/// The value set an element is bound to with `required` strength, without its
/// `|version`.
fn required_value_set(element: &spec::ElementDefinition) -> Option<&str> {
    let binding = element.binding.as_ref()?;
    if binding.strength != "required" {
        return None;
    }
    let value_set = binding.value_set()?;
    Some(value_set.split('|').next().unwrap_or(value_set))
}

/// The `(system, code)` pairs of each value set that a `Coding`,
/// `CodeableConcept` or `CodeableReference` is bound to with `required`
/// strength.
fn coding_lists(
    version: Version,
    terminology: &Terminology,
) -> std::io::Result<BTreeMap<String, Vec<(String, String)>>> {
    let mut lists = BTreeMap::new();
    for element in meta_gen::collect(version)?.values() {
        let coded = element.types.iter().any(|t| {
            matches!(
                t.code.as_str(),
                "Coding" | "CodeableConcept" | "CodeableReference"
            )
        });
        let Some(url) = required_value_set(element).filter(|_| coded) else {
            continue;
        };
        let Some(expansion) = terminology.expand(url) else {
            continue;
        };
        let pairs: Vec<(String, String)> = expansion
            .into_iter()
            .flat_map(|(system, codes)| codes.into_iter().map(move |c| (system.clone(), c)))
            .collect();
        lists.insert(url.to_string(), pairs);
    }
    Ok(lists)
}

/// Read one release's definitions and collect its tables.
///
/// # Errors
///
/// Any I/O or JSON error from reading the specification bundles.
pub fn collect(version: Version) -> std::io::Result<Tables> {
    // The generator draws from these lists and refuses nothing by them, so a
    // code system an R5 or R6 value set names and does not ship is taken from
    // R4B. [`code_lists`] alone, which the converter reports by, does not.
    let mut terminology = Terminology::load(version)?;
    if matches!(version, Version::R5 | Version::R6) {
        terminology.borrow_code_systems(Terminology::load(Version::R4B)?);
    }
    let value_sets = code_lists_from(version, &terminology)?;
    let codings = coding_lists(version, &terminology)?;

    let mut resource_types = Vec::new();
    for sd in spec::read_structure_definitions(&version.resources_bundle())? {
        // A constraint profile (`vitalsigns`) is also `kind: resource`, but it
        // repeats its base type's name, which the dedup below removes.
        if sd.kind_name() == "resource" && !sd.is_abstract {
            resource_types.push(sd.type_name().to_string());
        }
    }
    resource_types.sort();
    resource_types.dedup();

    Ok(Tables {
        resource_types,
        value_sets,
        codings,
    })
}

/// Render the tables as the Rust module `fhir-fake` compiles.
#[must_use]
pub fn render(tables: &Tables, version: Version) -> String {
    let label = version.label();
    let module = version.module();
    let mut out = format!(
        "//! Generated lookup tables for `fhir-fake` — DO NOT EDIT.\n\
         //!\n\
         //! Produced from the FHIR {label} specification JSON by\n\
         //! `fhir_codegen::fake_tables_gen`. Regenerate with\n\
         //! `cargo run -p fhir-codegen -- {module} --fake-tables`.\n\
         \n\
         /// Every concrete resource type FHIR {label} defines, sorted.\n\
         pub(crate) static RESOURCE_TYPES: &[&str] = &[\n"
    );
    for name in &tables.resource_types {
        let _ = writeln!(out, "    {name:?},");
    }
    out.push_str(
        "];\n\
         \n\
         /// The codes a `required` binding accepts, keyed by value-set URL without\n\
         /// its `|version` suffix, sorted by URL for binary search.\n\
         pub(crate) static VALUE_SETS: &[(&str, &[&str])] = &[\n",
    );
    for (url, codes) in &tables.value_sets {
        let codes: Vec<String> = codes.iter().map(|c| format!("{c:?}")).collect();
        let _ = writeln!(out, "    ({url:?}, &[{}]),", codes.join(", "));
    }
    out.push_str(
        "];\n\
         \n\
         /// The `(system, code)` pairs a `required` binding on a `Coding` or\n\
         /// `CodeableConcept` accepts, keyed and sorted as `VALUE_SETS`.\n\
         pub(crate) static CODINGS: &[(&str, &[(&str, &str)])] = &[\n",
    );
    for (url, pairs) in &tables.codings {
        let pairs: Vec<String> = pairs
            .iter()
            .map(|(s, c)| format!("({s:?}, {c:?})"))
            .collect();
        let _ = writeln!(out, "    ({url:?}, &[{}]),", pairs.join(", "));
    }
    out.push_str("];\n");
    out
}

/// Collect, render and write one release's tables to `path`, leaving the file
/// untouched when it already matches (`R8.12`).
///
/// # Errors
///
/// Any error reading the specification or writing the file.
pub fn write_into(version: Version, path: &std::path::Path) -> std::io::Result<Tables> {
    let tables = collect(version)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_if_changed(path, &render(&tables, version))?;
    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_sorted_static_tables() {
        let tables = Tables {
            resource_types: vec!["Observation".into(), "Patient".into()],
            value_sets: BTreeMap::from([(
                "http://hl7.org/fhir/ValueSet/administrative-gender".to_string(),
                vec!["male".into(), "female".into()],
            )]),
            codings: BTreeMap::from([(
                "http://hl7.org/fhir/ValueSet/condition-clinical".to_string(),
                vec![("urn:s".into(), "active".into())],
            )]),
        };
        let out = render(&tables, Version::R4);
        assert!(out.contains(
            "(\"http://hl7.org/fhir/ValueSet/condition-clinical\", &[(\"urn:s\", \"active\")]),"
        ));
        assert!(out.contains("pub(crate) static RESOURCE_TYPES: &[&str] = &[\n    \"Observation\",\n    \"Patient\",\n];"));
        assert!(out.contains(
            "(\"http://hl7.org/fhir/ValueSet/administrative-gender\", &[\"male\", \"female\"]),"
        ));
        assert!(out.contains("cargo run -p fhir-codegen -- r4 --fake-tables"));
    }

    #[test]
    fn r4_tables_know_patient_and_administrative_gender() {
        let tables = collect(Version::R4).expect("R4 definitions");
        assert!(tables.resource_types.iter().any(|t| t == "Patient"));
        // Abstract bases are not instantiable.
        assert!(!tables.resource_types.iter().any(|t| t == "DomainResource"));
        let gender = &tables.value_sets["http://hl7.org/fhir/ValueSet/administrative-gender"];
        assert_eq!(gender, &["male", "female", "other", "unknown"]);
    }

    /// The committed tables are what the generator produces now (`R8.11`).
    /// A failure means the specification or the planner changed: regenerate
    /// with `cargo run -p fhir-codegen -- <release> --fake-tables`.
    #[test]
    fn committed_tables_match_the_generator() {
        for version in [
            Version::R2,
            Version::R3,
            Version::R4,
            Version::R4B,
            Version::R5,
            Version::R6,
        ] {
            let path = default_path(version);
            let committed = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let fresh = crate::rustfmt(&render(&collect(version).expect("definitions"), version))
                .expect("rustfmt available");
            assert!(committed == fresh, "{} is stale", path.display());
        }
    }

    /// As above, for the lists each release crate compiles. A failure means
    /// `cargo run -p fhir-codegen -- <release> --required-codes` is due.
    #[test]
    fn committed_required_codes_match_the_generator() {
        for version in [
            Version::R2,
            Version::R3,
            Version::R4,
            Version::R4B,
            Version::R5,
            Version::R6,
        ] {
            let path = version.source_dir().join("meta").join("required_codes.rs");
            let committed = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let lists = code_lists(version).expect("definitions");
            let fresh = crate::rustfmt(&crate::meta_gen::render_required_codes(&lists, version))
                .expect("rustfmt available");
            assert!(committed == fresh, "{} is stale", path.display());
        }
    }
}
