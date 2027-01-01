# 2. Endpoints

## Routes

- **SV2.1** The following routes MUST be served. `{version}` is a FHIR® version
  namespace (`r3`, `r4`, `r5`); `{rtype}` is a resource type name.

  | Route | Methods |
  | --- | --- |
  | `/{version}/metadata` | `GET` |
  | `/{version}/{rtype}` | `GET` (search), `POST` (create), `DELETE` (conditional delete, `SV2.19`) |
  | `/{version}/{rtype}/{id}` | `GET`, `PUT`, `DELETE` |
  | `/{version}/{rtype}/{id}/_history` | `GET` |
  | `/{version}/{rtype}/{id}/_history/{vid}` | `GET` (vread) |
  | `/{version}/$export` | `GET` (Bulk Data kick-off, `SV2.15`) |
  | `/{version}/$export-status/{job}` | `GET` (poll), `DELETE` (cancel) |
  | `/{version}/$export-file/{job}/{rtype}` | `GET` (NDJSON output) |
  | `/{version}/CodeSystem/$lookup` | `GET` (SNOMED CT®, `SV2.20`) |
  | `/{version}/CodeSystem/$subsumes` | `GET` (SNOMED CT, `SV2.20`) |
  | `/{version}/ValueSet/$expand` | `GET` (SNOMED CT, `SV2.20`) |

- **SV2.2** A request naming a version this process has not mounted MUST say
  **which versions are mounted**. "Not found" for an unmounted version is
  indistinguishable from a typo in the resource type, and the two have different
  fixes.

## Content type

- **SV2.3** Responses carrying FHIR content MUST use
  `application/fhir+json`. Plain `application/json` is wrong enough that
  conformance tooling rejects it.
- **SV2.3a** *(added 2026-12-16, closes **F-174**)* Content negotiation, media
  type enforcement, and `PUT` body identity MUST enforce strict FHIR® HTTP
  rules:
  - **`Accept` / `_format` (`406 Not Acceptable`):** FHIR endpoints serve
    `application/fhir+json`, `application/json+fhir`, `application/json`,
    `application/*`, and `*/*` (plus `_format` values `json`,
    `application/json`, `application/fhir+json`, `application/json+fhir`);
    `/$export-file/` serves `application/fhir+ndjson`, `application/x-ndjson`,
    `application/ndjson`, `application/*`, and `*/*` (plus `_format` values
    `ndjson`, `application/fhir+ndjson`, `application/x-ndjson`,
    `application/ndjson`). Unsupported `Accept` or `_format` values, repeated
    `_format`, or `q=0` exclusions MUST answer `406 Not Acceptable` with an
    `OperationOutcome` (without echoing client input, `SV2.7`). `_format`
    overrides `Accept` when present and is stripped before search/history/export/
    terminology parameter dispatch.
    The media type tested is the one the server sends: a `q=0` on it is an
    exclusion, whatever `*/*` allows. *Added 2026-12-23 (**F-200**).*
  - **`Content-Type` on `POST`/`PUT` (`415 Unsupported Media Type`):** `POST`
    and `PUT` requests MUST carry a `Content-Type` header whose media type is
    `application/fhir+json`, `application/json+fhir`, or `application/json`
    (with no charset or `charset=utf-8`); missing or unsupported `Content-Type`
    MUST answer `415 Unsupported Media Type` with an `OperationOutcome`.
  - **`PUT` body `id` (`400 Bad Request`):** `PUT /{version}/{rtype}/{id}`
    MUST carry a string `"id"` matching `{id}` in the URL. Omitting `"id"`
    or supplying a mismatched/non-string `"id"` MUST answer `400 Bad Request`
    with an `OperationOutcome` (`issue[0].expression = ["<Type>.id"]`).

- **SV2.3b** *(added 2026-12-31)* A `POST` or `PUT` body in which one object
  gives a key twice MUST be refused with `400`, code `structure`, and nothing
  stored: keeping either value would drop the other without a word. The key is
  not echoed (`SV2.7`).

## Status codes

