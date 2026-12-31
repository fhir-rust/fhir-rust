# Examples

Short recipes against the API as it exists. Mostly `fhir-sqlite`, because it
needs no server; the shape is the same on every port.

The database ports have **no CLI and no server** (`C0.17`, `C0.18`), so every
example here is library code. The REST server is the separate crate
[`fhir-axum`](../fhir-axum/); [tutorial 7](tutorial-07-http-server.md) starts
it.

## Open a store

```rust
use std::sync::Arc;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;

let map   = Arc::new(RelMap::bundled("r5")?);   // compiled in (feature `r5`)
let store = SqliteStore::open("clinic.sqlite", map).await?;
store.init("r5-baseline").await?;
```

PostgreSQL:

<!-- not compiled: This one is `fhir-postgresql`, not `fhir-sqlite` like the rest of the page — a different crate and a different connect signature. -->
```rust,ignore
use fhir_postgresql_store::{Store, pg_config};

let cfg   = pg_config(Some("host=localhost user=you dbname=clinic"))?;
let store = Store::connect(cfg, map).await?;
store.init("r5-baseline").await?;
```

`Store::connect` reads the SSL policy from the environment (`PGSSLMODE`,
`PGSSLROOTCERT`). `verify-full` is the documented production setting (`O10.7`).

## Install only if not already installed

```rust
match store.installed_checksum().await? {
    Some(c) if c == want => { /* already there */ }
    Some(other) => anyhow::bail!("schema was installed from {other}, not {want}"),
    None => { store.init(want).await?; }
}
```

`init` does this itself (`G2.5`) — it no-ops on a matching checksum and refuses
on a mismatch rather than half-migrating. The explicit form is for when you want
to report the state rather than act on it. It is also what you need on an older
release of any port but `fhir-postgresql`: there `init` gained this behaviour
on 2026-12-10 (**F-166**; `fhir-sqlite` 0.6.12, `fhir-mysql` and
`fhir-mariadb` 0.6.10, `fhir-mssql` 0.6.11, `fhir-oracle` 0.6.9), and before
those versions a second `init` fails.

## Bulk load NDJSON

```rust
use std::io::BufRead;

let audit = fhir_sqlite_store::Audit::cli();
let file  = std::io::BufReader::new(std::fs::File::open("export.ndjson")?);

let (mut ok, mut failed) = (0u64, 0u64);
for (n, line) in file.lines().enumerate() {
    let line = line?;
    if line.trim().is_empty() { continue; }
    let resource: serde_json::Value = serde_json::from_str(&line)?;
    match store.put(&resource, &audit).await {
        Ok(_)  => ok += 1,
        Err(e) => { failed += 1; eprintln!("line {}: {e}", n + 1); }
    }
}
println!("{ok} loaded, {failed} failed");
if failed > 0 { std::process::exit(1); }
```

Report per-resource errors and exit non-zero. A load that swallows failures and
reports success is the same class of problem as a test that skips silently.

Each `put` is one transaction (`R4.4`). There is no batch mode that trades that
away.

## Round-trip without a database

Shred and reconstruct are pure functions over the map, so you can check fidelity
with no store at all:

<!-- not compiled: Continues the previous block; `resource` and `recon_in` come from there. -->
```rust,ignore
use fhir_sqlite_map::{shred, reconstruct};
use fhir_sqlite_map::reconstruct::ReconIn;

let rm  = map.resource("Patient").expect("Patient in map");
let out = shred(rm, &resource)?;
// … feed out's rows back in as a ReconIn …
let back = reconstruct(rm, &recon_in, Some("example"))?;
assert_eq!(back, resource);
```

This is what the corpus and property tests do (`T11.1`), and it is the fastest
way to check that a resource shape survives before involving an engine.

## Inspect what a resource shreds into

```rust
// `RelMap` has no `resource()` accessor and no `tables` field — the tables
// belong to each `ResourceMap`, which is what the shredder walks.
let rm = map.resources.get("Patient").expect("Patient is in the map");
let out = shred(rm, &patient)?;

// `ShredOut` is a flat `rows: Vec<Row>`, each row naming its table by index —
// not a per-table grouping. Extensions, deep spills and contained resources
// are separate vectors beside it.
let mut per_table = std::collections::BTreeMap::<u32, usize>::new();
for row in &out.rows {
    *per_table.entry(row.table).or_default() += 1;
}
for (table_idx, n) in per_table {
    println!("{} — {n} rows", rm.tables[table_idx as usize].name);
}
println!(
    "{} extension, {} deep, {} contained",
    out.ext.len(),
    out.deep.len(),
    out.contained.len()
);
```

Useful when a round-trip fails: the residue reported by reconstruction
(`R4.7`) tells you a row went unconsumed, and this tells you which table it
was in.

## Typed resources: the model and a store together

