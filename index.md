# fhir-rust — documentation index

Every entry point in the repository, in one place. If you know what you want,
this is the fastest route; if you do not, start with
[`README.md`](README.md).

The repository holds four families: the **model** crate ([`fhir/`](fhir/)), the
**persistence core** ([`fhir-store/`](fhir-store/)), the six **database** ports
(`fhir-<engine>/`), and the **HTTP surface** ([`fhir-axum/`](fhir-axum/)). Most
of this page is about the database ports, which are the largest; the other three
have their own sections at the end. [`spec/index.md`](spec/index.md) is the root of every specification and
says which one governs which code.

## By what you are doing

### Evaluating

| | |
| --- | --- |
| [README](README.md) | what this is, in five minutes |
| [Choosing an engine](doc/choosing-an-engine.md) | which of the six, and what each costs |
| [Conformance matrix](spec/databases/conformance-matrix.md) | what each port actually satisfies today |
| [FHIR® feature support](doc/fhir-feature-support.md) | which interactions, search parameters, modifiers, and operations are served today |
| [The storage model](doc/storage-model.md) | how a FHIR® resource becomes tables |
| [Trust boundary](doc/trust-boundary.md) | what is guaranteed, what your deployment must add |
| [Post-quantum cryptography](doc/post-quantum-cryptography.md) | hybrid TLS (`X25519MLKEM768`) inventory and crypto status |
| [Containerization with Podman](doc/containerization-with-podman.md) | rootless Podman FROM scratch image, secret mounts, zot publishing, and independence test record |
| [PHI.md](PHI.md) | the same question in plain language, for a privacy or security review |
| [FAQ](doc/faq.md) | the questions that come up first |

### Building something

| | |
| --- | --- |
| [Tutorial 1 — first store](doc/tutorial-01-getting-started.md) | install a schema, write and read a resource |
| [Tutorial 2 — the schema](doc/tutorial-02-storage-model.md) | base tables, child tables, `ords`, extensions |
| [Tutorial 3 — SQL](doc/tutorial-03-querying-sql.md) | query the relational schema directly |
| [Tutorial 4 — FHIR search](doc/tutorial-04-search.md) | search parameters, modifiers, the fold |
| [Tutorial 5 — history and audit](doc/tutorial-05-history-and-audit.md) | versions, attribution, the hash chain |
| [Tutorial 6 — porting](doc/tutorial-06-porting.md) | adding a seventh database |
| [Tutorial 7 — HTTP](doc/tutorial-07-http-server.md) | a token, `fhir-axum`, and the first request |
| [Implementation guides](doc/implementation-guides.md) | end-to-end tasks: Patient search, history and `If-Match`, audit and `purge`, running `fhir-axum` |
| [Examples](doc/examples.md) | short, runnable recipes |

### Using an AI agent

