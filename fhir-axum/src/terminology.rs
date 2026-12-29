//! The SNOMED CT® release behind the terminology operations (`SV1.11`,
//! `SV2.20`).
//!
//! One RF2 Snapshot, loaded into memory once at boot and never replaced —
//! the same lifetime as the FHIR stores, and a `OnceLock` for the same
//! reason (`crate::store`). The terminology semantics are `snomed-fhir`'s;
//! this module only holds the release and the two pieces of context
//! snomed-rust's `spec/11-fhir.md` says only the host has: which release
//! this is (`version`), and which language refset stands for the display
//! language.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use jiff::civil::Date;
use snomed::core::constants::MODULE_DEPENDENCY_REFSET;
use snomed::core::sctid::{ComponentType, SctId};
use snomed::core::time::EffectiveTime;
use snomed::rf2::ReleaseType;
use snomed::store::{SnapshotStore, SnapshotStoreBuilder};

/// `FHIR_AXUM_SNOMED_RF2`: the extracted RF2 release directory.
pub const ENV_RF2: &str = "FHIR_AXUM_SNOMED_RF2";
/// `FHIR_AXUM_SNOMED_VERSION`: the loaded release's version URI.
pub const ENV_VERSION: &str = "FHIR_AXUM_SNOMED_VERSION";
/// `FHIR_AXUM_SNOMED_LANGUAGE_REFSET`: the language refset for `display`.
pub const ENV_LANGUAGE_REFSET: &str = "FHIR_AXUM_SNOMED_LANGUAGE_REFSET";

/// The loaded release and the host-supplied context around it.
pub struct Terminology {
    pub store: SnapshotStore,
    /// The configured version URI, if any. A requested version is served
    /// only when it equals this (`SV2.20`).
    pub version: Option<String>,
    pub language_refset: Option<SctId>,
}

/// An edition module and release date uniquely identified from RF2
/// `ModuleDependency` (`900000000000534007`) Snapshot rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEdition {
    pub module_id: SctId,
    pub effective_time: EffectiveTime,
    pub version_uri: String,
}

/// What [`SnapshotStore`] metadata alone proves about the loaded archive's
/// SNOMED CT edition and version URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseIdentity {
    Identified(DetectedEdition),
    InsufficientEvidence(&'static str),
}

/// Comparison of an operator-supplied `FHIR_AXUM_SNOMED_VERSION` URI
/// against the edition metadata present in [`SnapshotStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionEvidence {
    Match(DetectedEdition),
    Contradiction {
        configured: String,
        detected: DetectedEdition,
    },
    InsufficientEvidence {
        configured: Option<String>,
        reason: &'static str,
    },
}

/// Inspect active `ModuleDependency` (`900000000000534007`) rows in `store`
/// to determine whether the loaded Snapshot uniquely identifies one edition
/// module and release date.
pub fn detect_release_identity(store: &SnapshotStore) -> ReleaseIdentity {
    // `SnapshotStore::module_dependency_members(MODULE_DEPENDENCY_REFSET, target)`
    // indexes active rows by `(core.refset_id, core.referenced_component_id)` —
    // the depended-on target module — rather than `core.module_id`, while
    // `refset_members` yields every distinct target module in that refset.
    let mut sources: BTreeMap<SctId, BTreeSet<EffectiveTime>> = BTreeMap::new();
    let mut depended_on: BTreeSet<SctId> = BTreeSet::new();

    for target in store.refset_members(MODULE_DEPENDENCY_REFSET) {
        for row in store.module_dependency_members(MODULE_DEPENDENCY_REFSET, target) {
            sources
                .entry(row.core.module_id)
                .or_default()
                .insert(row.source_effective_time);
            if row.core.module_id != row.core.referenced_component_id {
                depended_on.insert(row.core.referenced_component_id);
            }
        }
    }

    if sources.is_empty() {
        return ReleaseIdentity::InsufficientEvidence(
            "no active ModuleDependency rows in SnapshotStore",
        );
    }

    let top: Vec<(&SctId, &BTreeSet<EffectiveTime>)> = sources
        .iter()
        .filter(|(module_id, _)| !depended_on.contains(module_id))
        .collect();

    match top.as_slice() {
        [] => ReleaseIdentity::InsufficientEvidence(
            "cyclic ModuleDependency graph with no unreferenced top module",
        ),
        [(&module_id, times)] => {
            if times.len() != 1 {
                return ReleaseIdentity::InsufficientEvidence(
                    "conflicting active sourceEffectiveTime values on top module",
                );
            }
            let effective_time = *times.iter().next().expect("len == 1");
            let version_uri =
                format!("http://snomed.info/sct/{module_id}/version/{effective_time}");
            ReleaseIdentity::Identified(DetectedEdition {
                module_id,
                effective_time,
                version_uri,
            })
        }
        _ => ReleaseIdentity::InsufficientEvidence(
            "multiple independent top modules in ModuleDependency",
        ),
    }
}