The stores take and return `serde_json::Value`. The [`fhir`](../fhir/) crate
is the same resources as Rust types. They meet at JSON:

```toml
fhir = "6"   # the R5 model by default
```

```rust
use fhir::r5::coded::Coded;
use fhir::r5::codes::AdministrativeGender;
use fhir::r5::resources::{Patient, Resource};
use fhir::r5::types::{HumanName, String as FhirString};
use fhir::r5::validate::Validate;

let typed = Patient {
    id: Some(FhirString("pat-1".to_string())),
    gender: Some(Coded::Known(AdministrativeGender::Female)),
    name: vec![HumanName {
        family: Some(FhirString("Ærø".to_string())),
        ..Default::default()
    }],
    ..Default::default()
};

// Check it before it is written. This catches what the store does not:
// a code outside a required value set (see below).
assert!(typed.is_valid());

// Serialize through `Resource`, which writes "resourceType". A bare
// `Patient` has none, and the store refuses it.
let resource = Resource::Patient(Box::new(typed));
store.put(&serde_json::to_value(&resource)?, &Audit::cli()).await?;

// And back to a type.
let json = store.get("Patient", "pat-1").await?.expect("just stored");
let back: Resource = serde_json::from_value(json)?;
assert_eq!(back, resource);
```

**Use the model to check bound codes.** Since the 2026-12-13 releases a store
refuses `"gender": "banana"` (**F-172**); earlier releases stored it, and a
binding the release cannot enumerate is still not checked (**F-176**). The
model reports it before you get that far:

```rust
use fhir::r5::resources::Patient;
use fhir::r5::validate::Validate;

let incoming: Patient = serde_json::from_str(
    r#"{"resourceType":"Patient","id":"b","gender":"banana"}"#,
)?;
for issue in incoming.validate() {
    println!("{}: {}", issue.path, issue.message);
}
// gender.code: code "banana" is not in the required value set
```

It does not report an id the FHIR® id syntax forbids, such as `a/b`:
`Patient.id` is a plain string in the model (`fhir/tasks.md` T50). The
stores refuse such an id on write since the 2026-12-12 releases (**F-173**).

Decimals keep their digits through both: `1.50` and a 48-digit value were
stored, read and re-typed unchanged. An exponent is respelled by the JSON
parser, not the store: `1.0E3` comes back as `1.0e+3`.

Run on 2026-12-11 against the crates in this repository (`fhir` 4.2.10,
`fhir-sqlite` 0.6.13 released 2026-12-13), and on every change since by
`scripts/check-tutorial-runs.sh`.

## Optimistic concurrency

```rust
// `get` returns the resource as it was written, with no `meta.versionId`
// added, so the version is read with the body, from one snapshot (`db:R4.5`).
let held = store.get_versioned("Patient", "example").await?.expect("exists");

let mut updated = held.resource.clone();
updated["active"] = serde_json::json!(false);

match store.put_audited(&updated, Some(held.version_id), &audit).await {
    Ok(out) => println!("now v{}", out.version_id),
    // There is no `is_conflict()`; the variant is matched directly.
    Err(StoreError::Conflict { expected, found }) => {
        println!("someone else wrote first: expected v{expected}, found v{found}");
    }
    Err(e) => return Err(e.into()),
}
```

`expected_version` is the precondition. N racing updates must produce exactly
one success and N−1 conflicts (`T11.6`).

## Conditional create

```rust
use fhir_sqlite_store::CondCreate;

let criteria = [("identifier".to_string(), "http://acme.org/mrn|12345".to_string())];
// The resource type is its own argument, and `Created` carries the whole
// `PutOutcome` rather than an id. The "too many matches" variant is
// `Multiple`, and it carries nothing — the count is not part of the 412.
match store
    .conditional_create_audited("Patient", &criteria, &patient, &audit)
    .await?
{
    CondCreate::Created(out) => println!("created {} at v{}", out.id, out.version_id),
    CondCreate::Existing(id) => println!("already there: {id}"),
    CondCreate::Multiple => println!("criteria match more than one — refusing"),
}
```

A conditional create never replaces (`H5.4e`). If nothing matches the criteria
but the id in the body is already stored, the call fails with
`StoreError::Conflict { expected: 0, found }` and writes nothing, so give each
new resource an id of its own. A deleted id is not "already stored": the
resource comes back at the next version, with its history kept. `fhir-sqlite`
0.6.12 and earlier wrote over a stored resource in the first case and answered
`Created` (**F-170**).

N racing conditional creates with identical criteria must produce exactly one
resource. `Multiple` is not an error to swallow: it means the criteria do not
identify a single record, and creating anyway would duplicate a patient.

All six ports have both operations.

## Search with paging

```rust
let params = [("name".to_string(), "smi".to_string())];

let mut offset = 0;
loop {
    let page = store.search("Patient", &params, 100, offset).await?;
    if page.is_empty() { break; }
    for id in &page { println!("{id}"); }
    offset += page.len() as i64;
}
```

