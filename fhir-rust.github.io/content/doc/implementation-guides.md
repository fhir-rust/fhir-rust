# Implementation guides

Task-oriented guides for the workflows teams hit first: storing and searching a
`Patient`, managing versions and optimistic concurrency, recording attributed
audits and disclosures with cryptographic chain verification and erasure, and
running the [`fhir-axum`](../fhir-axum/README.md) HTTP surface.

Guides 1–3 use `fhir-sqlite` so every code block compiles under
`scripts/check-doc-examples.sh` and runs directly without an external database
server. The store methods have the same shape across the six database ports;
per-engine differences live in [`choosing-an-engine.md`](choosing-an-engine.md)
and the [conformance matrix](../spec/databases/conformance-matrix.md). Every
workflow below is executed end to end by `implementation_guides` in
`fhir-sqlite-store`'s integration suite.

## 1. Store and search a `Patient`

Install the bundled R5 relational schema (idempotent for the same checksum
from `fhir-sqlite-store` 0.6.12, `G2.5`, **F-166**), write a resource, read it back losslessly (`db:R4.2`, `M3.6`), and
query by folded prefix, exact text (`:exact`), and `system|code` token (`P6.2`,
`P6.6`, `L1`–`L15`).

```rust
let dir = std::env::temp_dir().join(format!("fhir-guide-1-{}", std::process::id()));
let guide_store = SqliteStore::open(dir.join("clinic.sqlite"), map.clone()).await?;
guide_store.init("r5-guide-v1").await?;

let munoz = serde_json::json!({
    "resourceType": "Patient",
    "id": "pat-munoz",
    "name": [{ "family": "Muñoz", "given": ["Elena"] }],
    "birthDate": "1984-07-19",
    "identifier": [{ "system": "http://hospital.example/mrn", "value": "MRN-4410" }]
});
let put = guide_store.put(&munoz, &Audit::cli()).await?;
assert_eq!(put.version_id, 1);

let got = guide_store.get("Patient", "pat-munoz").await?.expect("stored");
assert_eq!(got, munoz);

// Default string search folds accents, composition, and case prefix-wise (`P6.6`):
let folded = vec![("family".to_string(), "munoz".to_string())];
assert_eq!(guide_store.search("Patient", &folded, 10, 0).await?, vec!["pat-munoz"]);

// `:exact` requires exact case and codepoints (`P6.2c`):
let exact_ok = vec![("family:exact".to_string(), "Muñoz".to_string())];
let exact_miss = vec![("family:exact".to_string(), "munoz".to_string())];
assert_eq!(guide_store.search("Patient", &exact_ok, 10, 0).await?, vec!["pat-munoz"]);
assert!(guide_store.search("Patient", &exact_miss, 10, 0).await?.is_empty());

// Token matching separates system and value by `|` and refuses silent wildcards:
let by_mrn = vec![("identifier".to_string(), "http://hospital.example/mrn|MRN-4410".to_string())];
assert_eq!(guide_store.search("Patient", &by_mrn, 10, 0).await?, vec!["pat-munoz"]);
let _ = std::fs::remove_dir_all(&dir);
```

**Limits beside capabilities:**

- Default string search matches a folded prefix (`"mun"` finds `"Muñoz"`), not a
  mid-word substring (use `:contains` when needed).
- Deferred parameters with zero compiled SQL targets and unsupported modifiers
  such as `:not` or `:missing` return `StoreError::Unsupported` (`400` in
  `fhir-axum`, `SV2.13`) rather than widening the match set.

## 2. History, optimistic concurrency, and `vread`

Read the resource and its `version_id` from a single snapshot (`db:R4.5`,
`get_versioned`), guard updates with `Some(expected_version)` so stale writers
fail with `StoreError::Conflict` (`H5.4a`), soft-delete (`H5.2`), and read
historical versions with `history` and `vread` (`H5.1`, `H5.3`).

