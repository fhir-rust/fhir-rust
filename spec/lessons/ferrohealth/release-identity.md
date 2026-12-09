# SNOMED CT® release identity at the `snomed-fhir` boundary

**Date:** 2026-12-09
**Scope:** [spec/lessons/ferrohealth/tasks.md](tasks.md#release-identity-and-independent-comparison) Task 4 (`SV2.20`, [boot loader](../../../fhir-axum/src/terminology.rs)).

## What metadata exists at the `snomed` (`0.56.1`) boundary

`fhir-axum`'s `terminology::load` wraps `snomed::store::SnapshotStoreBuilder::load_release_dir(..., ReleaseType::Snapshot)`. After `load_release_dir` completes, `SnapshotStore` retains three distinct kinds of release metadata:

1. **Module Dependency reference set (`900000000000534007`, `der2_ssRefset_ModuleDependencySnapshot_*.txt`).**
   Loaded into `SnapshotStore::module_dependency_members(MODULE_DEPENDENCY_REFSET, target)` (keyed by target `referencedComponentId`, while `SnapshotStore::refset_members(MODULE_DEPENDENCY_REFSET)` enumerates every active target module). Each active row provides `core.module_id` (source module), `core.referenced_component_id` (target module depended upon), and `source_effective_time` / `target_effective_time` (`YYYYMMDD`).
   - In an **International Snapshot**, `900000000000207008` (`CORE_MODULE`) depends on `900000000000012004` (`MODEL_COMPONENT_MODULE`) with a single unreferenced top `source` module and one `sourceEffectiveTime`.
   - In a **national or local extension Snapshot**, the extension's edition module depends on `CORE_MODULE` and `MODEL_COMPONENT_MODULE`. Taking unreferenced source modules (`sources \ depended_on`) isolates the extension module and its `sourceEffectiveTime` even though `CORE_MODULE` rows are also present in the same snapshot.
2. **Component `module_id` and `effective_time` (`Concept`, `Description`, `Relationship`).**
   Not reliable for identifying an edition release URI: an individual component's `effectiveTime` records when *that component* last changed, not when the edition Snapshot was published, and an extension Snapshot mixes core components with extension components.
3. **RF2 file names (`snomed::rf2::filename::ReleaseFileName` via `snomed::store::list_release_files`).**
   Carries `country_namespace` (for example `INT` or `US1000124`) and `version_date`, **not** the edition module concept SCTID required by `http://snomed.info/sct/[edition]/version/[YYYYMMDD]`, and partial handwritten test fixtures need not follow one uniform namespace.

## Match, contradiction, and insufficient evidence

`terminology::load` currently validates only `FHIR_AXUM_SNOMED_VERSION` URI syntax (`parse_version`), `FHIR_AXUM_SNOMED_LANGUAGE_REFSET` SCTID syntax, and `store.concept_count() > 0`. Without additional inspection, pairing Release A's syntactically valid `FHIR_AXUM_SNOMED_VERSION` URI with Release B's RF2 directory succeeds silently.

`fhir_axum::terminology::detect_release_identity` and `check_version_evidence` inspect active `ModuleDependency` rows inside `SnapshotStore` and cleanly separate the three outcomes:

| Outcome | Condition observed in `SnapshotStore` | Example reproducible fixture |
| --- | --- | --- |
| `Match` | Single unreferenced top module in `ModuleDependency`, one active `sourceEffectiveTime`, and derived `http://snomed.info/sct/{moduleId}/version/{YYYYMMDD}` equals `FHIR_AXUM_SNOMED_VERSION` | International `INT_20240101`; National extension `US1000124_20240901` |
| `Contradiction` | Single unreferenced top module with one active `sourceEffectiveTime`, whose derived URI differs from `FHIR_AXUM_SNOMED_VERSION` | Release A URI (`20240101`) paired with Release B (`20240701`) content; International URI paired with `US1000124` extension archive |
| `InsufficientEvidence` | No active `ModuleDependency` rows, cyclic dependency graph, multiple independent top modules, conflicting active `sourceEffectiveTime` values on the top module, or `FHIR_AXUM_SNOMED_VERSION` unset | Partial handwritten RF2 fixture without `ModuleDependency`; multi-root bundle; cyclic or inconsistent metadata; unversioned configuration (`None`) |

Reproduce all three outcomes offline with:

```sh
cargo test --manifest-path fhir-axum/Cargo.toml --locked --test terminology_identity
```

## Decision and proposed `SV2.20` startup policy

Per the [FerroTERM plan](plan.md#3-establish-input-identity-before-comparing-answers), runtime `SV2.20` startup behavior is **not** changed unilaterally prior to an explicit `SV2.20` amendment. When `SV2.20` is updated to consume `check_version_evidence`, the evidence supports:

1. **`VersionEvidence::Match`:** Boot succeeds and advertises the configured `FHIR_AXUM_SNOMED_VERSION`.
2. **`VersionEvidence::Contradiction`:** Refuse startup naming `FHIR_AXUM_SNOMED_VERSION` and the conflicting edition URI proved by `ModuleDependency`, preventing Release A's label from serving Release B's content or participating in a misleading HL7® FHIR® differential comparison.
3. **`VersionEvidence::InsufficientEvidence` (configured URI + partial fixture or multi-root bundle):** Boot succeeds on operator attestation (log a structured warning), preserving partial handwritten Snapshot fixtures that omit `ModuleDependency` and multi-module bundles with multiple top roots.
4. **Unversioned configuration (`FHIR_AXUM_SNOMED_VERSION` unset):** Preserve the existing `SV2.20` rule unchanged (`version: None`, versioned requests return `404 not-found`); never silently auto-promote a detected `ModuleDependency` URI as `FHIR_AXUM_SNOMED_VERSION`, because unversioned startup is an explicit operator choice and could silently mask a partial or unintended snapshot identity.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