- **SV2.4** These distinctions MUST each be preserved. They are the reason this
  crate exists as a translation layer rather than a thin proxy: the store draws
  every one of them, and losing one at the HTTP boundary discards information
  the store went to trouble to keep.

  | Code | Means | Must not be confused with |
  | --- | --- | --- |
  | `200` | read, search, history, vread succeeded | |
  | `201` | created, with the server-assigned id | `200` — a client cannot tell whether it created |
  | `204` | deleted | `200` with an empty body |
  | `400` | the request is malformed | `500` — this is the client's fault and is safe to describe |
  | `401` | no acceptable credential (`SV3`) | `403`, which this crate does not issue: it does not authorize |
  | `404` | never existed | `410` |
  | `410` | existed and was deleted | `404` — **the sharpest of these**. A client resolving a dangling reference needs to know the resource was deleted rather than mistyped, and a `404` invites a retry that will never succeed |
  | `412` | `If-Match` did not match the stored version, or `If-None-Exist` criteria matched more than one resource (`SV2.14`) | `409` |
  | `500` | this server's fault | `400` |
  | `503` | the store is unreachable, busy, or refusing connections; sent with `Retry-After` | `500` — one is retryable, the other is not |

- **SV2.4a** *(added 2026-12-23, **F-199**; amended 2026-12-26 for `axa`
  0.31)* A `504` (or `408`) timeout on a write MUST NOT be documented as
  "not stored". (`axa` 0.31 answers `408` on read-only methods and `504` on
  methods that may write so browsers never auto-retry a write on a reused
  connection.) The limit ends the response, not always the transaction, so
  the write may have committed. A client MUST read the resource or its
  history before it retries. `If-Match` on `PUT` and `If-None-Exist` on
  `POST` make the retry itself safe.

- **SV2.5** `If-Match` MUST be honoured on `PUT`, and MUST take a **weak** ETag
  (`W/"3"`), which is what FHIR specifies. A header that is present but
  unparseable MUST be an error rather than ignored: silently dropping a
  precondition turns an optimistic-concurrency check into an unconditional
  write, which is the failure the header exists to prevent.

- **SV2.5a** *(added 2026-12-03)* `If-Match` MUST be honoured on
  instance-level `DELETE` too, read exactly as `SV2.5` reads it on `PUT`. The
  version MUST be checked by the store in the transaction that deletes
  (`delete_expected_audited`), never by a read before the delete. A mismatch is
  `412`; nothing is deleted and no history row is written. A match is `204`.
  Without the header, delete stays unconditional and idempotent.

  With the header, an id that is not currently live follows `H5.4c` and `H5.4e`
  (unified across SQLite and PostgreSQL as of 2026-12-16; the other four engines
  answer as these two do):

  | State of the id | `If-Match` | SQLite | PostgreSQL |
  | --- | --- | --- | --- |
  | deleted | `W/"0"` | `204` | `204` |
  | deleted | any other version | `412` | `412` |
  | never existed | `W/"0"` | `204` | `204` |
  | never existed | any other version | `412` | `412` |

  A client retrying a guarded delete with `W/"<deleted-version>"` whose response
  was lost therefore sees `412`, not `204`, while `W/"0"` means "no active
  current version exists" (`204` on `DELETE`, `201` on `PUT`).

- **SV2.5b** *(added 2026-12-03)* A write that cannot check `If-Match` MUST
  refuse a request carrying it, with `400` `not-supported`, and change
  nothing: create and conditional create (`POST /{version}/{rtype}`) and
  conditional delete (`SV2.19`). Ignoring it is the failure `SV2.5` names.

## Errors

- **SV2.6** An error response MUST carry an `OperationOutcome`.

  This includes a refusal made before any handler runs: a method the path does
  not serve (`405`, with its `Allow` header kept), a body over the limit
  (`413`, `SV4.2`), an unrouted path (`404`) and a refused cross-site write
  (`403`). Until 0.4.3 those four answered `application/problem+json`
  (found 2026-12-10 by request; `tests/requests/surface.rs`).

  Element-level write validation failures (`422`, `V9.3`) and body-identity
  refusals (`400`) MUST include the failing FHIRPath location in
  `OperationOutcome.issue[0].expression` (such as `["Observation.code"]` or
  `["Patient.id"]`) and use specific FHIR `IssueType` codes (`required`,
  `value`, `invariant`, or `structure`), while still obeying `SV2.7`.