```rust
let dir = std::env::temp_dir().join(format!("fhir-guide-2-{}", std::process::id()));
let guide_store = SqliteStore::open(dir.join("clinic.sqlite"), map.clone()).await?;
guide_store.init("r5-guide-v1").await?;

let v1 = serde_json::json!({
    "resourceType": "Patient",
    "id": "pat-hist",
    "active": true,
    "name": [{ "family": "Vance", "given": ["Alice"] }]
});
guide_store.put_audited(&v1, None, &audit).await?;

// Body and version come from one snapshot (`db:R4.5`).
let held = guide_store.get_versioned("Patient", "pat-hist").await?.expect("v1");
assert_eq!(held.version_id, 1);

let mut v2 = held.resource.clone();
v2["active"] = serde_json::json!(false);
let ok = guide_store.put_audited(&v2, Some(held.version_id), &audit).await?;
assert_eq!(ok.version_id, 2);

// Replaying with stale version 1 fails instead of overwriting v2:
let err = guide_store.put_audited(&v2, Some(1), &audit).await.unwrap_err();
assert!(matches!(err, StoreError::Conflict { expected: 1, found: 2 }));

assert!(guide_store.delete_audited("Patient", "pat-hist", &audit).await?);
assert!(guide_store.get_versioned("Patient", "pat-hist").await?.is_none());

// History stays newest-first and includes the tombstone (`resource: None`):
let entries = guide_store.history("Patient", "pat-hist").await?;
assert_eq!(entries.len(), 3);
assert_eq!(entries[0].op, 'D');
assert!(entries[0].resource.is_none());

// `vread` still reconstructs superseded versions by number:
let old_v1 = guide_store.vread("Patient", "pat-hist", 1).await?.expect("v1 in history");
assert_eq!(old_v1.resource.expect("body")["active"], true);
let _ = std::fs::remove_dir_all(&dir);
```

**Limits beside capabilities:**

- `history_page` (type- and system-level history) is implemented in all six ports (in four of them since 0.7.5). It returns the
  newest slice up to `_count`, with no continuation cursor (`SV2.17`).

## 3. Audited writes, disclosures, chain verification, and erasure

Attach principal attribution and clinical/request context via `Audit::principal`
(`PR12.1`–`PR12.3`), log read disclosures with `log_access` (`PR12.5`), verify
the dual SHA-256 + SHA3-256 hash chain (`M3.16`, `M3.16a`), and erase one
resource's live and historical copies with `purge` (`M3.18`, `M3.18a`).

```rust
let dir = std::env::temp_dir().join(format!("fhir-guide-3-{}", std::process::id()));
let guide_store = SqliteStore::open(dir.join("clinic.sqlite"), map.clone()).await?;
guide_store.init("r5-guide-v1").await?;

let write_audit = Audit::principal("dr.chen@clinic.example", "paseto:sub")
    .with_request_id(Some("req-901".to_string()))
    .with_reason(Some("intake".to_string()));
let record = serde_json::json!({
    "resourceType": "Patient",
    "id": "pat-audit",
    "name": [{ "family": "Ng", "given": ["Sam"] }]
});
guide_store.put_audited(&record, None, &write_audit).await?;

let read_audit = Audit::principal("nurse.ortiz@clinic.example", "paseto:sub")
    .with_request_id(Some("req-902".to_string()))
    .with_reason(Some("care-review".to_string()));
guide_store.log_access(&AccessRecord {
    audit: read_audit,
    interaction: "read".to_string(),
    rtype: Some("Patient".to_string()),
    id: Some("pat-audit".to_string()),
    version_id: Some(1),
    outcome: "ok".to_string(),
    result_count: Some(1),
}).await?;

let log = guide_store.access_log_for("Patient", "pat-audit").await?;
assert_eq!(log.len(), 1);
assert_eq!(log[0].audit.actor, "nurse.ortiz@clinic.example");

// Empty vector means every resource's SHA-256 and SHA3-256 history chains hold:
assert!(guide_store.verify_audit().await?.is_empty());

// Erase the resource and leave an immutable purge tombstone:
let erase_audit = Audit::principal("privacy.officer@clinic.example", "cli");
let report = guide_store.purge("Patient", "pat-audit", &erase_audit).await?;
assert!(report.existed);
assert_eq!(report.versions_erased, 1);
assert!(guide_store.get_versioned("Patient", "pat-audit").await?.is_none());
assert!(guide_store.vread("Patient", "pat-audit", 1).await?.is_none());
// Disclosure log entries survive purge so accountability does not disappear:
assert_eq!(guide_store.access_log_for("Patient", "pat-audit").await?.len(), 1);
assert!(guide_store.verify_audit().await?.is_empty());
let _ = std::fs::remove_dir_all(&dir);
```

**Limits beside capabilities:**

- Unkeyed hash chains detect accidental or casual database edits; against an
  attacker with direct SQL write access, attach an HMAC keyring with
  `SqliteStore::with_chain_keys` and keep key material outside the database
  (`PR12.8`, `PHI.md`).
- `purge` removes live rows, child rows, and history content for one
  `(resourceType, id)` only. Referencing resources (such as an `Observation`
  whose `subject` points at that patient), external backups, WAL files, and
  unvacuumed SQLite free pages are outside its reach (`M3.18`).

