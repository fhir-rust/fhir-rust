# fhir-sqlite — FHIR® in SQLite, relationally

[![CI](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-sqlite-ci.yml/badge.svg?branch=main)](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-sqlite-ci.yml)

Store [FHIR](https://hl7.org/fhir/) resources in SQLite as **real relational
tables** — typed columns, child tables, and foreign keys — not JSON blobs. Get them back losslessly.

No server, no daemon, one file per FHIR version. The SQLite engine is
**bundled** rather than linked from the host, so the schema runs against a
pinned version rather than whatever the machine happens to ship.

- **Given a FHIR resource**, `fhir-sqlite` shreds it into normalized tables
  generated from the FHIR specification itself.
- **Given a type and id**, it reconstructs the identical resource from those
  tables — decimal precision, partial dates, and array order included.

Supported FHIR versions: **R5 (5.0.0, default), R4 (4.0.1), R3 (3.0.2)**, each
with its own generated schema in its own database file.

> **Status: Store level, pre-release.** The generator, the shred/reconstruct
> engine, the SQLite store, search, history, and the audit chain work.
>
> The suite needs no server and no environment variables, so it always runs:
> 43 tests covering round-trip by column type, concurrency, redaction, search,
> history, and the audit chain. Writing the concurrency and redaction suites
> found four real defects, three of them High — see **F-20** to **F-23** in the
> [audit register](../spec/databases/audit.md). Notably, `Patient.active` did not survive
> a round trip, and nothing in 27 passing tests noticed, because every fixture
> was built from strings.
>
> **Not yet:** store-level `export` is unimplemented (`fhir-axum` serves async Bulk
> Data `$export`). `transact` / `transact_audited` (atomic multi-operation
> bundles inside `BEGIN IMMEDIATE`), `chain_witness` (`M3.16c`),
> `resign_history` (`M3.16d`), and the full `T11.8` audit assertions
> (per-algorithm tamper detection, truncated-chain-vs-witness, and key
> retirement) are now implemented and verified. Read the
> [conformance matrix](../spec/databases/conformance-matrix.md) before deploying.
>
> Normative behaviour: the shared [core spec](../spec/databases/index.md) plus this port's
> [dialect annex](spec/14-sqlite-dialect.md).

## Why relational

JSON storage makes writing FHIR easy and querying it painful. Normalized
storage inverts that trade, and for a production clinical system the trade is
right:

- **Integrity the database enforces** — typed columns, keys between a resource
  and its child rows, reference columns that can be joined. The schema has no
  `CHECK` constraints for choice elements or required value-set bindings
  (**F-167**, **F-176**); since this release, bound codes such as `gender` are
  checked on write against the code lists the release enumerates (**F-172**).
- **SQL that reads like the domain** — `SELECT family FROM patient_name`, no
  `->>'…'` path spelunking.
- **Search that is just SQL** — FHIR search parameters compile to indexed
  predicates on ordinary columns.

## Quick start

This is a **library**, not a CLI. There is no `fhir-sqlite` binary and no
server crate in this workspace.

To see it work before writing anything, run the example from this
directory. It needs only Rust; SQLite is compiled in.

```sh
cargo run -p fhir-sqlite-store --example quickstart
```

It stores a patient, reads it back, searches, is refused an invalid date,
updates, and verifies the history chain, asserting each step
([source](crates/fhir-sqlite-store/examples/quickstart.rs)).

```toml
[dependencies]
fhir-sqlite-map   = { path = "crates/fhir-sqlite-map" }
fhir-sqlite-store = { path = "crates/fhir-sqlite-store" }
tokio      = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

```rust
use std::sync::Arc;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The relational map ships as a committed asset — no FHIR packages needed.
        let map = Arc::new(RelMap::bundled("r5")?);   // compiled in (feature `r5`)

    let store = SqliteStore::open("clinic.sqlite", map).await?;
    store.init("r5-baseline").await?;        // ~7,400 tables, one transaction

    let patient = serde_json::json!({
        "resourceType": "Patient",
        "id": "example",
        "name": [{ "family": "Ærø", "given": ["Anna"] }],
        "birthDate": "1974-12"               // a partial date, preserved verbatim
    });

    store.put(&patient, &Audit::cli()).await?;

    let back = store.get("Patient", "example").await?.unwrap();
    assert_eq!(back, patient);               // losslessly, including "1974-12"

    // Accent- and case-insensitive by construction: "aero" finds "Ærø".
    let hits = store.search("Patient", &[("name".into(), "aero".into())], 50, 0).await?;
    println!("{hits:?}");
    Ok(())
}
```

Then query it as what it is:

```sql
SELECT n.family, count(o.id) AS observations
  FROM patient p
  JOIN patient_name n ON n.rid = p.id AND n.ords = '{1}'
  LEFT JOIN observation o
    ON o.subject_ref_type = 'Patient' AND o.subject_ref_id = p.id
 GROUP BY n.family
 ORDER BY observations DESC;
