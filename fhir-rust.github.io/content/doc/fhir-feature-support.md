# FHIR® feature support

Non-normative. This page answers one question: **which parts of FHIR does this
repository serve today, and which does it refuse?** It is derived by hand from
two sources, and where it disagrees with either, the source is right and this
page is the defect:

- the HTTP surface's requirements, [`fhir-axum/spec/02-endpoints.md`](../fhir-axum/spec/02-endpoints.md)
  (`SV2.x`), and
- the database ports' [conformance matrix](../spec/databases/conformance-matrix.md)
  and [search section](../spec/databases/06-search.md) (`P6.x`).

Compiled 2026-11-17 (updated 2026-12-29). This page summarizes the
specifications and identifies the tests and map counts behind the search
inventory. See [What this page is not](#what-this-page-is-not).
For a running server the authoritative, machine-readable answer is
`GET /{version}/metadata`, which `SV2.8`–`SV2.10` require to declare every
interaction the router serves and no others, and a test
(`metadata_declares_every_interaction_the_router_serves`) holds it to that.

Legend: `•` supported · `~` supported with a stated limit · `—` not supported
(refused, with the reason where one is recorded) · `?` specified but not
verified per feature.

## FHIR versions

| Release | Model (`fhir/`) | Schema in each port | Served by `fhir-axum` |
| --- | :-: | :-: | :-: |
| R3 (`r3`) | • | • (`S1.1`) | • |
| R4 (`r4`) | • | • (`S1.1`) | • |
| R5 (`r5`) | • | • (`S1.1`) | • |

`fhir-axum` mounts the versions the process was configured with and answers a
request for an unmounted version by saying which are mounted (`SV2.2`). It
serves one backend per process: `fhir-sqlite` (default) or any of the other five
ports (`SV1.10`, `fhir-axum/spec/01-scope-and-conformance.md`).

## RESTful interactions (`fhir-axum`, route table `SV2.1`)

| Interaction | Status | Notes |
| --- | :-: | --- |
| `read` | • | `404` never existed, `410` deleted — kept distinct (`SV2.4`) |
| `vread` | • | `/{rtype}/{id}/_history/{vid}` |
| `create` | • | `201` with `Location` and `ETag` |
| `update` (`PUT`) | • | weak ETag `If-Match` honoured; unparseable header is an error (`SV2.5`) |
| `delete` | • | `204`; idempotent without `If-Match`; weak ETag `If-Match` checked inside delete transaction (`412` on mismatch, `SV2.5a`); `If-Match` refused on conditional delete (`SV2.5b`) |
| `history-instance` | • | `_since` and `_count` only; other parameters refused (`SV2.17a`) |
| `history-type`, `history-system` | ~ | newest first, deletions included, `_since` and `_count` only; **no continuation link**; other parameters refused (`SV2.17`) |
| `search-type` | ~ | see [Search](#search) |
| `search-system` | — | not served; listed as low priority in `tasks.md` |
| `conditional create` | • | `If-None-Exist`; `201`/`200`/`412` (`SV2.14`) |
| `conditional delete` | • | `204`/`412`; criteria-less or empty criteria refused `400` (`SV2.19`, `H5.4d`) |
| `conditional read` (`If-None-Match` → `304`) | ~ | `If-None-Match` on `GET`/`HEAD` answers `304 Not Modified` and still records disclosure (`SV2.22`); `If-Modified-Since` is not served |
| `conditional update` | — | not in `SV2` |
| `patch` | — | no `PATCH` route (`SV2.1`) |
| `batch` Bundle | — | `501`, named "unbuilt" (`SV2.18`) |
| `transaction` Bundle | — | `501`; atomicity by compensation was rejected on purpose; Bundle entry dispatch unbuilt (`SV2.18`) |
| `capabilities` (`/metadata`) | • | generated from the relational map (`SV2.8`) |

Errors are `OperationOutcome`s that never echo a submitted value (`SV2.6`,
`SV2.7`). `403` is not issued: the crate authenticates but does not authorize
(`SV2.4`, `SV1.4`). Concurrent requests on the clinical listener are bounded by
`FHIR_AXUM_MAX_IN_FLIGHT` (default 512), shedding excess traffic with `503`,
`Retry-After`, and an `OperationOutcome` before reaching storage (`SV4.2`).

## Model & Client (`fhir/`)

| Capability | Status | Notes |
| --- | :-: | --- |
| XML parsing (`xml` feature) | • | Enforces FHIR® namespace inheritance once declared at root, restricts XHTML narrative to `Narrative.div`, refuses unexpected/prefixed non-XHTML attributes, and resolves `xsi:*` by URI (`model:R6.16`, **F-158**) |
| REST client (`client` feature) | • | Sends `application/json+fhir` (DSTU2 `1.x`) or `application/fhir+json` (STU3+) for `Accept` and request body `Content-Type` (`model:R13.7b`) |

## Search

Search is specified in `P6.1`–`P6.9` and compiled by the shared generator, so
the *shape* is common to all six ports; the per-engine operation exists in all
six (`search`, `search_full` and `search_page` are `•` in the matrix).

| Feature | Status | Basis |
| --- | :-: | --- |
| token, string, date, number, quantity, reference, uri parameters | • specified | `P6.1` |
| composite and special parameters | — | `P6.1` permits deferral, "documented per parameter in generated docs" |
| string: case-, accent- and composition-insensitive prefix | • | `P6.2`, `P6.6`; `Ærø` is found by `aero` |
| `:exact`, `:contains` | • | `P6.2` |
| token, `:exact`, `uri`, reference matching is case- and accent-exact | • | `P6.2c`; MySQL and MariaDB fixed 2026-12-03 (**F-114**) |
| escaped `\,`, `\|`, `\$`, `\\` in values | • | `P6.2b`, `P6.2g` (**F-150**, fixed across all six ports) |
| `date` on partial-precision point values | • | `eq` uses full-span containment and sub-day queries against `DATE` columns compare against the start instant (`P6.2i`, **F-119**, **F-157**); `Period` `eq` remains overlap |
| date prefixes `eq ne lt gt ge le sa eb` | • specified | `P6.2`; unsupported prefixes (e.g. `ap`) return `StoreError::Unsupported` / `400` |
| token `system\|code` | • | `P6.2` |
| number and quantity equality | • | `5.0` matches values from 4.95 inclusive to 5.05 exclusive. `ne` uses the complement. Exponent notation retains exact comparison (**F-110**) |
| `_count` (default 50, max 1000), `_offset`, `_total` | • | `P6.3`, `SV2.12` |
| `_id`, `_lastUpdated` | • | `P6.3`; served on every resource and declared in `CapabilityStatement.rest[0].resource[i].searchParam` (`SV2.9`) |
| `_sort` | ~ | `P6.3`; library `search_page` `SortKey` on base-table columns; refused over HTTP by `fhir-axum` (`SV2.12a`, `SV2.13`) |
| `_include` / `_revinclude`, one hop | • | `SV2.16`; `:iterate` refused; relative references only; more than 1,000 included resources refused `400` |
| chained reference search | ~ | All six stores serve one hop with an explicit type, e.g. `Observation?subject:Patient.family=Smith`. An untyped chain or a second hop returns `400` |
| search modifiers | • / ~ | see [Search modifiers](#search-modifiers) below |
| `_elements`, `_summary` | — | not in `SV2`; proposed in `tasks.md` |
| `_has`, `_filter`, `_text`, `_content`, `_list` | — | not in `P6` |
| unsupported parameter | refused by name | `P6.5` requires `StoreError::Unsupported`, mapped to HTTP 400 by `SV2.13` |

Every search value is bound as a parameter (`P6.8`). The HTTP server refuses
expansion beyond the include limit with a `too-costly` OperationOutcome
(`P6.7`, `SV2.16`).

The bundled R4 and R5 maps restrict `Observation?patient=shared` to
`Patient/shared`. The R3 definition allows both Patient and Group. Use
`patient:Patient=shared` to restrict that search to Patient on R3.
`Observation?subject=shared` accepts both types on all three releases.

### Compiled search parameters

Each cell counts resource and parameter pairs with at least one compiled
target, out of all pairs of that kind in the bundled map. On 2027-01-01
the parameter names, kinds and compilation status agreed across PostgreSQL,
SQLite, MySQL, MariaDB, SQL Server and Oracle for each release. The
server adds `_id` and `_lastUpdated` separately (`SV2.9`). Run
`python3 scripts/check-map-sizes.py --deferred r5` from the repository
root to list the uncompiled pairs for R5. Use `r3` or `r4` for older releases.

<!-- search-coverage -->

| Kind | R3 | R4 | R5 |
| --- | ---: | ---: | ---: |
| Token | 518/522 | 668/668 | 810/814 |
| Reference | 464/466 | 515/517 | 592/595 |
| String | 172/172 | 199/199 | 212/214 |
| Date | 126/126 | 139/139 | 149/151 |
| URI | 46/46 | 55/55 | 61/63 |
| Quantity | 9/10 | 40/40 | 43/44 |
| Number | 7/8 | 6/6 | 4/4 |
| Composite | 0/12 | 0/72 | 0/84 |
| Special | — | 0/1 | 0/3 |
| **Total** | **1,342/1,362** | **1,622/1,697** | **1,871/1,972** |

<!-- /search-coverage -->

In R4, `InsurancePlan?name=ocean` matches a plan named `Océan Santé`
or a plan with that alias. A plan that matches more than once appears
only once. Use `name:exact` for the original spelling. Existing R4
databases need an `upgrade` to index aliases already on file.

In R5, `Appointment?requested-period=2030-03-20` matches an Appointment
if any requested period overlaps that day. A gap between periods does
not match. A missing start or end leaves that bound open. A resource
without a requested period does not match. The separate `Appointment.date`
expression uses `first()` and remains unsupported.

In R4 and R5, `Patient?deceased=true` (and R5 `Person?deceased` /
`Practitioner?deceased`) matches either `deceasedBoolean: true` or any
`deceasedDateTime`, while `deceased=false` matches `deceasedBoolean: false`
or an absent `deceased[x]` element (`TargetKind::BoolPresence`). The 12
remaining non-composite/special R5 pairs stay unsupported by design because
of upstream HL7® R5 definition gaps (`ImagingStudy.reason`, `Medication.form`,
`MedicationKnowledge.packaging-cost`, `MedicationKnowledge.packaging-cost-concept`
omit expressions; `Observation.value-canonical` and
`Observation.component-value-canonical` name a choice variant absent from
`Observation.value[x]`; `EvidenceVariable.topic` and `CareTeam.date` omit
the base resource path; `Appointment.date` uses unqualified `first()`),
inline bundle entry inspection (`Bundle.composition`, `Bundle.message`), or
extension-filtered paths (`QuestionnaireResponse.item-subject`, **F-240**).

The [shared R5 HTTP tests](../fhir-axum/tests/requests/backend_contract.rs)
exercise chains from both base and child tables. In R5 a valid chain to an
excluded type, such as `Observation?patient:Group.name=Smith`, matches
nothing. An unsupported modifier on that same chain returns `400`. R4
does not define a `name` search parameter on Group, so the first query
also returns `400` there.
The tests also check forward and reverse includes, type filters, duplicate
references, page boundaries and match totals (`SV2.16`).

### Search modifiers

Inventory from each port's search SQL builder (`search.rs` /
`*_search.rs`). Unsupported modifiers return `StoreError::Unsupported` (`400`
`OperationOutcome` with `not-supported` in `fhir-axum`, never silently dropped
to broaden the match set):

| Target kind / modifier | pg | sqlite | mysql | mariadb | mssql | oracle | Notes |
| --- | :-: | :-: | :-: | :-: | :-: | :-: | --- |
| `string`: default / `:text` | • | • | • | • | • | • | Case-, accent-, and composition-insensitive prefix (`P6.2`, `P6.6`) |
| `string:exact` | • | • | • | • | • | • | Case- and accent-exact equality (`P6.2c`) |
| `string:contains` | • | • | • | • | • | ~ | Uses folded/digest column where present; Oracle refuses bare `CLOB` without a folded column |
| `reference:<ResourceType>` | • | • | • | • | • | • | Restricts bare ids and checks `Type/id`; refused on URL or `#fragment` values |
| `uri:below` | • | • | • | • | • | • | Matches the URI itself and slash-delimited descendants. An empty value is refused |
| `token`, `date`, `number`, `quantity`, `_id`, `_lastUpdated` modifiers | — | — | — | — | — | — | No modifiers served; any modifier returns `Unsupported` / `400` |
| `:not`, `:missing`, `:above`, `:in`, `:not-in`, `:of-type`, `:identifier` | — | — | — | — | — | — | Explicitly refused (`Unsupported` / `400`), never ignored |

## Operations

| Operation | Status | Notes |
| --- | :-: | --- |
| `$export` (system, Bulk Data async) | ~ | `_type` only; `_since` and everything else refused by name; not one transaction-time snapshot; every fetch disclosure-logged (`SV2.15`) |
| `Patient/$export`, `Group/$export` | — | no compartment machinery |
| `$everything` | — | no compartment machinery |
| `$validate` | — | out of scope by decision (`SV1.4`) |
| Content negotiation | — | JSON only (`application/fhir+json`), as the CapabilityStatement declares. `Accept: application/fhir+xml` and `_format=xml` are answered with JSON and `200`, not `406`; a body of another `Content-Type` is read as JSON, not refused `415` (**F-174**) |
| Validation on write | ~ | Structure is checked: unknown elements, cardinality, primitive types and lexical rules, choice exclusivity (`V9.1`). Codes bound `required` are checked against the code lists the release enumerates since the 2026-12-13 releases, so `"gender":"banana"` is refused (**F-172**); earlier releases stored it. **Not checked:** bindings the release cannot enumerate, such as BCP-47 language tags and, in R5, `Condition.clinicalStatus` (**F-176**). The id syntax is checked since the 2026-12-12 releases (**F-173**); earlier releases accepted `PUT …/Patient/a%2Fb` |
| `CodeSystem/$lookup`, `CodeSystem/$subsumes`, `ValueSet/$expand` | ~ | Optional SNOMED CT® `GET` operations (`SV1.11`, `SV2.20`): absent (`404` `OperationOutcome`, omitted from `GET /{version}/metadata`) on a default deployment; served and declared on `CodeSystem` and `ValueSet` in `GET /{version}/metadata` when `FHIR_AXUM_SNOMED_RF2` loads an RF2 Snapshot. Neither configuration validates arbitrary coded resources on write (`V9.4` checks only literal required bindings) |
| `CodeSystem/$validate-code`, `ValueSet/$validate-code`, `ConceptMap/$translate` | — | Outside the current HTTP contract (`SV1.11`, `SV2.20`); `POST` `Parameters` bodies and non-SNOMED code systems are not served |
| Subscriptions | — | absent from the spec; needs a scope decision |

## Storage semantics beneath the API (database ports)

Lossless round-trip, versioning and history, the tamper-evident audit chain and
access log, and erasure are properties of the ports, not of FHIR's REST
contract. They are summarised here because they are what the FHIR interactions
above are served *with*; the per-port detail belongs to the matrix.

| Capability | pg | sqlite | mysql | mariadb | mssql | oracle |
| --- | :-: | :-: | :-: | :-: | :-: | :-: |
| `put` / `get` / `delete` / `history` / `vread` / `search` | • | • | • | • | • | • |
| `conditional_create`, `conditional_delete` (store) | • | • | • | • | • | • |
| `put_audited`, `delete_audited` | • | • | • | • | • | • |
| `history_page` (type / system) | • | • | • | • | • | • |
| `transact_audited` | • | • | • | • | • | • |
| `get_all`, `refs_of` (for `_include`) | • | • | • | • | • | • |
| `verify_audit`, `purge`, `log_access` | • | • | • | • | • | • |
| `export` store operation | — | — | — | — | — | — |

**Consequence:** the endpoints above are served over all six engines since
`fhir-axum` 0.6.0. Each networked engine passes one live test over HTTP
(`tests/live_backend.rs`); the full request suite runs on SQLite. Conformance level per
port (Reference / Store) is in the matrix and is not repeated here; it is a
claim about what has been verified, not about what the code contains (`C0.8`).

## What this page is not

- **Not a full test report.** The map counts measure compilation. The
  shared requests exercise selected parameters on R5. See the conformance
  matrix for the evidence behind each port's other claims.
- **Not a clinical or regulatory compliance statement.** Mapping to regulatory
  controls is [`13-compliance-mapping.md`](../spec/databases/13-compliance-mapping.md).
  Nothing here is endorsed by HL7®.
- **Checked against `/metadata` by test.** `GET /{version}/metadata` generates
  each resource's `searchParam` and `searchInclude` inventory directly from
  `RelMap` (`SV2.8`, `SV2.9`). This summary page remains hand-maintained prose,
  held to the generated `CapabilityStatement` by the `fhir-axum` integration
  test `metadata_and_feature_support_doc_agree` (`U11a`) alongside updating
  this page in the same commit as any change to `SV2`, `P6`, or the matrix.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