- **SV2.7** An `OperationOutcome` MUST NOT echo a submitted value, and MUST NOT
  disclose stored data or internal structure. It describes **the request**.
  It MAY name a parameter, header or element, including one the server does not
  support (`SV2.13`), but MUST NOT repeat what was supplied as a value: not an
  id, a version, a header's text or an element's content (**F-138**,
  2026-12-05). A version number the server itself assigned MAY be given.

  Restates `A7.11`, retired with §7 and registered in `C0.16`. The store follows
  the same rule for its `Unsupported` error, and the reason is identical: an
  error is the one response an unauthenticated caller can reliably provoke, so
  it is the cheapest oracle in the system.

## CapabilityStatement

- **SV2.8** `GET /{version}/metadata` MUST return a `CapabilityStatement`
  generated from the mounted store's relational map, naming the FHIR version it
  actually serves.

  Restates `A7.12` (`C0.16`).

- **SV2.9** It MUST declare **every interaction the router serves, and no
  others**. Both directions are defects:

  - Declaring more than is served makes a client attempt what will fail.
  - Declaring less makes a conformance-driven client never attempt what would
    have worked.

  The statement MUST also be a valid CapabilityStatement of the release it is
  served under (audit **F-126**).

  The second is what happened: this crate advertised `read`, `vread` and
  `search-type` while the router had carried `POST`, `PUT` and `DELETE` since it
  was written (**F-57**). `A7.12` is normally read as "do not declare what you
  cannot do", and every check written for it looked only for over-claiming.

- **SV2.10** A test MUST assert the correspondence between the declared
  interactions and the routed methods. Neither side's own tests can catch a
  disagreement: each is self-consistent while contradicting the other, which is
  the shape `U11a` names in the database specification.

  Met by `metadata_declares_every_interaction_the_router_serves`.

- **SV2.11** `software.name` MUST name **this** crate. It read `fhir-store`
  until 2026-08-03 — the name of the engine-agnostic persistence core after the
  split (**F-45**) — so every CapabilityStatement this service emitted
  identified itself as a different piece of software.

## Search

- **SV2.12** `_count`, `_offset` and `_total` are result parameters and MUST be
  treated as such; every other query parameter is a search parameter.

- **SV2.13** A search parameter the store does not support MUST be refused,
  naming the parameter, rather than silently ignored. A filter that is dropped
  returns **more** results than asked for, and the caller cannot tell.
  `CapabilityStatement.rest[0].resource[i].searchParam` declares `_id`,
  `_lastUpdated`, and every compiled (`!targets.is_empty()`) parameter from that
  resource's relational map, omitting uncompiled parameters so declared and
  served parameters agree (`SV2.9`).

- **SV2.12a** *(added 2026-12-03)* A searchset Bundle MUST carry a `self`
  link, and MUST carry a `next` link exactly when further matches exist beyond
  the page, whether or not `_total` was asked for. The last page has none.

  - Both are **relative to the service base** (`Patient?…`, resolved under
    `/{version}/`). This server cannot know the scheme, host or path prefix a
    TLS-terminating proxy publishes, and a client MUST NOT send its credential
    to a different origin.
  - They carry the parameters received, in order, repeated ones and
    `_include`/`_revinclude`/`_count`/`_total` included, percent-encoded.
    `next` differs only in `_offset`, which advances by the page size
    (`_count`, or the default of 50). `_sort` is not served (`SV2.13`).
  - Paging is by offset and each page is a separate read: writes between two
    requests can repeat or skip a match.
  - Only type-level search is paged; history has no continuation link
    (`SV2.17`).

## Conditional create

- **SV2.14** `POST /{version}/{rtype}` carrying an `If-None-Exist` header MUST
  be served as FHIR conditional create (restates `A7.10`, `C0.16`). The header
  value is search criteria in query-string form. The store's
  `conditional_create_audited` makes the search-then-create indivisible with
  respect to other writers — the HTTP layer MUST NOT search and create in two
  calls — and each of its three outcomes MUST be preserved:

  | Store outcome | Status | Body |
  | --- | --- | --- |
  | no match — created | `201`, with `Location` and `ETag` | the created resource |
  | exactly one match | `200`, with `ETag` | the existing resource, unchanged |
  | more than one match | `412` | `OperationOutcome`: the criteria are not selective enough |

  A header that is present but empty or unparseable MUST be a `400` rather
  than ignored, for `SV2.5`'s reason: silently dropping the precondition turns
  a conditional create into an unconditional one, which is the
  duplicate-writing failure the header exists to prevent. The
  CapabilityStatement declares `conditionalCreate` (`SV2.9`).

  A request with more than one `If-None-Exist` header MUST be a `400` too: using
  the first would ignore criteria the client sent. *Added 2026-12-23
  (**F-200**).*

  *Served since 2026-08-07. Until then this requirement recorded the gap —
  the store capability existed with no route to it (**F-58**).*

