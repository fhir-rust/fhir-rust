---
name: fhir-skill
description: Help someone use the fhir-rust monorepo as a dependency or as a learning resource - the `fhir` crate (FHIR® R2-R6 resources and datatypes as serde Rust types), the six relational database ports (fhir-postgresql, fhir-sqlite, fhir-mysql, fhir-mariadb, fhir-mssql, fhir-oracle), fhir-store, and the fhir-axum REST server - and explain FHIR concepts grounded in this repo. Use when a user asks how to build/parse/validate a FHIR resource in Rust, which crate or database port to choose, how to run the FHIR server, what a FHIR term means, or where this repo shows a concept. Not for changing this repository's own code - see fhir-rust-maintainer-skill for that.
---

# fhir-skill - using the fhir-rust crates and understanding FHIR

fhir-rust is a Rust monorepo for the HL7® FHIR® standard. Four families,
stacked one way (model knows nothing of databases; ports carry no HTTP):

| Family | Crate(s) | What it gives you |
| --- | --- | --- |
| Model | `fhir/` (+ `fhir-core`, `fhir-r2` ... `fhir-r6`) | Every resource, datatype, primitive newtype and code system as serde Rust types; one cargo feature per FHIR release |
| Persistence core | `fhir-store/` | Engine-agnostic audit chain, `Audit`/`AccessRecord`, shared result types. A library, NOT an HTTP server |
| Databases | `fhir-postgresql` (reference), `fhir-sqlite`, `fhir-mysql`, `fhir-mariadb`, `fhir-mssql`, `fhir-oracle` | FHIR stored as real relational tables (typed columns, child tables, constraints), read back losslessly |
| HTTP surface | `fhir-axum/` | A FHIR RESTful API server (Axum/Axa/Tokio) over a store; mounts `fhir-sqlite` (default) or any other port (`FHIR_AXUM_BACKEND=postgresql`, `mysql`, `mariadb`, `mssql`, `oracle`) |

## Pick a model release

`fhir` features: `r2`, `r3`, `r4`, `r4b`, `r5` (default), `r6` (in ballot, off by
default, can change), plus `client` (async REST client, pulls reqwest+tokio) and
`xml` (FHIR XML via quick-xml).

```toml
[dependencies]
fhir = { version = "5", features = ["r4"] }   # check crates.io / fhir/Cargo.toml for the current version
```

Each release is ~135k lines of generated Rust, so enable only what you use.
Decimal precision is always preserved (`serde_json/arbitrary_precision`).

## Common tasks (runnable examples in `fhir/examples/`)

```sh
cd fhir
cargo run --example build_patient        # builder API: Patient::builder()...build()
cargo run --example read_bundle
cargo run --example transaction_bundle
cargo run --example validate_resource
cargo run --example operation_outcome
cargo run --example extensions           # also: primitive_extensions, typed_references, code_systems
cargo run --example search_response
cargo run --example tutorial             # guided walkthrough
cargo run --example convert_release      # cross-release conversion (needs r-features; see the file header)
cargo run --example r4_patient --features r4   # also r3_patient, r4_and_r5_side_by_side
cargo run --example client_crud --features client
```

Builders: `Type::builder()` has a chainable setter per field; `build()` fails if a
required (`1..1`) field is missing. Fields with a required binding are code enums
wrapped in `Coded::Known(..)`.

## Databases

- Choose by the conformance matrix, not by the code looking plausible:
  `spec/databases/conformance-matrix.md`. PostgreSQL is the reference; others are
  "Store" level. Levels are defined in `spec/databases/00-conformance.md`.
- Guides: `doc/choosing-an-engine.md`, `doc/fhir-feature-support.md`,
  `doc/implementation-guides.md`, `doc/post-quantum-cryptography.md`,
  `doc/storage-model.md`, `doc/trust-boundary.md`,
  `doc/tutorial-01-getting-started.md`, `doc/tutorial-02-storage-model.md`,
  `doc/tutorial-03-querying-sql.md`, `doc/faq.md`.
- Each port has its own README and `book/`. SQLite is embeddable (no server); the
  others need a running engine - a port's `scripts/db.sh up` starts one in a
  container (e.g. `fhir-postgresql/scripts/db.sh`).
- A port is a library: no CLI, no HTTP. Operations include put/get/delete/
  history/vread/search/verify_audit/purge/log_access/upgrade.

## The HTTP server

`fhir-axum/README.md` and `fhir-axum/spec/index.md` (ids `SV1.x`-`SV4.x`) are the
truth. Settings are environment variables (`APP_ENV`, `PORT`, `BINDING`, `FHIR_AXUM_*`).
A non-loopback bind refuses to boot unless `FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true`
(plain HTTP behind a TLS-terminating proxy). `FHIR_AXUM_ADMIN_BIND` exposes
`/health`, `/ready`, `/metrics` on their own listener; `$export` uses
`FHIR_AXUM_EXPORT_DIR` / `FHIR_AXUM_EXPORT_TTL_SECS`.

## Key concepts (short)

If a question is about FHIR in general with no repo angle, answer from FHIR knowledge; if it is about contributing or how a port is implemented, hand off to `fhir-rust-maintainer-skill`.


Resource (Patient, Observation ...), datatype, primitive, Reference, extension /
modifierExtension, Bundle (batch/transaction/searchset), OperationOutcome,
CodeSystem/ValueSet binding strength (required bindings become Rust enums),
versions (R4 = 4.0.1, R4B = 4.3.0, R5 = 5.0.0). Standard: <https://hl7.org/fhir/>.
Deeper notes: [`references/concepts.md`](references/concepts.md) (resources, references, extensions, versioning, search), [`references/glossary.md`](references/glossary.md) (terms), and [`references/examples.md`](references/examples.md) (worked examples pointing at real files in this repo; prefer reading the linked file over a remembered snippet). The guided walkthroughs live in [`../doc/`](../doc/index.md), [`../fhir/doc/`](../fhir/doc/) and [`../fhir-axum/`](../fhir-axum/).

## Where the docs are

`README.md`, `spec/index.md` (root of all specs; `R4.x` collides between model and
database specs - cite as `model:R4.2` / `db:R4.2`), `fhir/README.md`,
`fhir/doc/`, `doc/`, `book/` inside `fhir/` and each port, `llms.txt`/`llms.json`.
Site: the `fhir-rust.github.io/` directory.

## Troubleshooting

- Compile is slow / huge: enable one release feature only.
- `build()` error: a required field is unset; check the resource's `1..1` fields.
- Port tests "pass" without a database: `cargo test` alone proves little; real
  behaviour needs the live engine (`scripts/db.sh up` then `scripts/db.sh test`).
- Server refuses to start on a public bind: set the TLS-upstream acknowledgement
  variable above, or bind to loopback.
- Status claims in a README or `tasks.md` may lag; trust the conformance matrix.
- Never put real patient data in fixtures, issues or logs.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven International and their use of these trademarks does not constitute an endorsement by HL7.
