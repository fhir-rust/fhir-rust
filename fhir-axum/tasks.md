# Tasks — fhir-axum

An executable list. The crate's own [spec](spec/index.md) (`SV` ids,
specified 2026-08-03) is normative for behaviour; the
[conformance matrix](../spec/databases/conformance-matrix.md) governs the
ports this service sits over.

## Done

- [x] **FHIR® REST CRUD over `fhir-sqlite`.** read/vread/create/update/delete/
  search/instance-history at `/{version}/{rtype}…`
  (`src/controllers/fhir.rs`), verified end to end by 10 request tests
  (`tests/requests/`), including `create_read_update_delete_round_trip`,
  `history_shows_every_version_including_the_deletion`, and
  `search_returns_a_bundle_and_respects_paging`.
- [x] **CapabilityStatement.** `GET /{version}/metadata` (`SV2.8`–`SV2.11`),
  with a mutation-verified agreement test between what it declares and what
  the router serves (**F-57**).
- [x] **Auth: PASETO v4.public** (`SV3.2`–`SV3.6`). Verifying key from
  `FHIR_AXUM_PASETO_PUBLIC_KEY` (`src/auth.rs`); writes are refused without
  a token (`a_write_without_a_token_is_refused`).
- [x] **`If-Match`/ETag optimistic concurrency on update** (`SV2.5`), and
  deleted-vs-never-existed as 410 vs 404 (`SV2.4`).
- [x] **`config/production.yaml` is real configuration**, not the empty file
  that refused to boot (**F-59**, three mutation-verified tests).

- [x] **SNOMED CT® terminology operations** (`SV1.11`, `SV2.20`) — *done
  2026-11-26*. `$lookup`, `$subsumes` and `$expand` by `GET`
  (`src/controllers/terminology.rs`, release in `src/terminology.rs`), over
  `snomed-fhir`. Six request tests against a hand-written RF2 fixture
  (`tests/requests/terminology.rs`), plus unit tests for settings, parameter
  refusals, concrete-value precision and declaration in both directions.
  Not served yet: `POST` with a `Parameters` body, `coding`/`codingA`/
  `codingB`, `displayLanguage` (a BCP-47 → language refset mapping is
  policy), and `normalForm` (needs a whole-release classification at boot).

## Open

- [x] **Conditional create over HTTP** (`SV2.14`) — *done 2026-08-07*.
  `POST` with `If-None-Exist` calls the store's `conditional_create_audited`
  (search-then-create indivisible under the write gate); all four outcomes
  preserved at the HTTP boundary — created `201`, one match returned
  unchanged `200`, ambiguous `412`, unreadable header `400` — and the
  CapabilityStatement declares `conditionalCreate`. Tests:
  `conditional_create_serves_all_four_outcomes`,
  `metadata_declares_conditional_create`. Closes one of **F-58**'s five
  named gaps; `conditional_delete_audited` still has no HTTP verb (a DELETE
  with criteria is a separate spec decision, not part of `SV2.14`).
- [x] **`_include` / `_revinclude`** (`SV2.16`) — *done 2026-08-10*.
  Forward includes ride the store's `refs_of`, reverse ones its reference
  search (`Type/id` values); entries carry `search.mode`
  (`match`/`include`), the included set dedups and never repeats a match,
  and every invalid form — wrong source type, non-reference parameter,
  `:iterate`, unknown type — is **refused by name**, never dropped. Cap:
  more than 1,000 included resources refuses with `too-costly`. The
  CapabilityStatement declares `searchInclude` exactly from the compiled
  map (`searchRevInclude` deliberately undeclared — untyped reference
  columns, see `SV2.16`). Tests:
  `include_and_revinclude_resolve_references`,
  `includes_are_refused_by_name_never_dropped`,
  `metadata_declares_search_includes`.
- [x] **Transaction Bundles: the documented refusal** (`SV2.18`) — *done
  2026-08-10*. `POST /{version}` answers with a `501` `OperationOutcome` that
  says *why* (atomicity by compensation was rejected, and HTTP Bundle entry
  dispatch / `urn:uuid:` rewriting is unbuilt), instead of a bare 405 from an
  unrouted path; `batch` is refused by its own name as unbuilt-not-rejected.
  (Both `fhir-postgresql` and `fhir-sqlite` now implement atomic store-level
  `transact_audited`.)
- [x] **Type-level and system-level `_history`** (`SV2.17`) — *done
  2026-08-10*. `GET /{version}/{type}/_history` and `GET
  /{version}/_history` over `fhir-sqlite`'s new `history_page` (merged
  per-type history tables, newest first, deletions included). `_count`
  bounds the slice — no continuation link, stated honestly; `_since` is
  at-or-after and must parse RFC 3339; every other parameter refused by
  name. CapabilityStatement declares `history-instance`/`history-type`
  per resource and `history-system` on the endpoint. Tests:
  `type_and_system_history_serve_the_stated_slice`,
  `metadata_declares_history_scopes` here, plus the two store-level
  `history_page` tests in `fhir-sqlite`.