## Bulk Data export

- **SV2.15** System-level `$export` MUST be served per the Bulk Data async
  contract (restates `M8`, `C0.16`): kick-off (`GET /{version}/$export`,
  authenticated, requiring `Prefer: respond-async`) answers `202` with a
  `Content-Location`; the status endpoint answers `202` + `X-Progress` while
  running, a JSON manifest (`transactionTime`, `request`,
  `requiresAccessToken: true`, per-type `output` entries with counts) on
  completion, and an `OperationOutcome` on failure; `DELETE` on the status
  URL cancels the job and removes its files; each output is
  `application/fhir+ndjson`, its line count MUST equal the manifest's count,
  and **every fetch is disclosure-logged**, the file and each resource in it
  (`SV3.12`) — an export is the largest disclosure this server can make. A job
  that has ended, completed or failed, expires `FHIR_AXUM_EXPORT_TTL_SECS`
  (default one hour) later, and its files go with it: exported PHI on disk has
  a lifetime. A running job does not expire, however long it runs, so a long
  export is not lost; one whose worker stops without finishing is failed. An
  expiry is logged. The CapabilityStatement declares the operation (`SV2.9`).

  The honest edges of the slice, stated rather than implied: `_type` is the
  one supported parameter — `_since` and every other parameter are **refused
  by name** (`SV2.13`'s principle; a silently dropped filter exports more
  than was asked); compartment-based `Patient/$export` and `Group/$export`
  are not served (the store has no compartment machinery); the export is a
  sequence of per-resource snapshot reads, **not one transaction-time
  snapshot** — `transactionTime` marks the kick-off, and a write racing the
  scan may or may not appear.

  `Content-Location`, the manifest's `request` and its file URLs are absolute,
  built from the public base (`FHIR_AXUM_BASE_URL`, path and all) as
  `Location` is (`SV2.21a`). *Amended 2026-12-31: they were host-relative,
  which lost the path of a base such as `https://fhir.example.org/api`.*

  Omitting `_type` selects all served resource types. When supplied, each
  comma-separated entry must name a served type. An empty entry returns
  `400` before a job starts. The manifest's `request` is the base followed by
  the kick-off path and query string, including the supplied filters.

  *Served since 2026-08-09; until then this requirement recorded the gap —
  the last of **F-58**'s feature gaps.*

- **SV2.15a** *(added 2026-12-03)* Cancel and expiry MUST revoke access to a
  job's status and files at once, and MUST NOT forget the job's directory until
  it is deleted or found already absent. A failed deletion, including that of a
  failed export's partial files, MUST be logged as a failure and retried by
  later sweeps; success MUST NOT be logged for it. Cancel answers `202` either
  way. The record is held in memory: after a restart, the boot-time removal of
  orphaned job directories takes over, and a boot that cannot remove one fails.

- **SV2.15b** *(added 2026-12-05, audit **F-141**)* An output file MUST be
  streamed from disk, not read into memory, with its `Content-Length`, so that
  a download cut short is seen to be short. A download already under way when
  its job is cancelled or expires runs to the end. Each part is recorded before
  it is sent (`SV3.12`); a part that cannot be recorded is not sent.

- **SV2.15c** *(added 2026-12-05, audit **F-141**)* The number of exports
  running at once MUST be bounded (`FHIR_AXUM_EXPORT_MAX_JOBS`, default 4; `0`
  refuses every kick-off; an invalid value stops startup). A kick-off over the
  limit is `503` with `Retry-After` and an `OperationOutcome`, never queued
  (`SV4.2`). A cancelled job counts until its worker has stopped. **Not
  bounded:** completed jobs awaiting expiry, and so the disk they use.

## Search includes

