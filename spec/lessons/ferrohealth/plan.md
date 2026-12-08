# Plan for applying the FerroTERM lessons

**Start with the support guide and the tests for operations already served.** Those changes fit the current `fhir-axum` contract and can ship independently of upstream software, a licensed edition or a database-port release. The [assessment](index.md) explains the findings and the [task list](tasks.md) defines completion.

## 1. Correct the guide, then make the correction testable

The documentation owner can fix the Operations table immediately from `SV2.20`, the route declarations and their request tests. Keep the RF2 condition next to each support claim so an operator can interpret a default server's empty terminology declaration. For the follow-up CI check, use the existing CapabilityStatement builder as the source of declared operations, with the current route tests providing independent evidence. This gives the root conformance-documentation work a small first deliverable. [Feature guide](../../../doc/fhir-feature-support.md#operations) · [Metadata builder](../../../fhir-axum/src/controllers/fhir.rs) · [Request tests](../../../fhir-axum/tests/requests/terminology.rs)

## 2. Close the release-specific test gap

The HTTP maintainer can extend the current request suite using isolated mounts. Its shared test store installs only R5 and uses process-global state. A dedicated test binary or one fixture that installs all three schemas will preserve the existing test for an unmounted release. Run the same semantic cases through each actual route, with explicit expectations for fields that differ by release. Typed resource round trips check JSON shape. Assertions on named `Parameters` entries check operation semantics that a generic `Parameters` model will accept on any release. [Current store fixture](../../../fhir-axum/tests/requests/fhir.rs) · [Operation responses](../../../fhir-axum/src/controllers/terminology.rs)

Record the release, operation, case name and result in the test output. If using cases from the HL7® terminology suite later, pin its revision and screen each case for method, operation, parameters and content requirements. A GET adaptation of a POST case should be labelled as a local test. Keep R3 coverage local. The upstream general-mode pass lists cover R4, R4B and R5, and a whole-suite percentage would obscure this project's narrower contract. [Upstream conformance inventory](https://github.com/FerroHEALTH/FerroTERM/blob/396eb77ca3317917210a8b916db68ffb1565c765/conformance/tx-ecosystem/README.md)

## 3. Establish input identity before comparing answers

Investigate release identification in the SNOMED loader, with configuration and HTTP error policy owned by `fhir-axum`. First document what the loader can determine when module metadata is partial or ambiguous. If the available evidence only supports operator attestation, document that limitation and preserve the existing unversioned path. If it supports detecting a contradiction, amend `SV2.20` before implementing any new startup refusal. [Boot settings](../../../fhir-axum/src/terminology.rs) · [Endpoint contract](../../../fhir-axum/spec/02-endpoints.md#terminology-operations)

The comparison pilot can proceed once the reviewer can establish both installations used the same archive, edition, date and display-language settings. Use the common R4 route and record the revisions, fixture identity, case counts and scope differences. Try the synthetic fixture first. If a fuller edition is needed, run it in an environment with access to that edition and publish only case identifiers, counts and dispositions. Resolve disagreements against the relevant operation definition and local contract before proposing a code change. Keep this an on-demand experiment until someone can reproduce it from the recorded inputs. [FerroTERM comparison report](https://github.com/FerroHEALTH/FerroTERM/blob/396eb77ca3317917210a8b916db68ffb1565c765/conformance/differential/runs/2026-12-07-snowstorm-lite-int-20261101.md)

## 4. Decide on optimization from a local measurement

The expansion experiment can run independently once the synthetic hierarchy has known membership and paging results. Compare the same small page across increasing input sizes. If cost grows materially, time the underlying expansion call and HTTP serialization separately to identify who owns the work. Introduce a regression threshold only after repeated runs establish normal variance. Defer a persistent index, additional terminology services and a broader operation surface until a measured cost or a specific consumer justifies them. [Local expansion path](../../../fhir-axum/src/controllers/terminology.rs) · [Upstream workload](https://github.com/FerroHEALTH/FerroTERM/blob/396eb77ca3317917210a8b916db68ffb1565c765/perf/server/plan.toml)

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
