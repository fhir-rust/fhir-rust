# 9. Validation

- **V9.1** Structural validation (element existence, cardinality, primitive
  lexical rules, choice exclusivity, required bindings) always runs — it is
  inherent to shredding against the map. *Primitive lexical rules* are the ones
  `V9.1a` lists.
- **V9.1a** A written value MUST be in the lexical space of its FHIR® primitive
  type, for these types: `boolean`, `integer`, `positiveInt`, `unsignedInt`,
  `integer64`, `decimal`, `date`, `dateTime`, `instant`, `time`, `uri`, `url`,
  `canonical`, `oid`, `uuid`, `code`, `id` and `base64Binary`. A refusal names
  the path (`R4.3`) and never the value (`A7.11`).

  The rules for `positiveInt`, `unsignedInt`, `time`, `instant`, `uri`, `url`,
  `canonical`, `oid`, `uuid`, `code`, `id` and `base64Binary`, and the
  canonical spelling of `integer64`, apply **on write only**, as `V9.4a` and
  `db:R4.6a` do: reads, searches, exports and deletes do not shred, and
  `upgrade` re-shreds a stored resource without them, so a store written before
  they existed keeps every row it holds. The generator records the rule on the
  element in the map; a map stored before this requirement has none and
  enforces none. Extension values (`url`, primitive `value[x]`, and nested
  extensions) and `contained` resources are also checked on write only. A
  `contained` resource whose type the installed map does not hold MUST be
  checked against the release's bundled map, and MUST NOT be refused because
  that type is not installed (*2026-12-31*, **F-242**). A `contained` resource
  that contains another, and a nested `extension` that is not an array of
  objects each with a `url`, MUST be refused on write: nothing checks what is
  inside them (*2026-12-31*, **F-270**). *Added
  2026-12-22 (**F-190**); extended to `instant`, extensions, and contained
  resources 2026-12-30 (`0.9.0`).*
- **V9.1b** Where the releases' published regexes differ, a value is accepted if
  any supported release accepts it, so that no release refuses what its own
  specification allows:

  | Type | Accepted | Differences between releases |
  | --- | --- | --- |
  | `positiveInt`, `unsignedInt` | no sign, no leading zero, 32 bits | none |
  | `time` | `hh:mm:ss`, optional fraction | `:60` from R4; R5 allows at most 9 fraction digits |
  | `instant` | `YYYY-MM-DDThh:mm:ss(.digits)?(Z\|±hh:mm)` (offset ≤ 14:00) | none |
  | `uri`, `url`, `canonical` | no whitespace | R3 publishes no regex |
  | `oid` | `urn:oid:`, dotted arcs, no leading zero | from R4 the first arc is 0 to 2 and a second is needed |
  | `uuid` | `urn:uuid:`, lowercase | none |
  | `code` | not empty; single whitespace, inside only | R5 allows only a space |
  | `id` | 1 to 64 of `[A-Za-z0-9-.]` | none |
  | `base64Binary` | groups of four, padding last; whitespace ignored | R3 publishes no regex; R5 allows no whitespace |

  `integer64` is narrower than its regex: `+5` is valid R5, but the column
  returns `5`, so a spelling it would change is refused rather than altered
  (`db:R4.2`, **F-211**).
- **V9.1c** What is not checked: `string`, `markdown` and `xhtml` content
  (length, emptiness, control characters, markup); complex `value[x]` inside an
  extension beyond nested `extension` arrays; and anything the shredder stores
  as JSON rather than walks: an inline resource (such as `Bundle.entry.resource`)
  and a subtree past the recursion cut. The strict mode of `V9.2` covers more.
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
  (`Condition.clinicalStatus` among them). A resource in `contained` is checked
  as a resource of its type (`V9.1a`). Nor does the check cover anything else
  the shredder stores as JSON rather than walks: an inline resource such as
  `Bundle.entry.resource`, or a subtree past the recursion cut. These are
  **F-176**. A resource contained in a contained one is refused (`V9.1a`). *Added 2026-12-13;
  `contained` resources checked since `0.9.0`.*

---

Part of the [fhir-databases specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
