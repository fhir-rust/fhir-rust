//! Every resource of every release, fully populated, checked against the
//! specification the model was generated from. See `spec_synth`.

use crate::common;
use crate::spec_synth::{CHECKS, Spec};

macro_rules! release_tests {
    (
        $module:ident,
        $feature:literal,
        $version:ident,
        // Where this release's `OperationOutcome.issue` carries the path.
        $path_key:literal,
        // The `Reference` members this release adds to the common ones.
        $reference_extras:tt,
        [$($name:ident),* $(,)?]
    ) => {
        #[cfg(feature = $feature)]
        mod $module {
            use std::collections::{BTreeMap, BTreeSet};

            use fhir::$module::resources::{self, Bundle, OperationOutcome, Patient, Resource};
            use fhir::$module::types;
            use fhir::$module::types::reference::{Any, Reference, ResourceType};
            use fhir::$module::validate::{Validate, ValidationIssue};
            use serde_json::{Value, json};

            use super::{CHECKS, Spec, common};

            fn spec() -> Spec {
                Spec::load(fhir::codegen::Version::$version)
            }

            fn parse(resource: &str, json: Value) -> Resource {
                serde_json::from_value(json)
                    .unwrap_or_else(|e| panic!("{resource} does not deserialize: {e}"))
            }

            #[test]
            fn every_resource_name_matches_the_specification() {
                let listed: &[(&str, Option<&str>)] = &[$((
                    stringify!($name),
                    <resources::$name as ResourceType>::resource_type_name(),
                )),*];
                for (name, reported) in listed {
                    assert_eq!(Some(*name), *reported);
                }
                let listed: BTreeSet<&str> = listed.iter().map(|(n, _)| *n).collect();
                let spec = spec();
                let defined: BTreeSet<&str> = spec.resources.iter().map(String::as_str).collect();
                assert_eq!(listed, defined);
                assert_eq!(<Any as ResourceType>::resource_type_name(), None);
            }

            #[test]
            fn maximal_instances_round_trip() {
                common::with_large_stack(|| {
                    let spec = spec();
                    let mut failures = Vec::new();
                    for resource in &spec.resources {
                        for round in 0..spec.rounds(resource) {
                            let original = spec.instance(resource, round, false).json;
                            let parsed = serde_json::from_value::<Resource>(original.clone());
                            let again = match parsed {
                                Ok(r) => serde_json::to_value(r).expect("serialize"),
                                Err(e) => {
                                    failures.push(format!("{resource} #{round}: {e}"));
                                    continue;
                                }
                            };
                            if again != original {
                                let mut diffs = Vec::new();
                                common::diff_json("", &original, &again, &mut diffs);
                                failures.push(format!("{resource} #{round}: {diffs:?}"));
                            }
                        }
                    }
                    assert!(
                        failures.is_empty(),
                        "{} instances changed:\n{}",
                        failures.len(),
                        failures.join("\n")
                    );
                });
            }

            #[test]
            fn contained_and_meta_are_reported_for_every_resource() {
                common::with_large_stack(|| {
                    let spec = spec();
                    for resource in &spec.resources {
                        let mut json = spec.instance(resource, 0, false).json;
                        let full = parse(resource, json.clone());
                        assert_eq!(
                            full.has_contained(),
                            spec.has_contained_element(resource),
                            "{resource}.has_contained with every element present"
                        );
                        let meta = serde_json::to_value(full.meta()).expect("meta");
                        assert_eq!(meta, json["meta"], "{resource}.meta");
                        assert!(!meta.is_null(), "{resource} has no meta in the instance");

                        let object = json.as_object_mut().expect("object");
                        object.remove("contained");
                        object.remove("meta");
                        let bare = parse(resource, json);
                        assert!(!bare.has_contained(), "{resource} without contained");
                        assert!(bare.meta().is_none(), "{resource} without meta");
                    }
                });
            }

            #[test]
            fn validate_reports_every_planted_primitive() {
                common::with_large_stack(|| {
                    let spec = spec();
                    let mut failures = Vec::new();
                    let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
                    for resource in &spec.resources {
                        for round in 0..spec.rounds(resource) {
                            let poisoned = spec.instance(resource, round, true);
                            let issues = parse(resource, poisoned.json).validate();
                            for (check, messages) in CHECKS {
                                let planted = poisoned.planted.get(check).copied().unwrap_or(0);
                                let found: Vec<&ValidationIssue> = issues
                                    .iter()
                                    .filter(|i| messages.iter().any(|m| i.message.starts_with(m)))
                                    .collect();
                                *totals.entry(check).or_default() += planted;
                                if found.len() != planted {
                                    failures.push(format!(
                                        "{resource} #{round} {check}: planted {planted}, reported {}",
                                        found.len()
                                    ));
                                }
                            }
                        }
                    }
                    assert!(failures.is_empty(), "{}", failures.join("\n"));
                    for check in ["code", "uri"] {
                        assert!(totals[check] > 100, "only {} {check} planted", totals[check]);
                    }
                });
            }

            #[test]
            fn issues_become_an_operation_outcome() {
                let clean: OperationOutcome = Vec::<ValidationIssue>::new().into();
                assert_eq!(
                    serde_json::to_value(clean).expect("json")["issue"],
                    json!([{
                        "severity": "information",
                        "code": "informational",
                        "diagnostics": "No issues detected."
                    }])
                );
                let bad: OperationOutcome =
                    vec![ValidationIssue::new("a.b", "broken")].into();
                assert_eq!(
                    serde_json::to_value(bad).expect("json")["issue"],
                    json!([{
                        "severity": "error",
                        "code": "invalid",
                        "diagnostics": "broken",
                        $path_key: ["a.b"]
                    }])
                );
            }

            #[test]
            fn primitive_formats_accept_the_good_and_reject_the_bad() {
                let s = str::to_string;
                assert!(types::Oid(s("urn:oid:1.2")).is_valid());
                assert!(!types::Oid(s("1.2")).is_valid());
                assert!(types::Uuid(s("urn:uuid:c757873d")).is_valid());
                assert!(!types::Uuid(s("c757873d")).is_valid());
                assert!(types::Uri(s("urn:x")).is_valid());
                assert!(!types::Uri(s(" urn:x")).is_valid());
                assert!(!types::Uri(s("")).is_valid());
                assert!(types::Id(s("a-1.b")).is_valid());
                assert!(!types::Id(s("a_1")).is_valid());
                assert!(types::PositiveInt(1).is_valid());
                assert!(!types::PositiveInt(0).is_valid());
                assert!(!types::PositiveInt(2_147_483_648).is_valid());
                assert!(types::UnsignedInt(0).is_valid());
                assert!(!types::UnsignedInt(2_147_483_648).is_valid());
            }

            #[test]
            fn references_resolve_by_full_url_or_type_and_id() {
                let bundle: Bundle = serde_json::from_value(json!({
                    "resourceType": "Bundle",
                    "type": "collection",
                    "entry": [
                        { "fullUrl": "urn:uuid:o1",
                          "resource": { "resourceType": "Organization", "id": "o1" } },
                        { "resource": { "resourceType": "Patient", "id": "p1" } },
                        { "fullUrl": "urn:uuid:bare" }
                    ]
                }))
                .expect("bundle");
                let to = |target: &str| -> Reference<Patient> {
                    serde_json::from_value(json!({ "reference": target })).expect("reference")
                };
                let resolved = |r: &Reference<Patient>| {
                    r.resolve(&bundle).map(|v| v["id"].clone())
                };
                assert_eq!(resolved(&to("Patient/p1")), Some(json!("p1")));
                assert_eq!(resolved(&to("Patient/absent")), None);
                assert_eq!(resolved(&to("urn:uuid:bare")), None);
                // The right URL but the wrong type is refused when typed...
                assert_eq!(resolved(&to("urn:uuid:o1")), None);
                // ...and accepted once the type is forgotten or changed.
                let any: Reference = to("urn:uuid:o1").into_any();
                assert_eq!(any.resolve(&bundle).map(|v| v["id"].clone()), Some(json!("o1")));
                let organization = to("Organization/o1").cast::<resources::Organization>();
                assert!(organization.resolve(&bundle).is_some());
                assert_eq!(Reference::<Patient>::default().resolve(&bundle), None);
            }

            #[test]
            fn batch_and_transaction_bundles_record_each_request() {
                let patient = Patient::default();
                for (builder, kind) in [
                    (Bundle::batch(), "batch"),
                    (Bundle::transaction(), "transaction"),
                ] {
                    let bundle = builder
                        .create(&patient, "Patient")
                        .update(&patient, "Patient/1")
                        .delete("Patient/2")
                        .build();
                    let json = serde_json::to_value(&bundle).expect("json");
                    assert_eq!(json["type"], kind);
                    let requests: Vec<&Value> = json["entry"]
                        .as_array()
                        .expect("entries")
                        .iter()
                        .map(|e| &e["request"])
                        .collect();
                    assert_eq!(
                        json!(requests),
                        json!([
                            { "method": "POST", "url": "Patient" },
                            { "method": "PUT", "url": "Patient/1" },
                            { "method": "DELETE", "url": "Patient/2" }
                        ])
                    );
                    assert_eq!(bundle.iter_resources().count(), 2);
                }
            }

            #[test]
            fn the_next_page_link_is_found_by_relation() {
                use fhir::release::Release;
                let page = |relation: &str| -> Bundle {
                    serde_json::from_value(json!({
                        "resourceType": "Bundle",
                        "type": "searchset",
                        "link": [
                            { "relation": "self", "url": "http://x/1" },
                            { "relation": relation, "url": "http://x/2" }
                        ]
                    }))
                    .expect("bundle")
                };
                let next = <fhir::$module::$version as Release>::next_link;
                assert_eq!(next(&page("next")).as_deref(), Some("http://x/2"));
                assert_eq!(page("next").next_link(), Some("http://x/2"));
                assert_eq!(next(&page("previous")), None);
                assert_eq!(page("previous").next_link(), None);
            }

            #[test]
            fn summary_pruning_follows_the_specification_flags() {
                let spec = spec();
                let original = spec.instance("Patient", 0, false).json;
                let patient: Patient =
                    serde_json::from_value(original.clone()).expect("patient");
                let summary =
                    fhir::$module::summary::to_summary_value(&patient, "Patient");
                let mut pruned = original;
                fhir::$module::summary::prune_to_summary(&mut pruned, "Patient");
                for view in [&summary, &pruned] {
                    for kept in ["id", "meta", "identifier", "name", "birthDate"] {
                        assert!(view.get(kept).is_some(), "{kept} was pruned");
                    }
                    for dropped in ["photo", "maritalStatus", "contact", "communication"] {
                        assert!(view.get(dropped).is_none(), "{dropped} was kept");
                    }
                }
            }

            #[test]
            fn casting_a_reference_keeps_its_wire_form() {
                let mut wire = json!({
                    "id": "r",
                    "extension": [{ "url": "http://example.org/e", "valueBoolean": true }],
                    "reference": "Patient/1",
                    "_reference": { "id": "a" },
                    "display": "d",
                    "_display": { "id": "c" }
                });
                let extras = json!($reference_extras);
                for (key, value) in extras.as_object().expect("object") {
                    wire[key] = value.clone();
                }
                let typed: Reference<Patient> =
                    serde_json::from_value(wire.clone()).expect("reference");
                let any = typed.into_any();
                assert_eq!(serde_json::to_value(&any).expect("json"), wire);
            }
        }
    };
}

