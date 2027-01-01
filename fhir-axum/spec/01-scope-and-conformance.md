# 1. Scope and conformance

## What this crate is

- **SV1.1** `fhir-axum` is a **FHIR® RESTful API server** over one of the
  database ports. It translates HTTP to store calls and store outcomes to HTTP.
  It MUST NOT implement storage semantics of its own.

  The distinction is the whole design. A version conflict is the store's
  `Conflict { expected, found }`; this crate's job is to turn that into `412`
  and not to decide when it happens. Where this crate starts *deciding* storage
  behaviour, two implementations of the same rule exist and will diverge.

- **SV1.2** It MUST mount exactly one store implementation per process, and MAY
  mount several FHIR versions of it. Today that store is `fhir-sqlite` and the
  versions are `r3`, `r4` and `r5`, selected by the `{version}` path segment.

- **SV1.2a** It MUST refuse to start when a map asset is not for the release its
  file name gives, or differs from the map the installed schema records. A
  schema that records no map is mounted with a warning. *Added 2026-12-07
  (audit **F-159**).*

- **SV1.2b** *(added 2026-12-31)* `fhir_axum-cli upgrade [r3] [r4] [r5]` MUST
  move an installed schema to the map in the asset directory, by the store's own
  `upgrade`; with no version named, every installed one that has a map there.
  It MUST tell the operator to back up first, and MUST refuse a change that
  drops a table or column unless `--allow-destructive` is given.
  `--reshred-moved` carries data that the new map keeps somewhere else
  (`O10.4c`). It MUST NOT create a database or install a schema. A refusal to
  serve or to install over a schema made from another map MUST name the command.
  Until then nothing that shipped could run the upgrade the server asked for.

- **SV1.3** The database ports MUST NOT depend on this crate, and MUST NOT
  acquire a web framework by depending on anything that does (`C0.17`,
  `C0.18`). A program wanting FHIR storage should not also acquire an HTTP
  stack.

## What it is not

- **SV1.4** It is **not** a FHIR facade over an arbitrary backend, not a
  validation service, and not an authorization server. Authentication is
  verified here (`SV3`); *authorization* — whether this principal may read this
  patient — is out of scope and MUST be stated as such wherever the trust
  boundary is documented.

## Terminology

- **SV1.11** *(added 2026-11-26)* This crate MAY also serve SNOMED CT®
  terminology operations (`SV2.20`) from one RF2 release loaded into memory
  at boot. That is not a second store and not a storage semantic: the
  terminology semantics are the `snomed-fhir` crate's (snomed-rust's
  `spec/11-fhir.md`), exactly as storage semantics are the store's
  (`SV1.1`), and this crate only translates HTTP to those calls and their
  outcomes back. The release is licensed content supplied by whoever
  deploys the server; this crate ships none, and none is committed here.

## Conformance levels

- **SV1.5** This crate conforms at exactly one of three levels. The level is a
  claim about what has been **verified**, not about what has been written — the
  same rule as `C0.8`, and for the same reason.

  | Level | Means |
  | --- | --- |
  | **Draft** | It builds and serves. Endpoint behaviour is untested or tested only against a mock. |
  | **Tested** | Every route in `SV2` is exercised against a real store, and the status-code distinctions in `SV2.4` are asserted individually. |
  | **Hardened** | Tested, plus `SV4`'s limits, and a live run under an adversarial client — oversized bodies, malformed tokens, aborted requests. |

- **SV1.6** The level MUST be justified by tests that **run**. A level claimed
  on the strength of code that exists is Draft.

  This mirrors `C0.9`, and it has already bitten once: `fhir-oracle` produced a
  full Oracle schema, installed it on a live engine, and stayed at Scaffold
  because the verification was a human at a terminal rather than a test
  (**F-51**). The same standard applies here.

- **SV1.7** **Current level: Tested.** `cargo test` runs the endpoint suite
  against a real SQLite database with a real installed schema — not a mock,
  because the thing worth testing is the join between the store's distinctions
  and HTTP's, and a mock asserts only that the test author understood it.

  Not Hardened: no adversarial run has been performed (`SV4.2` load shedding
  and `SV4.3`'s admin plane are both served).

## Honesty

- **SV1.8** Documentation MUST NOT describe a capability at a level above the
  crate's, and MUST NOT describe one it does not have at all (`C0.11`).

  This is not a hypothetical import from the database family. The port `book/`
  directories described a `fhir-<engine> serve` command for months; the
  CapabilityStatement this crate serves advertised a read-only server while the
  router accepted writes (**F-57**). Both were documentation-shaped defects with
  externally visible consequences.

- **SV1.9** Where a requirement here is unmet, the requirement MUST say so at
  its own id. A summary of gaps kept somewhere else goes stale; the id is what a
  reader cites and therefore where the truth has to live.

- **SV1.10** *(added 2026-08-10, with the second backend)* The storage
  backend is selected by **configuration at boot** — `FHIR_AXUM_BACKEND`,
  `sqlite` (default) or one of the engines below — never by Cargo
  feature, so a deployment changes engine without a rebuild. One backend
  per process; every mounted FHIR version is served by that backend. The
  HTTP surface MUST be backend-agnostic: the same requirements in this
  spec, the same status codes, the same distinctions (410/404, conflict,
  refusal-by-name), whichever engine is configured — verified end to end
  against a live server of each by `tests/live_backend.rs`, a separate binary
  because the choice is per process.

  | `FHIR_AXUM_BACKEND` | Connection | Transport policy (`O10.7`) |
  | --- | --- | --- |
  | `sqlite` | `FHIR_AXUM_DB` | a file, no connection |
  | `postgresql` | `FHIR_AXUM_PG_DSN` | `PGSSLMODE` |
  | `mysql` | `FHIR_AXUM_MYSQL_DSN` | `FHIR_MYSQL_SSL_MODE` |
  | `mariadb` | `FHIR_AXUM_MARIADB_DSN` | `FHIR_MARIADB_SSL_MODE` |
  | `mssql` | `FHIR_AXUM_MSSQL_DSN`, which names a database | in the DSN |
  | `oracle` | `FHIR_AXUM_ORACLE_CONNECT` | the deployment's (`SV1.10a`) |

  The last four were added 2026-12-25. Their map files are looked for under the
  same directory and naming as the others, `fhir-<engine>-relmap-<version>.json.gz`.
  Each connection setting (and each Oracle password in `SV1.10a`) MAY instead be
  supplied from a file via `<NAME>_FILE` so credentials stay out of container
  environments; setting both stops startup, and group/other-readable secret
  files are refused on Unix. `fhir_axum-init [r3] [r4] [r5]` uses the same
  backend configuration to install schemas idempotently.

- **SV1.10a** *(added 2026-12-25)* On Oracle each FHIR version is a user of its own
  (`db:M14.5`), so each has its own password, `FHIR_AXUM_ORACLE_R3_PASSWORD`,
  `…_R4_PASSWORD` and `…_R5_PASSWORD`. A version whose password is unset is not
  mounted; none set stops the start. The Oracle store does not decide on
  encryption (`db:M14.22`), so the start MUST log a warning that says so. Oracle
  Instant Client is needed where the server runs, and only with this backend.

- **SV1.10b** *(added 2026-12-25)* A store whose database is unreachable MUST
  answer before the request limit (`SV4.2`) ends the request, so that a client is
  told `503` (`SV2.4`) and not a request timeout (`408`/`504`), which on a write leaves the outcome open
  (`SV2.4a`). Tested by cutting the connection, on each engine but SQLite.

---

Part of the [fhir-axum specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
