//! Parse FHIR R5 specifications JSON file.
//!
//! Files:
//!
//! - conceptmaps.json
//! - dataelements.json
//! - profiles-others.json
//! - profiles-resources.json
//! - profiles-types.json
//! - valuesets.json
//!
//! And the version information file:
//!
//! - version.info

pub mod all;
pub mod choice_gen;
pub mod coded_gen;
pub mod concept_maps;
pub mod data_elements;
pub mod meta;
pub mod option_vec_gen;
pub mod profiles_others;
pub mod profiles_resources;
pub mod profiles_types;
pub mod search_parameters;
pub mod siblings;
pub mod value_sets;
pub mod vec1_gen;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub static DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("r5")
        .join("parse")
});

/// The committed R5 model's source directory.
#[must_use]
pub fn model_source() -> PathBuf {
    crate::workspace_root().join("fhir-r5").join("src")
}

/// The Rust files of a `group` (`types` or `resources`) under `src`, sorted.
fn group_files(src: &Path, group: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(src.join(group))
        .expect("read group dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    files.sort();
    files
}
