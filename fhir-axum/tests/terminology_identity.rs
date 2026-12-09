//! Reproducible fixtures at the `snomed` (`0.56.1`) release-identity
//! boundary (`spec/lessons/ferrohealth/tasks.md` Task 4).
//!
//! Exercises whether RF2 `SnapshotStore` metadata distinguishes a match, a
//! contradiction (Release A's syntactically valid URI paired with Release B's
//! content), and insufficient evidence across International, extension, and
//! partial handwritten fixtures.

use std::path::{Path, PathBuf};

use fhir_axum::terminology::{
    check_version_evidence, detect_release_identity, load, ReleaseIdentity, VersionEvidence,
};
use snomed::core::constants::{CORE_MODULE, MODEL_COMPONENT_MODULE, ROOT_CONCEPT};
use snomed::core::sctid::{ComponentType, SctId};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("fhir-axum-term-id-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir scratch");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_rf2(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write fixture");
}

fn write_minimal_concepts(root: &Path, ns: &str, date: &str, module_id: SctId) {
    write_rf2(
        root,
        &format!("Snapshot/Terminology/sct2_Concept_Snapshot_{ns}_{date}.txt"),
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tdefinitionStatusId\n\
             {ROOT_CONCEPT}\t{date}\t1\t{module_id}\t900000000000074008\n"
        ),
    );
}

fn mod_dep_header() -> &'static str {
    "id\teffectiveTime\tactive\tmoduleId\trefsetId\treferencedComponentId\tsourceEffectiveTime\ttargetEffectiveTime\n"
}

fn mod_dep_row(
    uuid_tail: u32,
    effective_time: &str,
    active: u8,
    source_module: SctId,
    target_module: SctId,
    source_effective_time: &str,
    target_effective_time: &str,
) -> String {
    format!(
        "80000000-0000-4000-8000-{uuid_tail:012}\t{effective_time}\t{active}\t\
         {source_module}\t900000000000534007\t{target_module}\t\
         {source_effective_time}\t{target_effective_time}\n"
    )
}

#[test]
fn international_snapshot_matches_matching_version_uri() {
    let scratch = ScratchDir::new("int-match");
    write_minimal_concepts(scratch.path(), "INT", "20240101", CORE_MODULE);
    write_rf2(
        scratch.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_INT_20240101.txt",
        &format!(
            "{}{}",
            mod_dep_header(),
            mod_dep_row(
                1,
                "20240101",
                1,
                CORE_MODULE,
                MODEL_COMPONENT_MODULE,
                "20240101",
                "20240101",
            )
        ),
    );

    let uri = format!("http://snomed.info/sct/{CORE_MODULE}/version/20240101");
    let term = load(scratch.path(), Some(uri.clone()), None).expect("load international");
    match check_version_evidence(&term.store, Some(&uri)) {
        VersionEvidence::Match(ed) => {
            assert_eq!(ed.module_id, CORE_MODULE);
            assert_eq!(ed.effective_time.as_u32(), 20240101);
            assert_eq!(ed.version_uri, uri);
        }
        other => panic!("expected Match, got {other:?}"),
    }
}

#[test]
fn extension_snapshot_identifies_top_extension_module_over_core_dependency() {
    let scratch = ScratchDir::new("ext-match");
    let ext_module = SctId::compose(73, ComponentType::Concept, Some(1000124)).expect("ext sctid");
    write_minimal_concepts(scratch.path(), "US1000124", "20240901", ext_module);
    write_rf2(
        scratch.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_US1000124_20240901.txt",
        &format!(
            "{}{}{}{}",
            mod_dep_header(),
            mod_dep_row(
                10,
                "20240301",
                1,
                CORE_MODULE,
                MODEL_COMPONENT_MODULE,
                "20240301",
                "20240301",
            ),
            mod_dep_row(
                11,
                "20240901",
                1,
                ext_module,
                CORE_MODULE,
                "20240901",
                "20240301",
            ),
            mod_dep_row(
                12,
                "20240901",
                1,
                ext_module,
                MODEL_COMPONENT_MODULE,
                "20240901",
                "20240301",
            ),
        ),
    );

    let uri = format!("http://snomed.info/sct/{ext_module}/version/20240901");
    let term = load(scratch.path(), Some(uri.clone()), None).expect("load extension");
    match check_version_evidence(&term.store, Some(&uri)) {
        VersionEvidence::Match(ed) => {
            assert_eq!(ed.module_id, ext_module);
            assert_eq!(ed.effective_time.as_u32(), 20240901);
            assert_eq!(ed.version_uri, uri);
        }
        other => panic!("expected extension Match, got {other:?}"),
    }

    // Pairing the same extension archive with the International URI is a contradiction.
    let int_uri = format!("http://snomed.info/sct/{CORE_MODULE}/version/20240301");
    match check_version_evidence(&term.store, Some(&int_uri)) {
        VersionEvidence::Contradiction {
            configured,
            detected,
        } => {
            assert_eq!(configured, int_uri);
            assert_eq!(detected.module_id, ext_module);
            assert_eq!(detected.version_uri, uri);
        }
        other => panic!("expected Contradiction on International URI, got {other:?}"),
    }
}