- [x] **`$export`** (`SV2.15`) — *done 2026-08-09, owner-directed (option
  A)*. System-level async Bulk Data: kick-off (202 + `Content-Location`,
  `Prefer: respond-async` required), status polling with `X-Progress`, a
  manifest whose per-type counts the NDJSON files must match, authenticated
  disclosure-logged file fetches, `DELETE` cancel/cleanup, TTL expiry of
  exported files, and the CapabilityStatement operation declaration.
  `_since` and compartment exports refused by name (the honest edges are in
  `SV2.15` itself). `src/controllers/export.rs`; tests:
  `export_serves_the_async_bulk_data_contract`,
  `export_kickoff_refuses_rather_than_ignores`,
  `metadata_declares_the_export_operation`. F-58's last feature gap.
- [x] **Listener TLS posture** (`SV3.11`) — *stated and enforced 2026-08-07*.
  The requirement now lives in this crate's own spec (service obligations
  moved here with the `SV` restatement, not §10): loopback bind, or TLS
  terminated upstream and acknowledged via
  `FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true` — a non-loopback plaintext bind
  **refuses to boot** (`auth::listener_posture`, checked in `before_run`).
  Tests: `loopback_binds_need_no_acknowledgement`,
  `a_non_loopback_plaintext_bind_refuses_without_the_acknowledgement`.
  In-process TLS termination (rustls on this listener) remains unbuilt and
  undemanded; the requirement obliges the posture decision, not a stack.
- [x] **`SV4.2` edge concurrency limits.** Body limit (`32mb`) and timeout
  (`30s`) are set in production config, and `InFlightGate` (`app::router`,
  `FHIR_AXUM_MAX_IN_FLIGHT`, default `512`) enforces an in-flight cap with RAII
  drop guards, shedding excess requests with `503` + `Retry-After` +
  `OperationOutcome` (`tests/overload.rs`). Closes the last of **F-58**'s gaps.
- [x] **`SV4.3` admin plane** — *done 2026-08-07*. A second listener
  (`FHIR_AXUM_ADMIN_BIND`; off unless set) serves `/health`, `/ready` (a
  mounted store — separate from liveness because liveness-green-over-a-dead-
  store was this crate's original boot bug), and `/metrics` (Prometheus text:
  status-class counters and a fixed-bucket latency histogram, so p99 is
  answerable — no metrics crate, atomics on the request path). Every FHIR
  request is timed by an `after_routes` middleware layer. `src/admin.rs`;
  tests: the four `admin::tests` incl.
  `ready_refuses_without_a_mounted_store` and
  `buckets_are_cumulative_and_p99_answerable`.
- [x] **Multi-port wiring: `fhir-postgresql` mounted** (`SV1.10`) — *done
  2026-08-10*. `AnyStore` (an enum, deliberately not a trait object)
  serves the whole HTTP surface over either engine; `FHIR_AXUM_BACKEND`
  selects at boot. `fhir-postgresql` gained the two missing pieces —
  `history_page` and `installed_checksum` (plus `access_log_len`), each
  live-tested in its own suite — and the map introspection problem is
  solved at mount time: the pg map's bytes re-parse as `fhir_sqlite_map`'s
  token-identical model (`X15.1`), so `AnyStore::map` has one type. The
  `OnceLock` note is resolved by *when* the choice happens: backend picked
  at boot, one immutable version map per process. End-to-end proof:
  `tests/pg_backend.rs` (now `live_backend.rs`; separate binary, separate process) runs CRUD,
  search with modes, type-level history, and the 410/404 distinction over
  live PostgreSQL through HTTP.
- [x] **The other four engines mounted** (`SV1.10`, `SV1.10a`, `SV1.10b`) — *done
  2026-12-25*. `fhir-mysql`, `fhir-mariadb`, `fhir-mssql` and `fhir-oracle` got the
  store operations this crate calls in 0.7.4 to 0.7.6. The live test is now
  `tests/live_backend.rs`, was `pg_backend.rs`, and runs once per engine in CI.
- [x] **Rootless Podman `FROM scratch` container deployment, `*_FILE` secret mounts, and `fhir_axum-init`** (`SV1.2a`, `SV1.10`, `SV3.5`, `SV4.1`, `O10.10`, `O10.11`) — *done 2026-12-26* (`0.6.3`). Static `musl` `fhir_axum-cli` and idempotent `fhir_axum-init` (`readelf`-verified zero `PT_INTERP` and zero `DT_NEEDED`), non-root `65532:65532`, `--read-only`, `--cap-drop=ALL`, `no-new-privileges`, `*_FILE` secret mounts across all six backends and audit-chain HMAC keys (group/other-readable files and dual env+file settings refused), CycloneDX SBOM, Trivy scan, SLSA v1.0 provenance, Ed25519 SSH signature, and loopback `zot` publish (`../Containerfile`, `../doc/containerization-with-podman.md`).

The [conformance matrix](../spec/databases/conformance-matrix.md) is the status
document to trust. This file is a plan; it is not evidence (`C0.9`).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
