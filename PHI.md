# PHI, privacy, and what this software does with patient data

**Plain-language answers for a privacy officer, a security reviewer, or anyone
filling in a vendor questionnaire.** It cites the normative sources rather than
restating them, so it cannot drift from them: the requirement table is
[`doc/trust-boundary.md`](doc/trust-boundary.md) (required by `PR12.8`), and the
regulation-to-requirement-to-evidence mapping is
[`spec/databases/13-compliance-mapping.md`](spec/databases/13-compliance-mapping.md).

**Status: pre-release.** Nothing here is certified by anyone, and no deployment
of this software is known to exist. See the last section before relying on any
of it.

## The short answers

| Question | Answer |
| --- | --- |
| Does this software send data anywhere? | **No.** It opens no network connection except to the database you configure. |
| Does it phone home, or collect telemetry or analytics? | **No.** There is no such code in the repository. |
| Does it embed or call an AI model? | **No.** See [`AI_STATEMENT.md`](AI_STATEMENT.md) §1. |
| Does it hold PHI? | In the database *you* run, in tables *you* created — and, if you run [`fhir-axum`](fhir-axum/) and use Bulk Data `$export`, in NDJSON files on its disk (see below). The libraries hold data in memory for the duration of a call. |
| Does it write PHI to logs? | **Not at default level** — `O10.2`, and `T11.7` tests it. |
| Does it record who accessed a record? | **Yes**, deliberately — and that record contains identifiers. See below. |
| Can I erase a patient? | **One resource at a time.** `purge` (`M3.18`, mapped to GDPR Art. 17) removes one resource type + id — its live row and its history — and leaves a tombstone saying who erased it, when and why. It does not follow references: the patient's Observations, Encounters and so on are separate resources you must find and purge yourself. Access-log rows naming the id, backups, replicas, WAL archives and `$export` files are untouched, and erased bytes can stay on disk for a time. Deciding what a patient's record *is*, consent, and patient-context access (e.g. SMART scopes) belong to your deployment. See [Erasure](#erasure-what-purge-does-and-does-not-reach). |
| Is the database connection encrypted? | **Verifying by default on PostgreSQL, MySQL, MariaDB, and SQL Server** — `O10.7` satisfied on all four (SQL Server since **F-67** closed 2026-08-29). SQLite has no connection; Oracle's transport security is undecided (`M14.22`). |
| Is it a medical device? | **No**, and it cannot make your deployment compliant. See "What this is not". |
| Who do I contact? | [`SECURITY.md`](SECURITY.md) for anything sensitive; [`MAINTAINERS.md`](MAINTAINERS.md) otherwise. |

## What the software is

Four families, and their PHI posture genuinely differs:

| Family | What it is | PHI posture |
| --- | --- | --- |
| [`fhir/`](fhir/) — the model | FHIR® resources as Rust types | **Touches no database and performs no I/O at all.** It parses and serializes values you hand it. If PHI passes through it, that is your program's memory, not a store. |
| [`fhir-store/`](fhir-store/) — the persistence core | audit chain, attribution and disclosure record types | Links no driver and opens no socket. It defines the shapes; it does not move data. |
| `fhir-<engine>/` — the six database ports | shred resources into relational tables in **your** database | The only family that stores anything. It connects to one database, the one whose DSN you supply. |
| [`fhir-axum/`](fhir-axum/) — the HTTP surface | a FHIR REST API over one store | Accepts network connections. This is the only component that listens on a socket, and the only one with an authentication story. |

## Exported files (`fhir-axum` `$export`)

A Bulk Data export is the largest disclosure this software makes, and it is
written to disk: one NDJSON file per resource type, under
`FHIR_AXUM_EXPORT_DIR/<job-id>/` (default: `<FHIR_AXUM_DB>.exports/`, beside
the database file). Every file fetch is disclosure-logged, the file and each
resource in it (`SV3.12`).

- **Lifetime.** A job and its files are deleted `FHIR_AXUM_EXPORT_TTL_SECS`
  after the job ends, completed or failed (default 3600), by a sweep that runs
  every `min(TTL, 60 s)`, and on `DELETE` of the status URL. A running job does
  not expire.
- **Restarts.** The job registry is in memory. At boot, every job directory
  (a UUID-named subdirectory) left by a previous process is deleted, since no
  status URL can reach it any more. Other names in that directory are never
  touched.
- **What you must still do.** The directory is yours: put it on encrypted
  storage with the database's access controls, and keep it out of backups
  (or apply the same retention to them) — files copied out of it before the
  sweep are beyond this software's reach.

## Erasure: what `purge` does and does not reach

`store.purge(rtype, id, &audit)` (`M3.18` — a Rust `Store` method; there is no CLI crate, `C0.18`) deletes that resource's live
row and every history row, and writes one tombstone recording who purged
what, when, why, and the chain it terminated, so the audit chain shows a
deliberate hole rather than a silent one. It is scoped to exactly one
resource:

- **Not a patient's whole record.** A Patient's Observations, Conditions,
  Encounters, DocumentReferences and so on are separate resources. Finding
  them (for example by searching each type on `patient=`/`subject=`) and
  deciding which to erase is a disposition decision for your deployment.
- **Not the access log.** Disclosure rows (`PR12.5`) naming the id stay;
  their retention is yours (see above).
- **Not copies.** Backups, replicas, WAL or binary-log archives, and
  `$export` files still hold the data until they age out or you remove it.
- **Not always the bytes on disk.** A database marks deleted rows as free space
  and overwrites them later. SQLite overwrites them during the purge
  (`fhir-sqlite M14.36`), but a file written by an earlier release needs one
  `VACUUM`. PostgreSQL keeps them until `VACUUM` and page reuse; MySQL, MariaDB,
  SQL Server and Oracle keep them in free pages, undo and logs until those are
  reused. Encrypt the storage, and destroy the key when you retire it.
- **Not policy.** Consent, legal holds, and patient-context access control
  (who may read *this* patient, e.g. SMART scopes) are outside these
  libraries; `fhir-axum` authenticates callers but does not authorize them
  (`SV3.10`).

Have your privacy lead verify the result against reads, searches with
`_include`, history and exports before relying on it.

## What it does *not* do

This is the honest core of the document, and it is lifted from the
[trust boundary](doc/trust-boundary.md)'s right-hand column. Your deployment
must provide every one of these:

- **Authentication.** The six libraries do not authenticate. They take an
  identity you supply and record it. (`fhir-axum` is different — it verifies a
  PASETO v4.public token on every request and refuses to boot without an issuer
  public key. Even there, only *authentication* is provided.)
- **Authorization.** Nothing here evaluates whether a principal *may* see what
  it asked for. This includes SMART on FHIR scopes, compartments, consent
  evaluation, and `meta.security` label enforcement. The store records that a
  read happened; it does not decide whether it should have.
- **Terminology validation.** A code bound `required` is checked on write
  against the literal list of codes the generator extracted, where the release
  enumerates one: `"gender": "banana"` is refused (`M3.7a`, `V9.4b`, since
  the 2026-12-13 releases; **F-172**), and since 0.9.0 inside a `contained`
  resource too. Bindings the release cannot enumerate, inline resources such as
  `Bundle.entry.resource`, and anything
  written to the tables without the library are not checked (**F-176**). No value set is
  expanded, no subsumption computed, no `$validate-code` performed at write
  validation (`V9.4`). Separately, [`fhir-axum`](fhir-axum/) optionally serves
  read-only `$lookup`, `$subsumes`, and `$expand` terminology operations when
  configured (`SV2.20`).
- **Profile and implementation-guide conformance.** Structural validation only
  (`V9.1`).
- **Rate limiting, TLS termination for your clients, log retention and review,
  and key custody.**

## What it does do, that a reviewer needs to know about

**It records identities, by design.** This is a feature answering HIPAA
§164.312(b), and it has a privacy consequence worth stating plainly:

- **Attribution on every write** (`M3.15`, `PR12.4`) — who acted.
- **Disclosure logging** (`PR12.5`) — who saw what. `fhir-axum` logs every
  read before it answers, with a record for each resource that a search, a
  history or an export file returns (`SV3.12`). A program that uses a library directly must call
  `log_access` itself: `get`, `search`, `history` and `vread` do not log on
  their own (**F-169**).

So the audit tables contain identifiers for the *users* of the system, alongside
references to the resources they touched. Treat those tables as sensitive: they
are a record of clinical access, and their retention, review and erasure are
your deployment's responsibility.

There is **no default attribution** (`PR12.3a`). You pass an `Audit` value, and
`actor_source` records which kind — a perimeter assertion, a CLI action, or
explicitly unattributed. Passing `unattributed()` is legitimate; it just shows
up in the record as what it is.

**It maintains a tamper-evident history chain** (`M3.16`–`M3.16e`), and the
[trust boundary](doc/trust-boundary.md) states narrowly what that does and does
not achieve — unkeyed it detects careless modification and supports an external
witness; it does not stop an informed attacker with write access, and a keyed
chain only helps if the key lives somewhere that attacker does not. A chain
missing its most recent version verifies perfectly, which is why the off-box
checkpoint matters.

## Regulatory framing

- **HIPAA.** [§13](spec/databases/13-compliance-mapping.md) maps §164.312(b)
  audit controls, §164.312(c) integrity, §164.312(e) transmission security and
  §164.502 minimum necessary to numbered requirements and to the tests that
  evidence them.
- **GDPR.** Art. 17 erasure (`M3.18`), Art. 30 records of processing
  (`PR12.5`, `PR12.7`), Art. 32 security of processing (`O10.7`, `O10.8`,
  `O10.10`).
- **IEC 62304.** The specification-to-tasks-to-test traceability is the
  lifecycle evidence; the [conformance matrix](spec/databases/conformance-matrix.md)
  is where it is recorded.

**These are components, not certified systems.** §13 puts it in the form this
project uses, and it is the sentence to quote back to anyone who reads more into
the table than it says:

> They cannot make a deployment compliant, but they must not be the reason a
> deployment cannot be.

Whether a *deployment* meets an obligation depends on the perimeter, the
operating procedures, and the evidence retained — none of which a library
provides.

**Not a medical device.** These libraries store, transfer and retrieve records.
A downstream integrator who gives their product a medical purpose brings *their*
product into scope; that classification is theirs to make.

## Development data

No patient data, no personally identifiable health information, and no customer
data exists anywhere in this repository — not in source, not in fixtures, not in
CI. Test data comes from the example resources published inside the official
FHIR specification packages, which are modelling artifacts rather than records
about people. This is a structural property you can check against the tree.

## Known limits that bear on this document

Stated here so you find them from this page rather than from an audit:

- **`fhir-mssql` carried four TLS advisories** that reached the shipping
  crate through its driver stack — **F-67**, formerly the only **High**
  finding in the [audit register](spec/databases/audit.md). The project
  accepted this risk formally 2026-08-28 after investigating and pricing
  three alternatives and finding none viable (full account: `M14.34`,
  `fhir-mssql/spec/14-mssql-dialect.md`), then resolved it outright the next
  day by switching the driver from `tiberius` to `mssql`, a fork maintained
  to carry the fixes forward — none of the four advisories remain in the
  dependency tree. **F-67 is closed.**
- **No Inferno run has ever been performed** against `fhir-axum`, so
  ONC/HTI FHIR conformance and Bulk Data are recorded as *partly* satisfied in
  §13 rather than as met.
- **Test depth is uneven.** Redaction and concurrency suites now exist across
  all six ports: five are live-verified, while `fhir-oracle` runs offline
  shred/search redaction tests unconditionally, has live-verified `R4.5`
  snapshot reads (`M14.19`), and awaits a live Oracle 26ai Free run for its
  `H5.4` racing-writer concurrency test (`oracle_store.rs`) and live
  driver-trace redaction test (`redaction.rs`). Standalone `audit.rs` and
  `chain_portability.rs` suites live in `fhir-postgresql`, while
  `fhir-sqlite` (`sqlite_store.rs`) also exercises the full `T11.8` suite
  (per-algorithm tamper isolation, `chain_witness` truncation detection, and
  `resign_history`), `fhir-mssql` (`store_paths.rs`) asserts per-algorithm
  tamper isolation across all three signals, and every port's live suite
  exercises `verify_audit`. Where the conformance matrix shows `?`, the code is
  shared from a port where it passes and nothing tests it live there yet.
- **Verification depth varies by port.** Five of six sit below Reference level
  (`C0.8`). The [conformance matrix](spec/databases/conformance-matrix.md) is
  the only document in this repository that distinguishes them, and step 4 of
  §13's audit procedure — check the matrix for the port you are actually
  deploying — is the step that gets skipped.
- **Commits before 2026-08-27 are unsigned.** Commit and tag signing with the
  maintainer's SSH Ed25519 key
  ([`.github/jph-code-signing.pub`](.github/jph-code-signing.pub)) started
  2026-08-27; the 104 earlier commits carry no signature and history is not
  rewritten to add one (see [`MAINTAINERS.md`](MAINTAINERS.md)).

## If you are filling in a questionnaire

Cite this file for the posture, [`doc/trust-boundary.md`](doc/trust-boundary.md)
for the requirement-level table, §13 for the regulation mapping, and the
[conformance matrix](spec/databases/conformance-matrix.md) for what your
specific port has been shown to do. If a question has no answer in those four,
ask — an unanswered question is more useful to this project than a guessed one.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