#[test]
fn release_a_uri_paired_with_release_b_content_detects_contradiction() {
    let scratch = ScratchDir::new("contradiction");
    // Release B content: International 20240701.
    write_minimal_concepts(scratch.path(), "INT", "20240701", CORE_MODULE);
    write_rf2(
        scratch.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_INT_20240701.txt",
        &format!(
            "{}{}",
            mod_dep_header(),
            mod_dep_row(
                20,
                "20240701",
                1,
                CORE_MODULE,
                MODEL_COMPONENT_MODULE,
                "20240701",
                "20240701",
            )
        ),
    );

    // Release A URI: International 20240101 (syntactically valid).
    let release_a = format!("http://snomed.info/sct/{CORE_MODULE}/version/20240101");
    let release_b = format!("http://snomed.info/sct/{CORE_MODULE}/version/20240701");

    // Existing loader accepts the mismatched URI without inspecting ModuleDependency.
    let term = load(scratch.path(), Some(release_a.clone()), None).expect("current SV2.20 loads");
    assert_eq!(term.version.as_deref(), Some(release_a.as_str()));

    // Boundary inspection distinguishes the contradiction cleanly.
    match check_version_evidence(&term.store, term.version.as_deref()) {
        VersionEvidence::Contradiction {
            configured,
            detected,
        } => {
            assert_eq!(configured, release_a);
            assert_eq!(detected.module_id, CORE_MODULE);
            assert_eq!(detected.effective_time.as_u32(), 20240701);
            assert_eq!(detected.version_uri, release_b);
        }
        other => panic!("expected Contradiction, got {other:?}"),
    }

    // Unversioned configuration stays InsufficientEvidence (never silently promotes detected URI).
    match check_version_evidence(&term.store, None) {
        VersionEvidence::InsufficientEvidence { configured, reason } => {
            assert_eq!(configured, None);
            assert!(reason.contains("FHIR_AXUM_SNOMED_VERSION"), "{reason}");
        }
        other => panic!("expected InsufficientEvidence for unversioned, got {other:?}"),
    }
}

#[test]
fn partial_and_ambiguous_snapshots_report_insufficient_evidence() {
    let uri = format!("http://snomed.info/sct/{CORE_MODULE}/version/20240101");

    // 1. Partial handwritten fixture (no ModuleDependency refset file at all).
    let partial = ScratchDir::new("partial");
    write_minimal_concepts(partial.path(), "INT", "20240101", CORE_MODULE);
    let term_partial = load(partial.path(), Some(uri.clone()), None).expect("load partial");
    assert_eq!(
        detect_release_identity(&term_partial.store),
        ReleaseIdentity::InsufficientEvidence("no active ModuleDependency rows in SnapshotStore")
    );
    match check_version_evidence(&term_partial.store, Some(&uri)) {
        VersionEvidence::InsufficientEvidence { configured, reason } => {
            assert_eq!(configured.as_deref(), Some(uri.as_str()));
            assert!(reason.contains("ModuleDependency"), "{reason}");
        }
        other => panic!("expected InsufficientEvidence, got {other:?}"),
    }

    // 2. Multiple independent top modules (two extensions depending on CORE_MODULE).
    let multi = ScratchDir::new("multi-top");
    let ext_a = SctId::compose(73, ComponentType::Concept, Some(1000124)).expect("ext_a");
    let ext_b = SctId::compose(99, ComponentType::Concept, Some(1000001)).expect("ext_b");
    write_minimal_concepts(multi.path(), "INT", "20240901", CORE_MODULE);
    write_rf2(
        multi.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_INT_20240901.txt",
        &format!(
            "{}{}{}{}",
            mod_dep_header(),
            mod_dep_row(
                30,
                "20240101",
                1,
                CORE_MODULE,
                MODEL_COMPONENT_MODULE,
                "20240101",
                "20240101"
            ),
            mod_dep_row(
                31,
                "20240901",
                1,
                ext_a,
                CORE_MODULE,
                "20240901",
                "20240101"
            ),
            mod_dep_row(
                32,
                "20240801",
                1,
                ext_b,
                CORE_MODULE,
                "20240801",
                "20240101"
            ),
        ),
    );
    let term_multi = load(multi.path(), Some(uri.clone()), None).expect("load multi");
    assert_eq!(
        detect_release_identity(&term_multi.store),
        ReleaseIdentity::InsufficientEvidence(
            "multiple independent top modules in ModuleDependency"
        )
    );

    // 3. Cyclic ModuleDependency graph with no unreferenced top module.
    let cyclic = ScratchDir::new("cyclic");
    write_minimal_concepts(cyclic.path(), "INT", "20240901", CORE_MODULE);
    write_rf2(
        cyclic.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_INT_20240901.txt",
        &format!(
            "{}{}{}",
            mod_dep_header(),
            mod_dep_row(40, "20240901", 1, ext_a, ext_b, "20240901", "20240901"),
            mod_dep_row(41, "20240901", 1, ext_b, ext_a, "20240901", "20240901"),
        ),
    );
    let term_cyclic = load(cyclic.path(), Some(uri.clone()), None).expect("load cyclic");
    assert_eq!(
        detect_release_identity(&term_cyclic.store),
        ReleaseIdentity::InsufficientEvidence(
            "cyclic ModuleDependency graph with no unreferenced top module"
        )
    );

    // 4. Conflicting active sourceEffectiveTime on a single top module.
    let conflict = ScratchDir::new("conflict-times");
    write_minimal_concepts(conflict.path(), "INT", "20240901", ext_a);
    write_rf2(
        conflict.path(),
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_US1000124_20240901.txt",
        &format!(
            "{}{}{}",
            mod_dep_header(),
            mod_dep_row(
                50,
                "20240901",
                1,
                ext_a,
                CORE_MODULE,
                "20240901",
                "20240301"
            ),
            mod_dep_row(
                51,
                "20240301",
                1,
                ext_a,
                MODEL_COMPONENT_MODULE,
                "20240301",
                "20240301"
            ),
        ),
    );
    let term_conflict = load(conflict.path(), Some(uri), None).expect("load conflict");
    assert_eq!(
        detect_release_identity(&term_conflict.store),
        ReleaseIdentity::InsufficientEvidence(
            "conflicting active sourceEffectiveTime values on top module"
        )
    );
}