/// Compare an optional `FHIR_AXUM_SNOMED_VERSION` URI against what
/// [`detect_release_identity`] can prove from `store`.
pub fn check_version_evidence(
    store: &SnapshotStore,
    configured_version: Option<&str>,
) -> VersionEvidence {
    match (detect_release_identity(store), configured_version) {
        (ReleaseIdentity::InsufficientEvidence(reason), cfg) => {
            VersionEvidence::InsufficientEvidence {
                configured: cfg.map(str::to_owned),
                reason,
            }
        }
        (ReleaseIdentity::Identified(_), None) => VersionEvidence::InsufficientEvidence {
            configured: None,
            reason: "no FHIR_AXUM_SNOMED_VERSION configured",
        },
        (ReleaseIdentity::Identified(detected), Some(cfg)) if cfg == detected.version_uri => {
            VersionEvidence::Match(detected)
        }
        (ReleaseIdentity::Identified(detected), Some(cfg)) => VersionEvidence::Contradiction {
            configured: cfg.to_owned(),
            detected,
        },
    }
}

static TERMINOLOGY: OnceLock<Terminology> = OnceLock::new();

/// The loaded release, or `None` when none was configured.
pub fn get() -> Option<&'static Terminology> {
    TERMINOLOGY.get()
}

/// Make `terminology` the process's release. A second call is an error:
/// the release is immutable for the process lifetime.
pub fn install(terminology: Terminology) -> Result<(), String> {
    TERMINOLOGY
        .set(terminology)
        .map_err(|_| "a SNOMED CT release is already loaded".to_string())
}

/// Load `dir` as an RF2 Snapshot. Loading no concepts is an error: a
/// terminology server answering "unknown code" to everything looks like a
/// working one (`SV2.20`).
pub fn load(
    dir: &Path,
    version: Option<String>,
    language_refset: Option<SctId>,
) -> Result<Terminology, String> {
    let mut builder = SnapshotStoreBuilder::new();
    let report = builder
        .load_release_dir(dir, ReleaseType::Snapshot)
        .map_err(|e| format!("loading {ENV_RF2}: {e}"))?;
    for (path, reason) in &report.skipped {
        tracing::debug!(path = %path.display(), reason, "SNOMED CT file skipped");
    }
    let store = builder.build();
    if store.concept_count() == 0 {
        return Err(format!(
            "{ENV_RF2} loaded no concepts ({} file(s) read, {} skipped); \
             is it an extracted RF2 Snapshot?",
            report.loaded.len(),
            report.skipped.len()
        ));
    }
    Ok(Terminology {
        store,
        version,
        language_refset,
    })
}

/// Validated SNOMED CT environment settings.
pub struct EnvConfig {
    pub dir: std::path::PathBuf,
    pub version: Option<String>,
    pub language_refset: Option<SctId>,
}

/// Validate the SNOMED CT environment settings without loading the RF2 files.
///
/// # Errors
///
/// Any malformed setting, a version/refset set without `FHIR_AXUM_SNOMED_RF2`,
/// or an RF2 path that is not an existing directory.
pub fn validate_env() -> Result<Option<EnvConfig>, String> {
    let version = crate::config::env_opt(ENV_VERSION)?
        .map(|v| parse_version(&v))
        .transpose()?;
    let language_refset = crate::config::env_opt(ENV_LANGUAGE_REFSET)?
        .map(|v| parse_refset(&v))
        .transpose()?;
    let Some(dir) = crate::config::env_opt(ENV_RF2)? else {
        if version.is_some() || language_refset.is_some() {
            return Err(format!(
                "{ENV_VERSION}/{ENV_LANGUAGE_REFSET} are set but {ENV_RF2} is not"
            ));
        }
        return Ok(None);
    };
    let path = std::path::PathBuf::from(&dir);
    if dir.trim().is_empty() || !path.is_dir() {
        return Err(format!(
            "{ENV_RF2} must be an existing directory, got {dir:?}"
        ));
    }
    Ok(Some(EnvConfig {
        dir: path,
        version,
        language_refset,
    }))
}

/// Read the three settings and, when `FHIR_AXUM_SNOMED_RF2` is set, load
/// and install the release. `Ok(None)` when it is unset; every malformed
/// setting is an error naming it (RCA-IN-4), never a default.
pub fn init_from_env() -> Result<Option<usize>, String> {
    let Some(cfg) = validate_env()? else {
        return Ok(None);
    };
    let terminology = load(&cfg.dir, cfg.version, cfg.language_refset)?;
    let concepts = terminology.store.concept_count();
    install(terminology)?;
    Ok(Some(concepts))
}