```

Every child table addresses its rows with `rid` (the resource id) and `ords`
(the 1-based index path through repeating elements), so arbitrarily nested —
even recursive — structure stays joinable.

## The API

| Operation | Notes |
| --- | --- |
| `SqliteStore::open(path, map)` | one file per FHIR version |
| `init(checksum)` | idempotent from 0.6.12 (**F-166**); refuses a different artifact |
| `put`, `put_audited` | one transaction per resource |
| `get`, `vread`, `history` | |
| `delete`, `delete_audited` | soft: history survives |
| `search`, `search_full`, `search_page` | cursor paging |
| `conditional_create_audited`, `conditional_delete_audited` | |
| `verify_audit`, `log_access`, `emit_checkpoint`, `chain_witness`, `resign_history` | |
| `purge` | GDPR Art. 17 erasure, leaves a tombstone |
| `transact`, `transact_audited` | atomic multi-op bundle in one `BEGIN IMMEDIATE` |
| `upgrade`, `backfill_norm` | additive diff applies; dropping needs `--allow-destructive` |
| `export` | unimplemented at the store layer (`fhir-axum` serves `$export`) |

## What is specific to SQLite

Full detail in the [dialect annex](spec/14-sqlite-dialect.md); the highlights:

- **`Numeric`, `Date`, `Timestamptz`, and `Jsonb` are all `TEXT`.** A decimal
  cannot be `REAL`, because binary floating point cannot hold `1.50` distinctly
  from `1.5`, and round-trip fidelity is the invariant the project exists to
  keep. Dates are fixed-width ISO-8601, normalized in Rust so lexicographic
  order equals chronological order.
- **`ords` is `TEXT`**, holding the same array literal every other port stores.
  The database never orders, compares, or subscripts it, so a text image
  suffices — but PostgreSQL's `ords[1] = 1` subscript idiom does **not** work
  here. Use `ords LIKE '{1,%'`.
- **The engine is bundled and pinned**, because the generated DDL depends on
  version-specific behaviour and "works on mine" is not a trade this project
  can afford.
- **No TLS, because there is no connection.** The obligation is at rest: file
  permissions and storage encryption are the deployment's to set.
- **An upgrade needs a database `init` recorded the map asset into.** That began
  with this revision; a database installed earlier has nothing to diff against,
  so `upgrade` refuses it by name and the migration is still a reload. There is
  no way around it — the old map was never written down, and inferring it from
  the installed schema would be guessing where guessing wrong corrupts data.

### `transact_audited` is atomic across every operation

A FHIR® transaction Bundle is atomic by definition, so a compensating unwind
was never acceptable: readers between operations would observe a half-applied
bundle, and a process dying mid-unwind would leave partial state permanently.
`transact` and `transact_audited` prepare each entry before taking the write
lock and then run every guard check, `put`, and `delete` sequentially inside a
single `BEGIN IMMEDIATE` transaction — any `Conflict`, `ShredError`, or
`Unsupported` error rolls back the entire batch on drop.

## Production posture

Transactional writes, version history and an audit envelope on every resource,
a tamper-evident hash chain under SHA-256 **and** SHA3-256, disclosure logging,
append-only history enforced by a trigger, and erasure that leaves a verifiable
tombstone.

`fhir-sqlite` handles PHI. It does **not** authenticate or authorize — that is
the deployment's perimeter — but it does record who acted, on every write and
every read. See the [trust boundary](../doc/trust-boundary.md) for the full
table of what is guaranteed here and what you must provide.

## Documentation

- **[The book](book/src/SUMMARY.md)** — getting started, storage model,
  querying, search, operations, architecture.
- [`spec/index.md`](spec/index.md) — this port's spec index and departures; the
  normative core is shared at [`../spec/`](../spec/databases/index.md).
- [`../doc/`](../doc/index.md) — monorepo tutorials and examples.
- [`../spec/conformance-matrix.md`](../spec/databases/conformance-matrix.md) — what this
  port actually satisfies.
- [`plan.md`](plan.md) · [`tasks.md`](tasks.md) · [`CHANGELOG.md`](CHANGELOG.md)
- [`doc/benchmarks.md`](doc/benchmarks.md) · [`doc/ci.md`](doc/ci.md)

## License

`MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0` —
your choice of any one of the seven; the reasoning and full texts are in
the repository's [LICENSE.md](../LICENSE.md) and [LICENSES/](../LICENSES/).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