For large result sets prefer `search_page`, which is cursor-based. Offset paging
re-scans, and the results shift under concurrent writes.

A cursor follows id order only (`P6.3a`): no sort or `_id` ascending takes ids after it, `_id` descending ids before it, and any other sort with a cursor is refused as unsupported, so page that sort by `offset`.

## Verify the audit chain

```rust
let breaks = store.verify_audit().await?;
if breaks.is_empty() {
    println!("all chains verify");
} else {
    for b in &breaks {
        println!("{}/{} v{} — break under {}", b.rtype, b.id, b.version_id, b.algorithm);
    }
    std::process::exit(1);
}
```

Each algorithm is reported separately (`M3.16a`), never reduced to one verdict,
so a reader can rely on whichever their regime recognises.

**A break is not the only interesting outcome.** A missing tag, a tag naming a
key this process does not hold, and a malformed tag are each reported as what
they are and are *not* tampering (`M3.16b`). Treating a key-distribution problem
as a forgery burns an incident response.

## Emit a checkpoint

> **`fhir-postgresql` and `fhir-sqlite`.** Both ports compute `chain_witness`
> over every active chain head (`M3.16c`); on the other four ports (`mysql`,
> `mariadb`, `mssql`, `oracle`) this is absent in the
> [conformance matrix](../spec/databases/conformance-matrix.md) (`• • — — — —`).

```rust
let witness = store.chain_witness().await?;
println!("{witness}");
```

Record it somewhere the database cannot reach (`M3.16c`). A chain missing its
most recent version verifies perfectly — only an off-box value catches that.

## Atomic multi-resource writes

```rust
use fhir_sqlite_store::{TxOp, TxOutcome};

let org = serde_json::json!({ "resourceType": "Organization", "id": "clinic-1", "name": "Harbor Clinic" });
let pat = serde_json::json!({
    "resourceType": "Patient",
    "id": "example",
    "managingOrganization": { "reference": "Organization/clinic-1" }
});
let outcomes = store
    .transact_audited(
        &[
            TxOp::Put { resource: org, expected: Some(0) },
            TxOp::Put { resource: pat, expected: None },
        ],
        &audit,
    )
    .await?;
assert!(matches!(outcomes.as_slice(), [TxOutcome::Put(_), TxOutcome::Put(_)]));
```

All entries execute inside one `BEGIN IMMEDIATE` write transaction: concurrent
readers observe either every write or none, and any conflict or validation error
rolls back the whole batch.

## Erasure

```rust
// The reason travels on the Audit, not as a separate argument.
let audit = Audit::cli().with_reason(Some("GDPR Art.17 request #4711".into()));
store.purge("Patient", "example", &audit).await?;
```

Removes history rows and leaves a tombstone recording who, what, when, why, and
which chain it terminated (`M3.18`). Emit a checkpoint immediately afterwards:
it is what separates a recorded intentional removal from the unrecorded kind.

## Several FHIR® versions in one process

```rust
async fn open(version: &str) -> anyhow::Result<SqliteStore> {
    // The map for each version ships inside the crate behind its own feature.
    let map = Arc::new(RelMap::bundled(version)?);
    let store = SqliteStore::open(format!("clinic-{version}.sqlite"), map).await?;
    store.init(&format!("{version}-baseline")).await?;
    Ok(store)
}

let (r5, r4, r3) = (open("r5").await?, open("r4").await?, open("r3").await?);
```

Only `r5` is compiled in by default. For the others, enable the crate's
features (`fhir-sqlite-store = { version = "0.7", features = ["r3", "r4"] }`);
without them `RelMap::bundled("r4")` returns an error naming the feature.

Versions are independent and never share a table (`S1.2`). SQLite gives each its
own file; PostgreSQL and SQL Server use schemas; MySQL and MariaDB use
databases.

## Advisory referential integrity

There are no cross-resource foreign keys (`M3.10`) — FHIR permits dangling
references. To find them, query:

```sql
SELECT o.id, o.subject_ref_type, o.subject_ref_id
  FROM observation o
  LEFT JOIN patient p ON p.id = o.subject_ref_id
 WHERE o.subject_ref_type = 'Patient'
   AND p.id IS NULL;
```

A report, not a constraint. Enforcing it would make load order matter and reject
real-world data.

## Check the fold

```rust
use fhir_sqlite_map::fold::fold;

assert_eq!(fold("Ærø"),      "aero");   // needs the L6 expansion
assert_eq!(fold("Muñoz"),    "munoz");  // NFD alone suffices
assert_eq!(fold("Straße"),   "strasse");
assert_eq!(fold(&fold("Ærø")), "aero"); // idempotent — L5
```

Identical on every port (`X15.4`). If you are debugging a search that should
match and does not, fold both sides by hand first — it is usually the answer.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