/// `http://snomed.info/sct/[edition SCTID]/version/[YYYYMMDD]`
/// (snomed-rust `spec/11-fhir.md`, "System and version URIs").
fn parse_version(raw: &str) -> Result<String, String> {
    let malformed = || {
        format!(
            "{ENV_VERSION} must be http://snomed.info/sct/[edition]/version/[YYYYMMDD], got {raw:?}"
        )
    };
    let rest = raw
        .strip_prefix("http://snomed.info/sct/")
        .ok_or_else(malformed)?;
    let (edition, date) = rest.split_once("/version/").ok_or_else(malformed)?;
    if concept_id(edition).is_none() {
        return Err(format!(
            "{ENV_VERSION} edition must be a concept SCTID, got {edition:?}"
        ));
    }
    if date.len() != 8
        || !date.bytes().all(|b| b.is_ascii_digit())
        || Date::strptime("%Y%m%d", date).is_err()
    {
        return Err(format!(
            "{ENV_VERSION} release date must be a valid YYYYMMDD date, got {date:?}"
        ));
    }
    Ok(raw.to_string())
}

fn parse_refset(raw: &str) -> Result<SctId, String> {
    concept_id(raw.trim())
        .ok_or_else(|| format!("{ENV_LANGUAGE_REFSET} must be a concept SCTID, got {raw:?}"))
}

fn concept_id(raw: &str) -> Option<SctId> {
    SctId::parse(raw)
        .ok()
        .filter(|id| id.component_type() == Some(ComponentType::Concept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_must_be_a_snomed_version_uri() {
        let good = "http://snomed.info/sct/900000000000207008/version/20240101";
        assert_eq!(parse_version(good), Ok(good.to_string()));
        for bad in [
            "",
            "20240101",
            "http://snomed.info/sct",
            "http://snomed.info/sct/900000000000207008",
            "http://snomed.info/sct/900000000000207008/version/2024",
            "http://snomed.info/sct/900000000000207008/version/2024010x",
            "http://snomed.info/sct/123/version/20240101",
            "https://snomed.info/sct/900000000000207008/version/20240101",
        ] {
            let err = parse_version(bad).expect_err(bad);
            assert!(err.starts_with(ENV_VERSION), "{err}");
        }
    }

    #[test]
    fn a_release_date_must_be_a_calendar_date() {
        for date in ["20000229", "20240229", "20240430"] {
            let uri = format!("http://snomed.info/sct/900000000000207008/version/{date}");
            assert_eq!(parse_version(&uri).as_deref(), Ok(uri.as_str()));
        }
        for date in [
            "19000229", "20230229", "20240431", "20240001", "20240100", "20241301",
        ] {
            let uri = format!("http://snomed.info/sct/900000000000207008/version/{date}");
            assert!(parse_version(&uri).expect_err(date).contains(ENV_VERSION));
        }
    }

    #[test]
    fn edition_and_language_refset_require_concept_ids() {
        let extension = SctId::compose(1001, ComponentType::Concept, Some(1000123)).unwrap();
        let uri = format!("http://snomed.info/sct/{extension}/version/20240101");
        assert_eq!(parse_version(&uri).as_deref(), Ok(uri.as_str()));
        assert_eq!(parse_refset(&extension.to_string()), Ok(extension));

        for kind in [ComponentType::Description, ComponentType::Relationship] {
            let id = SctId::compose(1001, kind, None).unwrap().to_string();
            let uri = format!("http://snomed.info/sct/{id}/version/20240101");
            assert!(parse_version(&uri).expect_err(&id).contains(ENV_VERSION));
            assert!(parse_refset(&id)
                .expect_err(&id)
                .contains(ENV_LANGUAGE_REFSET));
        }
    }

    #[test]
    fn a_language_refset_must_be_an_sctid() {
        assert_eq!(
            parse_refset("900000000000509007").map(|id| id.to_string()),
            Ok("900000000000509007".to_string())
        );
        for bad in ["", "en-US", "123"] {
            assert!(parse_refset(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_empty_directory_is_refused_not_served() {
        let dir = std::env::temp_dir().join(format!("fhir-axum-empty-rf2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        // Include an unrelated file so the skipped-file debug log loop executes.
        std::fs::write(dir.join("README.txt"), "not rf2").expect("write");
        let err = load(&dir, None, None)
            .err()
            .expect("no concepts is an error");
        assert!(err.contains("loaded no concepts"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);

        // Nonexistent path returns load error.
        let missing =
            std::env::temp_dir().join(format!("fhir-axum-missing-rf2-{}", std::process::id()));
        assert!(load(&missing, None, None).is_err());

        // Unconfigured env returns Ok(None); malformed version/refset env fails loudly.
        std::env::remove_var(ENV_RF2);
        std::env::remove_var(ENV_VERSION);
        std::env::remove_var(ENV_LANGUAGE_REFSET);
        assert_eq!(init_from_env(), Ok(None));
        std::env::set_var(ENV_VERSION, "not-a-version");
        assert!(init_from_env().is_err());
        std::env::remove_var(ENV_VERSION);
        std::env::set_var(ENV_LANGUAGE_REFSET, "not-an-sctid");
        assert!(init_from_env().is_err());
        std::env::remove_var(ENV_LANGUAGE_REFSET);
    }
}
