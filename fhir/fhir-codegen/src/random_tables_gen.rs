//! Generating the lookup tables `fhir-random` needs and the model cannot give it.
//!
//! `fhir-random` builds instances by walking each release's compiled-in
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
//!    minus any `|version` suffix.
//! 2. **Which type names are concrete resources.** The `meta` table mixes
//!    resources, datatypes, and abstract bases (`DomainResource`), and nothing
//!    in a path says which is which.
//!
//! The output is one file per release, `fhir-random/src/tables/<release>.rs`,
//! committed like every other generated file and checked for drift by this
//! crate's tests.
//!
//! ```sh
//! cargo run -p fhir-codegen -- r4 --random-tables   # writes fhir-random/src/tables/r4.rs
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use super::codes_gen::CodeEnum;
use super::version::Version;
use super::{meta_gen, naming, spec};

/// The two tables for one release.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tables {
    /// Every concrete (non-abstract) resource type, sorted and deduplicated.
    pub resource_types: Vec<String>,
    /// Value-set URL (without `|version`) to the codes a `required` binding to
    /// it accepts, in specification order. Only value sets that map to a
    /// generated `codes` enum appear: a binding to any other value set is typed
    /// as a plain `code`, which `Validate` checks only for lexical form.
    pub value_sets: BTreeMap<String, Vec<String>>,
}

/// Where a release's tables are written: `fhir-random/src/tables/<module>.rs`.
#[must_use]
pub fn default_path(version: Version) -> PathBuf {
    crate::workspace_root()
        .join("fhir-random")
        .join("src")
        .join("tables")
        .join(format!("{}.rs", version.module()))
}

/// Read one release's definitions and collect its tables.
///
/// # Errors
///
/// Any I/O or JSON error from reading the specification bundles.
pub fn collect(version: Version) -> std::io::Result<Tables> {
    let enums = crate::plan_code_enums(version)?;
    let by_name: BTreeMap<&str, &CodeEnum> = enums.iter().map(|e| (e.name.as_str(), e)).collect();

    let mut value_sets = BTreeMap::new();
    for element in meta_gen::collect(version)?.values() {
        let Some(binding) = &element.binding else {
            continue;
        };
        if binding.strength != "required" {
            continue;
        }
        let Some(value_set) = binding.value_set() else {
            continue;
        };
        // The same name resolution `plan::Context::code_enum_for` applies when
        // it decides a field is `Coded<E>`: the URL's last segment names the enum.
        let url = value_set.split('|').next().unwrap_or(value_set);
        let Some(slug) = url.rsplit('/').next() else {
            continue;
        };
        if let Some(code_enum) = by_name.get(naming::enum_name(slug).as_str()) {
            value_sets
                .entry(url.to_string())
                .or_insert_with(|| code_enum.variants.iter().map(|v| v.code.clone()).collect());
        }
    }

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
    })
}

/// Render the tables as the Rust module `fhir-random` compiles.
#[must_use]
pub fn render(tables: &Tables, version: Version) -> String {
    let label = version.label();
    let module = version.module();
    let mut out = format!(
        "//! Generated lookup tables for `fhir-random` — DO NOT EDIT.\n\
         //!\n\
         //! Produced from the FHIR {label} specification JSON by\n\
         //! `fhir_codegen::random_tables_gen`. Regenerate with\n\
         //! `cargo run -p fhir-codegen -- {module} --random-tables`.\n\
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
        };
        let out = render(&tables, Version::R4);
        assert!(out.contains("pub(crate) static RESOURCE_TYPES: &[&str] = &[\n    \"Observation\",\n    \"Patient\",\n];"));
        assert!(out.contains(
            "(\"http://hl7.org/fhir/ValueSet/administrative-gender\", &[\"male\", \"female\"]),"
        ));
        assert!(out.contains("cargo run -p fhir-codegen -- r4 --random-tables"));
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
    /// with `cargo run -p fhir-codegen -- <release> --random-tables`.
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
}