| | |
| --- | --- |
| [`llms.txt`](llms.txt) · [`llms.json`](llms.json) | curated map of the repo for AI tools, plain text / structured — [spec](spec/llms-json-and-llms-txt/index.md) |
| [`fhir-skill/`](fhir-skill/SKILL.md) | agent skill: FHIR® concepts, terminology, examples — for end users |
| [`fhir-rust-maintainer-skill/`](fhir-rust-maintainer-skill/SKILL.md) | agent skill: checklists and commands for maintaining this repository |
| [fhir-rust.github.io/llms.txt](https://fhir-rust.github.io/llms.txt) | the same map, generated with links that resolve on that domain instead of this repository's paths |

### Contributing

| | |
| --- | --- |
| [CONTRIBUTING.md](CONTRIBUTING.md) | ways to help, then the five rules and the green gate |
| [RFC.md](RFC.md) | open questions, and the kind of feedback that helps |
| [AGENTS.md](AGENTS.md) | how to work here — start here |
| [GOVERNANCE.md](GOVERNANCE.md) | who decides what, recorded where, and how to disagree |
| [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) | conduct, including the claim-accuracy clause |
| [SECURITY.md](SECURITY.md) | reporting a vulnerability |
| [Topic guides](agents/index.md) | spec workflow, rust, testing, databases, docs, security, release |
| [CLAUDE.md](CLAUDE.md) | agent-specific notes and traps |
| [Audit findings](spec/databases/audit.md) | what is currently broken, with evidence |

### Promoting and outreach

| | |
| --- | --- |
| [Outreach](help/outreach/index.md) | the channels, the claims register, and the seven assets that gate any of it |

### Implementing or auditing

| | |
| --- | --- |
| [Specification root](spec/index.md) | all four families, precedence, id namespaces |
| [Publishing readiness](spec/publishing.md) | how the crates reach crates.io — a documented laptop step, by decision |
| [Trusted Publishing](spec/trusted-publishing/index.md) | why not yet, checked against each forge's actual support rather than assumed |
| [Database core](spec/databases/index.md) | the normative core, sections 0–16 |
| [Post-quantum cryptography guidance](spec/post-quantum-cryptography/index.md) | cross-family PQC standards, inventory rules, and migration order |
| [Containerization with Podman](spec/containerization-with-podman/index.md) | rootless Podman, Containerfile, SHA-256 digest pinning, and supply-chain independence rules |
| [Compliance mapping](spec/databases/13-compliance-mapping.md) | regulation → requirement → evidence |
| [Conformance matrix](spec/databases/conformance-matrix.md) | per-port status |

## The database specification

One copy, shared by all six ports. Requirement ids are permanent (`C0.5`).

| | Section | Prefix | Subject |
| --- | --- | --- | --- |
| 0 | [Conformance](spec/databases/00-conformance.md) | `C0.x` | keywords, id grammar, levels, retired sections |
| 1 | [Scope](spec/databases/01-scope.md) | `S1.x` | FHIR versions, resource coverage, engine floors |
| 2 | [Schema generation](spec/databases/02-schema-generation.md) | `G2.x` | determinism, identifiers, install |
| 3 | [Storage model](spec/databases/03-storage-model.md) | `M3.x` | tables, types, extensions, audit, hash chain |
| 4 | [Shredding and reconstruction](spec/databases/04-shredding-and-reconstruction.md) | `R4.x` | lossless round-trip, snapshot reads |
| 5 | [Versioning and history](spec/databases/05-versioning-and-history.md) | `H5.x` | versions, soft delete, vread |
| 6 | [Search](spec/databases/06-search.md) | `P6.x` | parameters, folding, indexes, bounded cost |
| 7 | — | — | *retired: REST API* |
| 8 | — | — | *retired: CLI* |
| 9 | [Validation](spec/databases/09-validation.md) | `V9.x` | structural, strict, terminology gap |
| 10 | [Operations](spec/databases/10-operations.md) | `O10.x` | logging, migrations, TLS, supply chain |
| 11 | [Conformance testing](spec/databases/11-conformance-testing.md) | `T11.x` | what must be tested, and how honestly |
| 12 | [Trust, principal, audit](spec/databases/12-trust-principal-and-audit.md) | `PR12.x` | attribution, disclosure logging |
| 13 | [Compliance mapping](spec/databases/13-compliance-mapping.md) | — | HIPAA, GDPR, ONC, IEC 62304 |
| 14 | *per port* | `M14.x` | that engine's departures |
| 15 | [Portability and dialects](spec/databases/15-portability-and-dialects.md) | `X15.x` | what is shared, what an annex must say |
| 16 | [Repository and release](spec/databases/16-repository-and-release.md) | `W16.x` | layout, SSOT, versioning |
| — | [Locale and accent folding](spec/databases/locale-accent-folding.md) | `L1`–`L16` | the fold, normatively |
| — | [Search adjuncts](spec/databases/unbounded-string-search-must-have-bounded-adjunct-and-checksum-adjunct.md) | `U1`–`U13` | bounded and checksum adjuncts for any unindexable search target |

Non-normative companions: [conformance matrix](spec/databases/conformance-matrix.md) ·
[audit findings](spec/databases/audit.md).

`R4.x` is the one prefix this specification shares with the model crate's, where
it means something unrelated. [`spec/index.md`](spec/index.md#the-r4-collision--read-this-before-citing-r4x)
has the disambiguation rule.

## The ports

Each has its own index, dialect annex, book, and work breakdown.

| Port | Spec | Guide | Book | Plan | Tasks |
| --- | --- | --- | --- | --- | --- |
| `fhir-postgresql` | [spec](fhir-postgresql/spec/index.md) · [annex](fhir-postgresql/spec/14-postgresql-dialect.md) | [AGENTS](fhir-postgresql/AGENTS.md) | [book](fhir-postgresql/book/src/SUMMARY.md) | [plan](fhir-postgresql/plan.md) | [tasks](fhir-postgresql/tasks.md) |
| `fhir-sqlite` | [spec](fhir-sqlite/spec/index.md) · [annex](fhir-sqlite/spec/14-sqlite-dialect.md) | [AGENTS](fhir-sqlite/AGENTS.md) | [book](fhir-sqlite/book/src/SUMMARY.md) | [plan](fhir-sqlite/plan.md) | [tasks](fhir-sqlite/tasks.md) |
| `fhir-mysql` | [spec](fhir-mysql/spec/index.md) · [annex](fhir-mysql/spec/14-mysql-dialect.md) | [AGENTS](fhir-mysql/AGENTS.md) | [book](fhir-mysql/book/src/SUMMARY.md) | [plan](fhir-mysql/plan.md) | [tasks](fhir-mysql/tasks.md) |
| `fhir-mariadb` | [spec](fhir-mariadb/spec/index.md) · [annex](fhir-mariadb/spec/14-mariadb-dialect.md) | [AGENTS](fhir-mariadb/AGENTS.md) | [book](fhir-mariadb/book/src/SUMMARY.md) | [plan](fhir-mariadb/plan.md) | [tasks](fhir-mariadb/tasks.md) |
| `fhir-mssql` | [spec](fhir-mssql/spec/index.md) · [annex](fhir-mssql/spec/14-mssql-dialect.md) | [AGENTS](fhir-mssql/AGENTS.md) | [book](fhir-mssql/book/src/SUMMARY.md) | [plan](fhir-mssql/plan.md) | [tasks](fhir-mssql/tasks.md) |
| `fhir-oracle` | [spec](fhir-oracle/spec/index.md) · [annex](fhir-oracle/spec/14-oracle-dialect.md) | [AGENTS](fhir-oracle/AGENTS.md) | [book](fhir-oracle/book/src/SUMMARY.md) | [plan](fhir-oracle/plan.md) | [tasks](fhir-oracle/tasks.md) |

All six annexes are now real — the MSSQL and Oracle ones were the MySQL annex
with three lines changed until 2026-07-31, and both were rewritten from the
`X15.6` checklist ([`audit.md`](spec/databases/audit.md) **F-16**). All six were
ratified on 2026-12-16 (`X15.9`) against live-verified engine behavior.

## The model crate

[`fhir/`](fhir/) — the FHIR data model and the generator that produces it from
the official specification JSON. No database, no I/O; the database ports do not
depend on it.

| | |
| --- | --- |
| [README](fhir/README.md) | what it is, and how to depend on it |
| [Specification](fhir/spec/index.md) | 14 sections, ids `R1.x`–`R14.x` |
| [Assurance](fhir/spec/13-assurance.md) | what must hold before it is trusted clinically |
| [Cross-release conversion](fhir/spec/14-cross-release-conversion.md) | moving a resource between releases, and what that costs |
| [AGENTS](fhir/AGENTS.md) · [topic guides](fhir/agents/architecture.md) | how to work in it |
| [CHANGELOG](fhir/CHANGELOG.md) | |

Its `R4.x` ids are **not** the database specification's `R4.x`; see
[`spec/index.md`](spec/index.md#the-r4-collision--read-this-before-citing-r4x).

## The persistence core

[`fhir-store/`](fhir-store/) — the engine-agnostic half of storage: the
tamper-evident audit chain (`M3.16`), the attribution and disclosure records
(`PR12.x`), and the value types every port's operations return. No driver, no
socket.

| | |
| --- | --- |
| [README](fhir-store/README.md) | what is in it, and what stays in a port |
| Governed by | [`spec/databases/`](spec/databases/index.md) — it is the ports' own core, not a separate spec |

It exists because `chain.rs` was 618 lines byte-identical in all six ports and
the shared-core gate did not watch it (**F-45**).

## The HTTP surface

[`fhir-axum/`](fhir-axum/) — a FHIR RESTful API server (Axum, Axa) over
any of the six databases. The database ports carry no server of their own by design
(`C0.17`), and this is where that surface lives.

| | |
| --- | --- |
| [README](fhir-axum/README.md) | endpoints, running it, what belongs where |
| [plan](fhir-axum/plan.md) | its design decisions, and the open ones (`$export`) |
| [tasks](fhir-axum/tasks.md) | its work breakdown |
| [Podman deployment](doc/containerization-with-podman.md) | rootless Podman FROM scratch OCI image ([Containerfile](Containerfile)), fhir_axum-init, and *_FILE secret mounts |
| Specification | [`fhir-axum/spec/index.md`](fhir-axum/spec/index.md) — 4 sections, ids `SV1.x`–`SV4.x` |

## Reading order, if you have an hour

1. [README](README.md) — 5 min
2. [Storage model](doc/storage-model.md) — 15 min, the one idea everything rests on
3. [Tutorial 1](doc/tutorial-01-getting-started.md) — 15 min, hands on
4. [Conformance matrix](spec/databases/conformance-matrix.md) — 10 min, what is actually true
5. [Audit findings](spec/databases/audit.md) — 15 min, what is not

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