- **SV2.16** `_include` and `_revinclude` MUST be served on type-level
  search, in exactly this slice — each edge stated rather than implied:

  - `_include=<type>:<param>` resolves the references the **matched**
    resources hold in `<param>`. `<type>` MUST equal the searched type; a
    mismatch is refused by name (`SV2.13`'s principle). An optional third
    segment (`_include=Patient:general-practitioner:Practitioner`) filters
    the resolved references to that target type.
  - `_revinclude=<type>:<param>` adds the resources of `<type>` whose
    reference parameter `<param>` points at a matched resource. A third
    segment, if present, MUST equal the searched type — on `_revinclude`
    it names what the parameter points at, which here is always the
    searched type.
  - `<param>` MUST be a reference search parameter of `<type>`; anything
    else — an unknown parameter, a non-reference parameter, a malformed
    value — is refused by name, never ignored: a silently dropped include
    returns less than the client asked for while looking complete.
  - `:iterate` is refused by name. Iteration is transitive closure, and a
    server that cannot bound it should not pretend to.
  - Only **relative** references (`Type/id`) resolve. Absolute URLs, `urn:`
    values and `#fragment` references are stored in a separate column and
    are not followed.
  - Included entries carry `search.mode = "include"`; matches carry
    `"match"`. The included set is deduplicated, and a resource that is
    already a match is not repeated as an include. A reference to a
    resource that does not exist is skipped: dangling references are data,
    not a request error.
  - Includes are computed from the **current page's** matches (the standard
    reading of includes under paging).
  - More than **1,000** included resources refuses the request with `400`
    `too-costly`, naming the cap — a truncated include silently returns
    less than it claims (`C0.11`'s shape).
  - Included resources are reads: each has a disclosure record of its own, as
    each match does (`SV3.12`), and they count in the request's record.
  - The CapabilityStatement declares `searchInclude` per resource, exactly
    the reference parameters the map compiled (`SV2.9`).
    `searchRevInclude` is deliberately undeclared: reference columns here
    are untyped — any reference parameter may point at any type — so the
    honest list is every reference parameter of every type crossed with
    every resource, which is thousands of entries serving nobody. The
    operation is served; this paragraph is its declaration.

  *Served since 2026-08-10; until then `_include`/`_revinclude` were
  refused as unknown search parameters (**F-58**).*

## Type- and system-level history

- **SV2.17** `GET /{version}/{type}/_history` and `GET /{version}/_history`
  MUST be served, in exactly this slice:

  - Entries are **newest first** (`last_updated`, then `version_id`, both
    descending), deletions included as entries with no resource — history
    that hid its deletions would not be an audit trail (`H5.1`, `H5.2`).
  - `_count` bounds the result: an integer from 1 to 1,000 (default 50);
    anything else is refused. **There is no continuation link**: the response is the newest `_count` entries
    and says nothing about older ones. An honest bounded slice beats an
    approximate pager; a real cursor is future work, not an implied
    promise.
  - Each entry's `response.lastModified`, here and in instance history, is an
    RFC 3339 instant in UTC, which a client can pass back as `_since`
    (audit **F-128**).
  - `_since` keeps versions written **at or after** the given instant
    (FHIR's definition). It MUST parse as RFC 3339; anything else is
    refused — a malformed instant silently compared as text would return
    wrong slices while looking right.
  - Every other parameter is **refused by name** (`SV2.13`'s principle) —
    `_at`, `_list`, and anything unknown. A silently dropped filter
    returns more than was asked.
  - The scope is a disclosure-logged read (`PR12.5`): a record for the
    request, with the entry count, and one for each resource returned
    (`SV3.12`).
  - The CapabilityStatement declares `history-type` on every resource and
    `history-system` on the REST endpoint (`SV2.9`).

  The store half is `fhir-sqlite`'s `history_page`, which merges the
  per-type history tables newest-first.

  *Served since 2026-08-10; until then only instance-level history
  existed (a gap `tasks.md` tracked from F-58's account).*

- **SV2.17a** *(added 2026-12-05, audit **F-139**)* Instance history,
  `GET /{version}/{type}/{id}/_history`, MUST serve `_count` and `_since` as
  `SV2.17` defines them and refuse every other parameter by name.
  `Bundle.total` is the number of versions matching `_since`, whatever
  `_count` returns. A resource with history but none since the instant answers
  `200` with an empty Bundle. **Without `_count` every version is returned:**
  there is no continuation link, so a default limit would hide versions.

- **SV2.21** *(added 2026-12-05, audit **F-140**)* Every resource the server
  returns from its store MUST carry the stored version in `meta.versionId`,
  whichever interaction returned it: read and vread, a write's response,
  search matches and included resources, history entries and each line of an
  `$export` file. The rest of `meta` is kept. A body and its version MUST come
  from one store read.

- **SV2.21a** *(added 2026-12-23, **F-200**)* The same responses MUST carry the
  stored time of that version in `meta.lastUpdated`, replacing any value the
  client sent. `Location` MUST name the version
  (`{base}/{version}/{type}/{id}/_history/{n}`), and a Bundle's `fullUrl` MUST be
  `{base}/{version}/{type}/{id}`.

  `{base}` is `FHIR_AXUM_BASE_URL`, the `http` or `https` URL that clients use.
  It MUST NOT come from a request header, which the client controls. When it is
  unset the server uses its own bind address, and a start behind an acknowledged
  proxy (`SV3.11`) MUST log a warning, because clients cannot reach that address.

## Transaction and batch Bundles

- **SV2.18** `POST /{version}` MUST answer — and MUST answer with a
  **refusal that says why**, not a bare 405 from an unrouted path:

  - A `Bundle` of type `transaction` is refused with `501` and an
    `OperationOutcome` naming the reason: a FHIR transaction is atomic by
    definition, atomicity by compensation was rejected (readers between
    operations would observe a half-applied bundle, and a process dying
    mid-unwind leaves partial state permanently — `C0.11`'s shape), and HTTP
    Bundle entry dispatch (`urn:uuid:` reference rewriting and conditional
    entry routing into a single store `transact_audited` call) is not yet
    specified or built on `POST /{version}` (although both `fhir-sqlite` and
    `fhir-postgresql` now implement atomic store-level `transact_audited`).
  - A `Bundle` of type `batch` is refused with `501` too, by its own
    name: batch is *not* atomic and is implementable without the question
    above, so its refusal names it as unbuilt rather than rejected.
  - Anything else — a non-Bundle body, another Bundle type — is a plain
    `400`.

  This requirement is the "documented refusal" its task entry called for:
  the decision is served to clients instead of living only in a doc
  comment.

## Conditional delete

- **SV2.19** `DELETE /{version}/{rtype}` carrying one or more query
  parameters MUST be served as FHIR® conditional delete (restates HL7®'s
  `http.html` "Conditional Delete"). The query string is search criteria,
  read exactly as a type-level search's would be (`SV2.12`, `SV2.13`) —
  a parameter the store does not support is refused by name, not
  silently ignored, for `SV2.13`'s reason. The store's
  `conditional_delete_audited` makes the search-then-delete indivisible
  with respect to other writers, the same guarantee `SV2.14`'s
  conditional create rests on, and each of its three outcomes MUST be
  preserved:

  | Store outcome | Status | Body |
  | --- | --- | --- |
  | no match | `204` | none |
  | exactly one match | `204` | none |
  | more than one match | `412` | `OperationOutcome`: the criteria are not selective enough |

  No match is **not an error**: deletion is idempotent (the same rule
  `SV2.4`'s `204` entry states for instance-level `DELETE` — a client
  retrying after a dropped response must not see a failure for having
  already succeeded), and a criteria set matching zero resources has
  reached the same end state as one that matched and deleted them. The
  `Multiple` case reuses `SV2.14`'s exact status and reason text
  deliberately: both are "a search this endpoint will not act on
  because it is not selective enough," and a client should not have to
  learn two different shapes for the same idea.

  `DELETE /{version}/{rtype}` with **no query parameters at all** MUST be
  refused with `400`, naming the reason, rather than treated as
  criteria-less conditional delete. An empty criteria set matches every
  resource of that type; silently allowing it turns one missing query
  parameter into a request that deletes the whole type the moment it
  happens to contain exactly one resource, or reports `Multiple`
  otherwise — either way, that class of client bug deserves a refusal,
  not a search. The CapabilityStatement declares `conditionalDelete`
  (`SV2.9`).

  *Served since 2026-09-03. Proposed in `tasks.md`'s capability roadmap
  as a routing-only gap — the store capability already existed on
  `fhir-postgresql` and `fhir-sqlite` (the two backends this crate can
  mount) with no route to it, the same shape `conditionalCreate`'s gap
  had before `SV2.14`.*

## Terminology operations

- **SV2.20** *(added 2026-11-26)* When a SNOMED CT® release is loaded
  (`SV1.11`), `CodeSystem/$lookup`, `CodeSystem/$subsumes` and
  `ValueSet/$expand` MUST be served by `GET` on every mounted version, in
  exactly this slice — each edge stated rather than implied:

  - **Configuration.** `FHIR_AXUM_SNOMED_RF2` names an extracted RF2
    release directory, loaded as a Snapshot at boot. Unset, no release is
    loaded: the three routes answer `404` `not-supported` naming the
    setting, and the CapabilityStatement does not declare them (`SV2.9`).
    Set but unloadable, or loading no concepts, MUST stop the boot — the
    same rule as an unopenable store, since a terminology server answering
    "unknown code" for everything looks like a working one.
    `FHIR_AXUM_SNOMED_VERSION` (a version URI,
    `http://snomed.info/sct/[edition]/version/[YYYYMMDD]`) and
    `FHIR_AXUM_SNOMED_LANGUAGE_REFSET` (the language refset SCTID used for
    `display` and designation `use`) are optional. The edition and language
    refset identifiers must be concept SCTIDs. The version date must be a
    calendar date written as eight digits. An invalid setting stops startup
    and the error names the setting.
  - **Version.** A `version` parameter, or a version-prefixed `$expand`
    `url`, MUST equal the configured version, or be refused with `404`
    `not-found`: answering from a different release without saying so is
    the failure snomed-rust's spec/11 forbids. With no configured version,
    every requested version is refused, because none can be verified.
  - **Parameters.** `$lookup`: `system` and `code` (required), `version`,
    `property` (repeatable). `$subsumes`: `system`, `codeA`, `codeB`
    (required), `version`. `$expand`: `url` (required, an implicit value
    set), `filter`, `count`, `offset`, `activeOnly`,
    `includeDesignations`. Every other parameter — `coding`,
    `displayLanguage`, `valueSet`, `context`, and anything unknown — is
    **refused by name** with `400` (`SV2.13`'s principle), as is a
    required parameter missing or a single-valued one repeated. A
    malformed value (a code that is not an SCTID, a negative or
    non-numeric `count`, a boolean other than `true`/`false`) is `400`,
    never replaced by a default.
  - **Outcomes.** A code that is not a concept in the release is `404`
    `not-found`; an unsupported `system`, `property`, value set form or
    unparseable ECL is `400`; an `offset` past the end of the expansion is
    `400`. `normalForm`/`normalFormTerse` are refused (`400`): this
    server computes no classification at boot. Per `SV2.7`, these
    `OperationOutcome`s name the parameter, never the submitted value.
  - **Responses.** `$lookup` and `$subsumes` answer a `Parameters`
    resource (with R5-only `definition` emitted on `r5` `$lookup` and omitted on
    `r3`/`r4`); `$expand` answers a `ValueSet` with `expansion.identifier`
    (a `urn:uuid:…` URI, required `1..1` in STU3 — **F-164**), `total`,
    `offset`, `timestamp` and `contains` (each entry carrying `inactive`).
    Content is `snomed-fhir`'s, translated, not recomputed.
  - **Trust.** The routes sit behind the same credential gate as every
    FHIR route (`SV3.1`). They read no stored resource, so they write no
    disclosure record (`PR12.5` covers stored data); terminology content
    is not PHI.
  - **POST** with a `Parameters` body is not served: unbuilt, not
    rejected.
  - The CapabilityStatement declares `lookup` and `subsumes` on the
    `CodeSystem` resource entry and `expand` on `ValueSet` (`SV2.9`),
    and a test asserts both directions (`SV2.10`).

- **SV2.22** *(added 2026-12-06)* A `GET` or `HEAD` whose `If-None-Match` holds
  the `ETag` of the answer MUST be `304 Not Modified` with no body. A write is
  never answered `304`.

  A `PUT` carrying `If-None-Match: *` MUST write only where there is no current
  resource (RFC 9110 §13.1.2): where there is one it is `412` and nothing
  changes, and where there is none, never existed or deleted, it is `201`. To
  the store it is `W/"0"` (`SV2.5a`). With an `If-Match` that names a version
  the two cannot both hold, and it is `412`. A `PUT` carrying any other
  `If-None-Match` MUST be refused with `400` `not-supported`, as a precondition
  that is not checked (`SV2.5b`). No other method but these reads the header.
  *Amended 2026-12-31: until then it changed no write, so `If-None-Match: *`
  replaced an existing resource.*

  The disclosure record (`PR12.5`) is written all the same, since the
  server read the resource for the caller. The CapabilityStatement declares
  `conditionalRead: "not-match"` (`SV2.9`).


---

Part of the [fhir-axum specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
