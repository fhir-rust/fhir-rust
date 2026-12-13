# 9. Validation

- **V9.1** Structural validation (element existence, cardinality, primitive
  lexical rules, choice exclusivity, required bindings) always runs — it is
  inherent to shredding against the map.
- **V9.2** **[service]** A strict mode additionally deserializes through the
  typed [`fhir`](https://crates.io/crates/fhir) crate model for the resource's
  version and rejects on any mismatch. In this monorepo the mode is a library
  option; the header and configuration flag this requirement historically named
  belong to a service that does not exist here (`C0.17`).
- **V9.3** **[service]** Validation failure at a service interface returns 422
  with an OperationOutcome listing each issue with a FHIRPath-style location. At
  the library interface the equivalent obligation is that the error names the
  failing path (`R4.3`), not merely the resource.
- **V9.4** Terminology validation is **out of scope** (`S1`). A `required`
  binding is enforced as the literal set of codes the generator extracted
  (`M3.7`); no code system is expanded, no subsumption is computed, and no
  `$validate-code` is performed. A deployment that needs those must place a
  terminology service in front. Stating this is the requirement: an unstated gap
  in validation reads, to an auditor, as a validation claim.
- **V9.4a** The binding check of `V9.4` applies on write only. A resource
  already stored is not re-checked: reads, searches, exports and deletes do not
  shred, and `upgrade` re-shreds a stored resource without the write-only
  checks (this one and the id syntax of `db:R4.6`), so a store written before
  the check existed keeps every row it holds (`db:R4.6a`). *Added 2026-12-13,
  owner decision on **F-172**.*
- **V9.4b** What the check covers, so that its edges are stated rather than
  implied. It checks an element of type `code`, `Coding` or
  `CodeableConcept` bound `required` to a value set the release's own
  ValueSet and CodeSystem resources enumerate completely. A `code` must be in
  the set. A `Coding` with a `code` must have it in the set under its
  `system` (under any of the set's systems when it names none). A
  `CodeableConcept` with codings must have at least one in the set; one with
  text only is accepted. It does not check a value set the release cannot
  enumerate: one drawing on an external grammar (BCP-47 language tags, MIME
  types, ISO 4217 currencies, UCUM), on a filter, or, in R5, on a code system
  published by terminology.hl7.org rather than in the R5 package
  (`Condition.clinicalStatus` among them). Nor does it check anything the
  shredder stores as JSON rather than walks: a contained resource, an inline
  resource such as `Bundle.entry.resource`, or a subtree past the recursion
  cut. These are **F-176**. *Added 2026-12-13.*

---

Part of the [fhir-databases specification](index.md).