release_tests!(
    r2,
    "r2",
    R2,
    "location",
    {},
    [
        Account,
        AllergyIntolerance,
        Appointment,
        AppointmentResponse,
        AuditEvent,
        Basic,
        Binary,
        BodySite,
        Bundle,
        CarePlan,
        Claim,
        ClaimResponse,
        ClinicalImpression,
        Communication,
        CommunicationRequest,
        Composition,
        ConceptMap,
        Condition,
        Conformance,
        Contract,
        Coverage,
        DataElement,
        DetectedIssue,
        Device,
        DeviceComponent,
        DeviceMetric,
        DeviceUseRequest,
        DeviceUseStatement,
        DiagnosticOrder,
        DiagnosticReport,
        DocumentManifest,
        DocumentReference,
        EligibilityRequest,
        EligibilityResponse,
        Encounter,
        EnrollmentRequest,
        EnrollmentResponse,
        EpisodeOfCare,
        ExplanationOfBenefit,
        FamilyMemberHistory,
        Flag,
        Goal,
        Group,
        HealthcareService,
        ImagingObjectSelection,
        ImagingStudy,
        Immunization,
        ImmunizationRecommendation,
        ImplementationGuide,
        List,
        Location,
        Media,
        Medication,
        MedicationAdministration,
        MedicationDispense,
        MedicationOrder,
        MedicationStatement,
        MessageHeader,
        NamingSystem,
        NutritionOrder,
        Observation,
        OperationDefinition,
        OperationOutcome,
        Order,
        OrderResponse,
        Organization,
        Parameters,
        Patient,
        PaymentNotice,
        PaymentReconciliation,
        Person,
        Practitioner,
        Procedure,
        ProcedureRequest,
        ProcessRequest,
        ProcessResponse,
        Provenance,
        Questionnaire,
        QuestionnaireResponse,
        ReferralRequest,
        RelatedPerson,
        RiskAssessment,
        Schedule,
        SearchParameter,
        Slot,
        Specimen,
        StructureDefinition,
        Subscription,
        Substance,
        SupplyDelivery,
        SupplyRequest,
        TestScript,
        ValueSet,
        VisionPrescription
    ]
);
release_tests!(
    r3,
    "r3",
    R3,
    "expression",
    { "identifier": { "value": "v" } },
    [Account, ActivityDefinition, AdverseEvent, AllergyIntolerance, Appointment, AppointmentResponse, AuditEvent, Basic, Binary, BodySite, Bundle, CapabilityStatement, CarePlan, CareTeam, ChargeItem, Claim, ClaimResponse, ClinicalImpression, CodeSystem, Communication, CommunicationRequest, CompartmentDefinition, Composition, ConceptMap, Condition, Consent, Contract, Coverage, DataElement, DetectedIssue, Device, DeviceComponent, DeviceMetric, DeviceRequest, DeviceUseStatement, DiagnosticReport, DocumentManifest, DocumentReference, EligibilityRequest, EligibilityResponse, Encounter, Endpoint, EnrollmentRequest, EnrollmentResponse, EpisodeOfCare, ExpansionProfile, ExplanationOfBenefit, FamilyMemberHistory, Flag, Goal, GraphDefinition, Group, GuidanceResponse, HealthcareService, ImagingManifest, ImagingStudy, Immunization, ImmunizationRecommendation, ImplementationGuide, Library, Linkage, List, Location, Measure, MeasureReport, Media, Medication, MedicationAdministration, MedicationDispense, MedicationRequest, MedicationStatement, MessageDefinition, MessageHeader, NamingSystem, NutritionOrder, Observation, OperationDefinition, OperationOutcome, Organization, Parameters, Patient, PaymentNotice, PaymentReconciliation, Person, PlanDefinition, Practitioner, PractitionerRole, Procedure, ProcedureRequest, ProcessRequest, ProcessResponse, Provenance, Questionnaire, QuestionnaireResponse, ReferralRequest, RelatedPerson, RequestGroup, ResearchStudy, ResearchSubject, RiskAssessment, Schedule, SearchParameter, Sequence, ServiceDefinition, Slot, Specimen, StructureDefinition, StructureMap, Subscription, Substance, SupplyDelivery, SupplyRequest, Task, TestReport, TestScript, ValueSet, VisionPrescription]
);
release_tests!(
    r4,
    "r4",
    R4,
    "expression",
    { "type": "Patient", "_type": { "id": "b" }, "identifier": { "value": "v" } },
    [Account, ActivityDefinition, AdverseEvent, AllergyIntolerance, Appointment, AppointmentResponse, AuditEvent, Basic, Binary, BiologicallyDerivedProduct, BodyStructure, Bundle, CapabilityStatement, CarePlan, CareTeam, CatalogEntry, ChargeItem, ChargeItemDefinition, Claim, ClaimResponse, ClinicalImpression, CodeSystem, Communication, CommunicationRequest, CompartmentDefinition, Composition, ConceptMap, Condition, Consent, Contract, Coverage, CoverageEligibilityRequest, CoverageEligibilityResponse, DetectedIssue, Device, DeviceDefinition, DeviceMetric, DeviceRequest, DeviceUseStatement, DiagnosticReport, DocumentManifest, DocumentReference, EffectEvidenceSynthesis, Encounter, Endpoint, EnrollmentRequest, EnrollmentResponse, EpisodeOfCare, EventDefinition, Evidence, EvidenceVariable, ExampleScenario, ExplanationOfBenefit, FamilyMemberHistory, Flag, Goal, GraphDefinition, Group, GuidanceResponse, HealthcareService, ImagingStudy, Immunization, ImmunizationEvaluation, ImmunizationRecommendation, ImplementationGuide, InsurancePlan, Invoice, Library, Linkage, List, Location, Measure, MeasureReport, Media, Medication, MedicationAdministration, MedicationDispense, MedicationKnowledge, MedicationRequest, MedicationStatement, MedicinalProduct, MedicinalProductAuthorization, MedicinalProductContraindication, MedicinalProductIndication, MedicinalProductIngredient, MedicinalProductInteraction, MedicinalProductManufactured, MedicinalProductPackaged, MedicinalProductPharmaceutical, MedicinalProductUndesirableEffect, MessageDefinition, MessageHeader, MolecularSequence, NamingSystem, NutritionOrder, Observation, ObservationDefinition, OperationDefinition, OperationOutcome, Organization, OrganizationAffiliation, Parameters, Patient, PaymentNotice, PaymentReconciliation, Person, PlanDefinition, Practitioner, PractitionerRole, Procedure, Provenance, Questionnaire, QuestionnaireResponse, RelatedPerson, RequestGroup, ResearchDefinition, ResearchElementDefinition, ResearchStudy, ResearchSubject, RiskAssessment, RiskEvidenceSynthesis, Schedule, SearchParameter, ServiceRequest, Slot, Specimen, SpecimenDefinition, StructureDefinition, StructureMap, Subscription, Substance, SubstanceNucleicAcid, SubstancePolymer, SubstanceProtein, SubstanceReferenceInformation, SubstanceSourceMaterial, SubstanceSpecification, SupplyDelivery, SupplyRequest, Task, TerminologyCapabilities, TestReport, TestScript, ValueSet, VerificationResult, VisionPrescription]
);
release_tests!(
    r4b,
    "r4b",
    R4B,
    "expression",
    { "type": "Patient", "_type": { "id": "b" }, "identifier": { "value": "v" } },
    [Account, ActivityDefinition, AdministrableProductDefinition, AdverseEvent, AllergyIntolerance, Appointment, AppointmentResponse, AuditEvent, Basic, Binary, BiologicallyDerivedProduct, BodyStructure, Bundle, CapabilityStatement, CarePlan, CareTeam, CatalogEntry, ChargeItem, ChargeItemDefinition, Citation, Claim, ClaimResponse, ClinicalImpression, ClinicalUseDefinition, CodeSystem, Communication, CommunicationRequest, CompartmentDefinition, Composition, ConceptMap, Condition, Consent, Contract, Coverage, CoverageEligibilityRequest, CoverageEligibilityResponse, DetectedIssue, Device, DeviceDefinition, DeviceMetric, DeviceRequest, DeviceUseStatement, DiagnosticReport, DocumentManifest, DocumentReference, Encounter, Endpoint, EnrollmentRequest, EnrollmentResponse, EpisodeOfCare, EventDefinition, Evidence, EvidenceReport, EvidenceVariable, ExampleScenario, ExplanationOfBenefit, FamilyMemberHistory, Flag, Goal, GraphDefinition, Group, GuidanceResponse, HealthcareService, ImagingStudy, Immunization, ImmunizationEvaluation, ImmunizationRecommendation, ImplementationGuide, Ingredient, InsurancePlan, Invoice, Library, Linkage, List, Location, ManufacturedItemDefinition, Measure, MeasureReport, Media, Medication, MedicationAdministration, MedicationDispense, MedicationKnowledge, MedicationRequest, MedicationStatement, MedicinalProductDefinition, MessageDefinition, MessageHeader, MolecularSequence, NamingSystem, NutritionOrder, NutritionProduct, Observation, ObservationDefinition, OperationDefinition, OperationOutcome, Organization, OrganizationAffiliation, PackagedProductDefinition, Parameters, Patient, PaymentNotice, PaymentReconciliation, Person, PlanDefinition, Practitioner, PractitionerRole, Procedure, Provenance, Questionnaire, QuestionnaireResponse, RegulatedAuthorization, RelatedPerson, RequestGroup, ResearchDefinition, ResearchElementDefinition, ResearchStudy, ResearchSubject, RiskAssessment, Schedule, SearchParameter, ServiceRequest, Slot, Specimen, SpecimenDefinition, StructureDefinition, StructureMap, Subscription, SubscriptionStatus, SubscriptionTopic, Substance, SubstanceDefinition, SupplyDelivery, SupplyRequest, Task, TerminologyCapabilities, TestReport, TestScript, ValueSet, VerificationResult, VisionPrescription]
);
release_tests!(
    r5,
    "r5",
    R5,
    "expression",
    { "type": "Patient", "_type": { "id": "b" }, "identifier": { "value": "v" } },
    [Account, ActivityDefinition, ActorDefinition, AdministrableProductDefinition, AdverseEvent, AllergyIntolerance, Appointment, AppointmentResponse, ArtifactAssessment, AuditEvent, Basic, Binary, BiologicallyDerivedProduct, BiologicallyDerivedProductDispense, BodyStructure, Bundle, CapabilityStatement, CarePlan, CareTeam, ChargeItem, ChargeItemDefinition, Citation, Claim, ClaimResponse, ClinicalImpression, ClinicalUseDefinition, CodeSystem, Communication, CommunicationRequest, CompartmentDefinition, Composition, ConceptMap, Condition, ConditionDefinition, Consent, Contract, Coverage, CoverageEligibilityRequest, CoverageEligibilityResponse, DetectedIssue, Device, DeviceAssociation, DeviceDefinition, DeviceDispense, DeviceMetric, DeviceRequest, DeviceUsage, DiagnosticReport, DocumentReference, Encounter, EncounterHistory, Endpoint, EnrollmentRequest, EnrollmentResponse, EpisodeOfCare, EventDefinition, Evidence, EvidenceReport, EvidenceVariable, ExampleScenario, ExplanationOfBenefit, FamilyMemberHistory, Flag, FormularyItem, GenomicStudy, Goal, GraphDefinition, Group, GuidanceResponse, HealthcareService, ImagingSelection, ImagingStudy, Immunization, ImmunizationEvaluation, ImmunizationRecommendation, ImplementationGuide, Ingredient, InsurancePlan, InventoryItem, InventoryReport, Invoice, Library, Linkage, List, Location, ManufacturedItemDefinition, Measure, MeasureReport, Medication, MedicationAdministration, MedicationDispense, MedicationKnowledge, MedicationRequest, MedicationStatement, MedicinalProductDefinition, MessageDefinition, MessageHeader, MolecularSequence, NamingSystem, NutritionIntake, NutritionOrder, NutritionProduct, Observation, ObservationDefinition, OperationDefinition, OperationOutcome, Organization, OrganizationAffiliation, PackagedProductDefinition, Parameters, Patient, PaymentNotice, PaymentReconciliation, Permission, Person, PlanDefinition, Practitioner, PractitionerRole, Procedure, Provenance, Questionnaire, QuestionnaireResponse, RegulatedAuthorization, RelatedPerson, RequestOrchestration, Requirements, ResearchStudy, ResearchSubject, RiskAssessment, Schedule, SearchParameter, ServiceRequest, Slot, Specimen, SpecimenDefinition, StructureDefinition, StructureMap, Subscription, SubscriptionStatus, SubscriptionTopic, Substance, SubstanceDefinition, SubstanceNucleicAcid, SubstancePolymer, SubstanceProtein, SubstanceReferenceInformation, SubstanceSourceMaterial, SupplyDelivery, SupplyRequest, Task, TerminologyCapabilities, TestPlan, TestReport, TestScript, Transport, ValueSet, VerificationResult, VisionPrescription]
);
release_tests!(
    r6,
    "r6",
    R6,
    "expression",
    { "type": "Patient", "_type": { "id": "b" }, "identifier": { "value": "v" } },
    [Account, ActivityDefinition, ActorDefinition, AdministrableProductDefinition, AdverseEvent, AllergyIntolerance, Appointment, AppointmentResponse, ArtifactAssessment, AuditEvent, Basic, Binary, BiologicallyDerivedProduct, BiologicallyDerivedProductDispense, BodyStructure, Bundle, CapabilityStatement, CarePlan, CareTeam, ChargeItem, ChargeItemDefinition, Citation, Claim, ClaimResponse, ClinicalAssessment, ClinicalUseDefinition, CodeSystem, Communication, CommunicationRequest, CompartmentDefinition, Composition, ConceptMap, Condition, ConditionDefinition, Consent, Contract, Coverage, CoverageEligibilityRequest, CoverageEligibilityResponse, DetectedIssue, Device, DeviceAlert, DeviceAssociation, DeviceDefinition, DeviceDispense, DeviceMetric, DeviceRequest, DeviceUsage, DiagnosticReport, DocumentReference, Encounter, EncounterHistory, Endpoint, EnrollmentRequest, EnrollmentResponse, EpisodeOfCare, EventDefinition, Evidence, EvidenceVariable, ExampleScenario, ExplanationOfBenefit, FamilyMemberHistory, Flag, FormularyItem, GenomicStudy, Goal, GraphDefinition, Group, GuidanceResponse, HealthcareService, ImagingSelection, ImagingStudy, Immunization, ImmunizationEvaluation, ImmunizationRecommendation, ImplementationGuide, Ingredient, InsurancePlan, InsuranceProduct, InventoryItem, InventoryReport, Invoice, Library, Linkage, List, Location, ManufacturedItemDefinition, Measure, MeasureReport, Medication, MedicationAdministration, MedicationDispense, MedicationKnowledge, MedicationRequest, MedicationStatement, MedicinalProductDefinition, MessageDefinition, MessageHeader, MolecularDefinition, MolecularSequence, NamingSystem, NutritionIntake, NutritionOrder, NutritionProduct, Observation, ObservationDefinition, OperationDefinition, OperationOutcome, Organization, OrganizationAffiliation, PackagedProductDefinition, Parameters, Patient, PaymentNotice, PaymentReconciliation, Permission, Person, PersonalRelationship, PlanDefinition, Practitioner, PractitionerRole, Procedure, Provenance, Questionnaire, QuestionnaireResponse, RegulatedAuthorization, RelatedPerson, RequestOrchestration, Requirements, ResearchStudy, ResearchSubject, RiskAssessment, Schedule, SearchParameter, ServiceRequest, Slot, Specimen, SpecimenDefinition, StructureDefinition, StructureMap, Subscription, SubscriptionStatus, SubscriptionTopic, Substance, SubstanceDefinition, SubstanceNucleicAcid, SubstancePolymer, SubstanceProtein, SubstanceReferenceInformation, SubstanceSourceMaterial, SupplyDelivery, SupplyRequest, Task, TerminologyCapabilities, TestPlan, TestReport, TestScript, Transport, ValueSet, VerificationResult, VisionPrescription]
);
