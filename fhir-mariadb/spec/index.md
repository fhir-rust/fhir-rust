# fhir-mariadb specification

**Engine:** MariaDB 11.4 (floor 10.6, InnoDB, `utf8mb4`) · **Conformance level:**
Store (`C0.8`)

Normative behaviour for this port is the monorepo core, plus this port's
departures.

- **The core** — [`../../spec/index.md`](../../spec/databases/index.md). Sections 0–16,
  engine-neutral, shared by all six ports. Requirement ids (`M3.16b`, `PR12.6`,
  `T11.12`) mean the same thing here as anywhere.
- **This port's departures** — [`14-mariadb-dialect.md`](14-mariadb-dialect.md),
  numbered `M14.x`. **Status: proposed** (`X15.9`), so it MUST NOT be cited as
  evidence for a conformance level until ratified.

A departure is normative only where it amends a core requirement **by number**
(precedence rule 2). Nothing in this port's `README.md`, `book/`, `plan.md`, or
`tasks.md` is normative. Contributor guidance: [`../../AGENTS.md`](../../AGENTS.md).

> **Note on the annex's preamble.** It opens "Sections 1–13 were inherited
> verbatim from the PostgreSQL original and still describe PostgreSQL". That is
> no longer the case: the core has been consolidated and rewritten in
> engine-neutral terms. Its `M14.x` departures stand.
>
> This index previously linked the annex as `14-mysql-dialect.md`, which does
> not exist here — a broken link inherited from the fork. Fixed.

## Relationship to fhir-mysql

This port began as a fork of `fhir-mysql` and the two are **independent**
(`M14.0a`–`M14.0c`). Neither is required to read the other's schema, and neither
should hold back syntax the other lacks. What they MUST continue to share is
*behaviour*, which is the core plus `X15.1`, `X15.4`, and `X15.5` — not SQL.

The concrete difference that matters most: `TextC` binds to
`utf8mb4_nopad_bin` here and `utf8mb4_0900_bin` on MySQL, which are the two
engines' spellings of the same NO PAD binary property `M3.6b` requires.

## What this port departs on

| `X15.6` item | MariaDB |
| --- | --- |
| Engine floor (`S1.4`) | 10.6 — window functions, `LATERAL` derived tables, `JSON_TABLE`, `SIGNAL` |
| Namespace (`S1.2`) | one database per version (`CREATE DATABASE r5`) |
| `ColTy` binding (`M3.6`) | `TINYINT(1)`, `INT`, `BIGINT`, `TEXT`, `TEXT COLLATE utf8mb4_nopad_bin`, `DATE`, `DATETIME(6)`, `LONGTEXT` |
| `Numeric` (`M3.6a`) | `TEXT` — a fixed declared scale cannot preserve a per-value lexical form |
| `Timestamptz` | `DATETIME(6)`, not `TIMESTAMP`: session-time-zone conversion and the 2038 range |
| `Jsonb` (`M3.6c`) | `LONGTEXT`, not `JSON`: a `JSON` column re-normalizes and would break every chain |
| `ords` binding (`M3.4a`) | `TEXT` holding the shared array literal |
| Index limits (`P6.4a`) | InnoDB key-length cap; see the annex's index section |
| Unmet core requirements | See the annex's list. `M3.16c` and `M3.16d` are met since 2026-12-16, conditional operations and `transact_audited` since 2026-12-25, `O10.4a` (`upgrade` + `backfill_norm`, live-verified by `tests/upgrade.rs`) |

## Open findings against this port

- **F-15** — **closed here**: `upgrade` and `backfill_norm` exist and are
  live-verified by `tests/upgrade.rs`; the corrected fold migrates rather
  than reloads. The transport finding is closed too: `O10.7` is met via
  `FHIR_MARIADB_SSL_MODE` defaulting to `VERIFY_IDENTITY` (**F-54**).
- **F-01** — **fixed**: the README no longer carries the PostgreSQL
  reference's measured results (rewritten under F-01).
- **F-02** — shared; see the [register](../../spec/databases/audit.md).
  (**F-11** is resolved: one monorepo, one remote.)

## Contents of the core

| | Section | Prefix |
| --- | --- | --- |
| 0 | [Conformance](../../spec/databases/00-conformance.md) | `C0.x` |
| 1 | [Scope](../../spec/databases/01-scope.md) | `S1.x` |
| 2 | [Schema generation](../../spec/databases/02-schema-generation.md) | `G2.x` |
| 3 | [Storage model](../../spec/databases/03-storage-model.md) | `M3.x` |
| 4 | [Shredding and reconstruction](../../spec/databases/04-shredding-and-reconstruction.md) | `R4.x` |
| 5 | [Versioning and history](../../spec/databases/05-versioning-and-history.md) | `H5.x` |
| 6 | [Search](../../spec/databases/06-search.md) | `P6.x` |
| 9 | [Validation](../../spec/databases/09-validation.md) | `V9.x` |
| 10 | [Operations](../../spec/databases/10-operations.md) | `O10.x` |
| 11 | [Conformance testing](../../spec/databases/11-conformance-testing.md) | `T11.x` |
| 12 | [Trust, principal, and audit](../../spec/databases/12-trust-principal-and-audit.md) | `PR12.x` |
| 13 | [Compliance mapping](../../spec/databases/13-compliance-mapping.md) | — |
| **14** | [**MariaDB dialect**](14-mariadb-dialect.md) | `M14.x` |
| 15 | [Portability and dialects](../../spec/databases/15-portability-and-dialects.md) | `X15.x` |
| 16 | [Repository and release](../../spec/databases/16-repository-and-release.md) | `W16.x` |
| — | [Locale and accent folding](../../spec/databases/locale-accent-folding.md) | `Lx` |

Sections 7 and 8 are retired (`C0.15`).