## 4. Running `fhir-axum`

New to the server? [Tutorial 7](tutorial-07-http-server.md) goes from nothing to
a first request on loopback, including how to mint the token this section
assumes you have.

`fhir-axum` mounts `fhir-sqlite` (default) or any of the other five ports behind a
fail-closed PASETO `v4.public` verifier (`SV3.1`–`SV3.6`). Install the relational
schema via the library first — `fhir-axum` deliberately refuses to start against
an uninitialized store — supply a 32-byte Ed25519 verifying key in hex,
front the non-loopback HTTP listener with a TLS-terminating proxy and acknowledge
it with `FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true` (`SV4.4`), and bind `/health`
and `/ready` separately on loopback (`FHIR_AXUM_ADMIN_BIND`, `SV4.1`).

```sh
# 1. Required credentials and storage settings (`SV1`, `SV3.2`, `SV4.1`, `SV4.2`):
export FHIR_AXUM_PASETO_PUBLIC_KEY="<64-hex-char-ed25519-verifying-key>"
export FHIR_AXUM_BACKEND=sqlite                 # or postgresql, mysql, mariadb, mssql, oracle (`SV1.10`)
export FHIR_AXUM_DB=/var/lib/fhir/clinic.sqlite
export FHIR_AXUM_ASSETS=./fhir-sqlite/crates/fhir-sqlite-map/assets
export FHIR_AXUM_ADMIN_BIND=127.0.0.1:9090      # loopback-only /health and /ready
export FHIR_AXUM_MAX_IN_FLIGHT=512              # 503 + Retry-After above limit (`SV4.2`)
export FHIR_AXUM_BASE_URL=https://fhir.example.org # in Location and fullUrl (`SV2.21a`)
export FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true   # required for non-loopback HTTP bind (`SV4.4`)

# 2. Validate configuration, then start (db migrations stay in the store crates):
cargo run --manifest-path fhir-axum/Cargo.toml -- check
cargo run --manifest-path fhir-axum/Cargo.toml -- start

# 3. Authenticated REST workflow behind a TLS proxy (port/host per proxy):
curl -fsS -H "Authorization: Bearer $PASETO_TOKEN" https://fhir.example/r5/metadata
curl -fsS -X PUT \
  -H "Authorization: Bearer $PASETO_TOKEN" \
  -H "Content-Type: application/fhir+json" \
  -d '{"resourceType":"Patient","id":"pat-1","name":[{"family":"Muñoz"}]}' \
  https://fhir.example/r5/Patient/pat-1
# Conditional update with ETag from PUT response (`SV2.5`):
curl -fsS -X PUT \
  -H "Authorization: Bearer $PASETO_TOKEN" \
  -H "Content-Type: application/fhir+json" \
  -H 'If-Match: W/"1"' \
  -d '{"resourceType":"Patient","id":"pat-1","active":true,"name":[{"family":"Muñoz"}]}' \
  https://fhir.example/r5/Patient/pat-1
# Conditional read (`304 Not Modified`, `SV2.22`) and search:
curl -fsS -I -H "Authorization: Bearer $PASETO_TOKEN" -H 'If-None-Match: W/"2"' \
  https://fhir.example/r5/Patient/pat-1
curl -fsS -H "Authorization: Bearer $PASETO_TOKEN" \
  "https://fhir.example/r5/Patient?family=munoz"
```

An operator auditing the mounted database inspects disclosures and verifies the
cryptographic chain through the library on the same database file (`C0.18`):

```rust
let dir = std::env::temp_dir().join(format!("fhir-guide-4-{}", std::process::id()));
let db_path = dir.join("clinic.sqlite");
let store_handle = SqliteStore::open(&db_path, map.clone()).await?;
store_handle.init("r5-guide-v1").await?;
store_handle.put_audited(&patient, None, &audit).await?;

assert!(store_handle.verify_audit().await?.is_empty());
let history = store_handle.history("Patient", "example").await?;
assert_eq!(history.len(), 1);
let _ = std::fs::remove_dir_all(&dir);
```

**Limits beside capabilities:**

- `fhir-axum` authenticates callers and records actor attribution, but issues no
  `403` role or scope decisions (`SV1.4`, `SV2.4`).
- System `POST /{version}` `batch` and `transaction` Bundles return `501
  OperationOutcome` (`SV2.18`).
- Bulk Data `$export` runs per-type snapshot scans rather than one cross-type
  snapshot and refuses `_since` by name (`SV2.15`).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
