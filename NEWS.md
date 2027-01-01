# News

Project news, in reverse order. [`CHANGELOG.md`](CHANGELOG.md) records what
changed in the software; this page records what happened to the project, and is
the page to read if you are deciding whether to look again in six months.

Press and analyst enquiries: see [Press contacts](#press-contacts) below.

---

## 2027-01-01 — ports 0.9.1: run `upgrade` again, and upgrade together

**If you use a database port or `fhir-axum`, read this before you update.** The
six database ports move to 0.9.1, `fhir-axum` to 0.8.1 and `fhir-store` to
0.6.0. They fix the defects described below and others found by the
[audit of 2026-12-31](docs/audits/2026-12-31.md). Run `upgrade` once on every
existing database, after a backup: `fhir-axum` now has
`fhir_axum-cli upgrade` for it.

Upgrade every program that writes or verifies the audit chain at the same time.
Rows written before still verify. A program built on an earlier version reports
rows written by these versions as breaks.

Two behaviours are stricter: a search parameter that cannot be searched in full
is refused, and so is `_sort` by a parameter that covers several elements. The
disclosure log now has a record for every resource returned, so it grows faster.

---

## 2026-12-30 — ports 0.9.0: stricter writes, and every database needs an upgrade

**If you use a database port or `fhir-axum`, read this before you update.** The
six database ports move to 0.9.0 and `fhir-axum` to 0.8.0. They refuse some
writes that earlier versions accepted: a partial `instant`, a badly formed
extension `url` or value, and an invalid `contained` resource. Run `upgrade`
once on every existing database, after a backup. `fhir-axum` 0.8.0 does not
start on a database that has not had it.

Defects are known in these versions, and 0.9.1 and `fhir-axum` 0.8.1 fix them. Some searches leave out matches without saying so: on R3,
`Patient?deceased=true` leaves out patients recorded with a death date, and
several date and quantity searches skip `Timing` or `Range` values. A program
that installed only some resource types also sees valid `contained` resources
of other types refused.

`fhir` 6.0.0 is released the same day. This note was written on 2026-12-31,
after the releases.

---

## 2026-12-26 — MSRV 1.99, updated dependencies, and no `ring` in any build

All 36 published crates move up a minor version (`fhir` 5.2.0, `fhir-cli` 0.3.0,
`fhir-axum` 0.7.0, `fhir-store` 0.5.0, and all six database ports 0.8.0) as the
Minimum Supported Rust Version rises from 1.98 to 1.99 (`RV1.1`) alongside Rust
1.101.0. Direct dependencies move to `mssql` 4.3.1, `axa` 0.31, `snomed` 0.67.1,
`pasetors` 0.9, `quick-xml` 0.43, and `rand_chacha` 0.10. Moving to `mssql` 4.3.1
removes `ring` completely from every build graph in the repository, so every
workspace now bans it in `deny.toml`. No database upgrade is needed.

---

## 2026-12-26 — container image and secret files for the server

`fhir-axum` 0.6.3 adds `*_FILE` secret mounts for database credentials, PASETO
verification keys and audit-chain HMAC keys, a companion `fhir_axum-init` tool to
install schemas idempotently, and a rootless Podman `Containerfile` producing a
non-root `FROM scratch` static OCI image with CycloneDX SBOM, SLSA provenance and
Ed25519 SSH signing (`doc/containerization-with-podman.md`). No database upgrade is
needed.

---

## 2026-12-25 — more tests, no change in use

The six database ports move to 0.7.8 and `fhir-axum` to 0.6.2. They work as before, and
there is no need to update. One new test checks that patient data never reaches the
server's log.

---

## 2026-12-25 — a fix for Oracle, and more tests

**If you use Oracle, please update** `fhir-oracle` to 0.7.7. On a very busy machine a
program could start with a connection to the database that never worked, and every
request failed until it was restarted. No stored data was affected.

The other five database ports move to 0.7.7 and `fhir-axum` to 0.6.1, mostly with more
tests. No database upgrade is needed.

---

## 2026-12-25 — the server runs on all six databases

`fhir-axum` 0.6.0, the web server for FHIR® data, can now use MySQL, MariaDB, SQL Server
or Oracle. Until now it could use only SQLite or PostgreSQL. The six database ports move
to 0.7.6 with it, and need no database upgrade.

**If you use PostgreSQL, please update.** The history of the whole system could show half
of a set of changes that were saved together, so a program that follows it could miss the
rest. No stored data was affected.

---

## 2026-12-25 — the six database ports, 0.7.5

All six databases can now store several records as a whole or not at all, and create a
record only if no matching one exists, even when two programs try at once. Until now
only PostgreSQL and SQLite could. **If you use one of the other four:** run the
store's `upgrade` once; it adds indexes for reading history.

---

## 2026-12-25 — the six database ports, 0.7.4

All six databases can now refuse an update made from an out-of-date copy, so two
people editing one record cannot overwrite each other unnoticed. Until now only
PostgreSQL and SQLite could. On SQL Server and Oracle, times in a record's history no
longer go backwards. No database upgrade is needed.

---

## 2026-12-25 — the six database ports, 0.7.3

`fhir-mysql` and `fhir-mariadb` now store attachments and other texts over 64 KB,
which they refused before. **If you use either:** back up, upgrade, and run the store's
`upgrade` once; it rebuilds the tables, so allow time on a large database. The other
ports get a small fix for dates at the edges of the calendar and need no upgrade.

---

## 2026-12-24 — maintenance release

The six database ports 0.7.2, `fhir-store` 0.4.1, `fhir-axum` 0.5.1 and
`fhir-derive-macros` 1.6.6: two small fixes, many more tests, and crate READMEs that
name the right version. No database upgrade is needed. **If you copied a dependency
line such as `fhir-mysql-store = "0.4.0"` from crates.io,** change it to `"0.7"`:
the old release lacks the security fixes of 0.7.0.

---

## 2026-12-23 — the six database ports, 0.7.1

Faster searches by code and by `_lastUpdated` on the five server engines, and
refusals for a few values that were changed, lost or failed in the database.
**Upgrade:** then run `upgrade` once, except on SQLite; it builds new indexes, so
allow time on a large database. The details of the eight security findings fixed
in 0.7.0 are now in the [register](spec/databases/audit.md#withheld-2026-12-22).

---

## 2026-12-23 — audit fixes released; every database needs one upgrade

`fhir-store` 0.4.0, the six database ports 0.7.0, `fhir-axum` 0.5.0, `fhir` 5.1.0
and the model crates it uses are published. **Upgrade:** they fix the findings of
the audit of 2026-12-22 (`docs/audits/2026-12-22.md`, deleted 2026-12-30; in git history), including security defects.
Before you do, read [`CHANGELOG.md`](CHANGELOG.md): back up, then run the store's
`upgrade` once on each existing database. Until then `fhir-axum` does not start on
it. Some APIs changed, and some malformed values that were stored before are now
refused.

---

## 2026-12-07 — three audit fixes released

`fhir` 4.2.9, `fhir-core` 3.3.9, `fhir-axum` 0.4.1 and new patch versions of the
six database ports are published. **Upgrade if you read FHIR® XML** (a
namespace-prefixed element was silently dropped) **or search dates on SQLite or
SQL Server** (a search with a time of day could match or miss wrongly). The
server now refuses to start with a map that does not fit its schema; read
[`CHANGELOG.md`](CHANGELOG.md) first. Five lesser findings of the same audit are
not yet checked.

---

## 2026-12-07 — `fhir-axum` 0.4.0, and a security fix

The server is renamed from `fhir-loco` to `fhir-axum` and published as 0.4.0,
with the six database ports in new patch versions. **If you run the server,
rebuild it with `serde_json` 1.0.157 or later:** with an earlier version an
authenticated client can end the process with a request body (RUSTSEC-2026-0650).
This includes `fhir-loco`, which gets no further versions. The ports also build
again with current `serde_json`. Read [`CHANGELOG.md`](CHANGELOG.md) before
upgrading.

---

## 2026-12-04 — search and write-safety fixes released

`fhir-store` 0.3.7, `fhir` 4.2.7, `fhir-core` 3.3.7, `fhir-sqlite` 0.6.7,
`fhir-postgresql` 0.6.6, `fhir-mysql` 0.6.5, `fhir-mariadb` 0.6.5,
`fhir-mssql` 0.6.6, `fhir-oracle` 0.6.4 and `fhir-loco` 0.3.12 are published.
They fix defects that returned wrong search results or let concurrent writers
overwrite each other, so upgrading is worthwhile; read the behaviour changes in
[`CHANGELOG.md`](CHANGELOG.md) first. Six audit findings from this round are
still open ([register](spec/databases/audit.md#f-120-to-f-131)).

---

## 2026-08-29 — the N-2 MSRV release, and F-67 closed

All 34 crates republished in one pass, byte-verified against the registry
(`check-published-match.sh`: 34 matched, 0 mismatched). The MSRV policy
tightened from current-minus-three to current-minus-two — `rust-version`
raised to 1.96 everywhere, including `fhir-store` and `fhir-loco`, which
had never declared one before. `fhir-mssql` carries a second, unrelated
change in the same release: its SQL Server driver switched from `tiberius`
to `mssql`, a maintained fork created specifically to carry forward the
TLS advisory fixes tiberius's last release never shipped — clearing the
audit register's last open finding, **F-67**, and leaving the register with
no open row at all for the first time. Versions: ports 0.6.0,
`fhir-store`/`fhir-loco` 0.3.0, `fhir` and `fhir-r2`–`r6` 4.2.0, `fhir-core`
3.3.0, `fhir-derive-macros` 1.6.0, reservations 0.0.4; each unit tagged
and released as before.

---

## 2026-08-26 — the description-disclaimer release (second of the day)

All 34 crates republished a second time the same day, byte-verified against
the registry (`check-published-match.sh`: 34 matched, 0 mismatched). One
change carried them: every published crate's Cargo.toml `description` — the
string crates.io renders as the crate's page — now ends with the HL7®
trademark fair-use disclaimer, verbatim, and the statement that this
project is an independent work. The trademark gate now walks every
`[package]` manifest, so a future crate cannot publish a bare description
unnoticed. Versions: ports 0.5.2, `fhir-store`/`fhir-loco` 0.2.2, `fhir`
and `fhir-r2`–`r6` 4.1.2, `fhir-core` 3.2.2, `fhir-derive-macros` 1.5.2,
reservations 0.0.3; each unit tagged and released as before.

---

## 2026-08-26 — the professionalization release

All 34 crates republished in one pass, byte-verified against the registry
(`check-published-match.sh`: 34 matched, 0 mismatched). What the new
versions carry: `#![forbid(unsafe_code)]` at every crate root, the HL7®
FHIR® standard trademark disclaimer in every crate's rustdoc and packaged
README, the full Apache-2.0 text where a header stub had been, and one
real fix per port family recorded in the changelog — including the oracle
re-shred repair (F-93). Each independently-versioned unit is tagged and has
a GitHub Release; the feed is
`https://github.com/fhir-rust/fhir-rust/releases.atom`. Publishing is,
by owner decision the same day, permanently a documented laptop step.

---

## 2026-08-22 — every crate is published

All 34 packages are on crates.io at the versions their source claims. The
project is installable with `cargo add` for the first time:
[`INSTALL.md`](INSTALL.md).

That is a distribution milestone, not a maturity one. The project remains
**pre-release**, and the
[conformance matrix](spec/databases/conformance-matrix.md) is the document that
says what each of the six database ports has actually been shown to do.

## 2026-08-12 — all six ports install their full schema on their own engine

The last engine-specific blocker closed. MySQL and MariaDB could not install the
full R3/R4/R5 schemas at all until a byte-aware split landed in the shared
generator; `fhir-oracle`'s live CI job ran green on its first hosted execution
the same week. Six ports, six real engines, six live jobs.

## 2026-08-06 — the two scaffold ports reached Store level

`fhir-mssql` and `fhir-oracle` had no store implementation. Both now have one —
`put`, `get`, `delete`, `history`, `vread`, `search`, `verify_audit`, `purge`,
`log_access` — live-verified against `azure-sql-edge` and `gvenzl/oracle-free`
respectively.

## 2026-08-03 — the documentation honesty pass

A large share of this project's early documentation described software that did
not exist: READMEs claiming round-trip results for ports with no store,
benchmark pages carrying another port's measured numbers, task lists ticking
work never done. Those findings are fixed, and every one of them is written
down with evidence in [`spec/databases/audit.md`](spec/databases/audit.md).

We record this as news rather than hiding it, because it is the single most
useful thing an evaluator can know about how this project handles claims. See
also [`AI_STATEMENT.md`](AI_STATEMENT.md) §8.

## 2026-08-01 — one repository

Seven separate projects became one monorepo with one specification root: the
FHIR® model crate, six relational database ports, and — added the next day — the
persistence core and the HTTP surface.

---

## How to follow this project

Honestly: **there is not yet a good way**, and fixing that is tracked as `PM-70`
in [`help/outreach/index.md`](help/outreach/index.md). Today the options are:

| | |
| --- | --- |
| Watch the repository | [github.com/fhir-rust/fhir-rust](https://github.com/fhir-rust/fhir-rust) — the canonical remote; Codefloe and GitLab carry mirrors |
| Watch a crate | any of the 34 on [crates.io](https://crates.io) — new versions appear there first |
| Read this page | updated when something happens that is not a code change |

As of 2026-08-26 there are git tags and GitHub releases — sixteen, naming the
2026-08-22 publication retroactively, one per independently-versioned unit
(`spec/git-tags-name-published-versions/`) — so
`https://github.com/fhir-rust/fhir-rust/releases.atom` is a live,
subscribable feed. There is still no mailing list.

## How to support this project

**GitHub Sponsors is live**: [github.com/sponsors/joelparkerhenderson](https://github.com/sponsors/joelparkerhenderson),
plus Patreon, Ko-fi and PayPal — all four declared in
[`.github/FUNDING.yml`](.github/FUNDING.yml), which is what puts the "Sponsor"
button on the repository page. **Open Collective is not set up** — checked
against its own API rather than assumed, and neither `joelparkerhenderson` nor
`fhir-rust` exists there. [`CONTRIBUTING.md`](CONTRIBUTING.md) has the full
list and what donations do and do not buy.

Time is worth more than money here, and the most useful thing anyone can send
is a round-trip failure against their own FHIR bundles — see
[`RFC.md`](RFC.md).

## Press contacts

| | |
| --- | --- |
| **Contact** | Joel Parker Henderson — [joel@joelparkerhenderson.com](mailto:joel@joelparkerhenderson.com) |
| **Role** | Sole maintainer ([`MAINTAINERS.md`](MAINTAINERS.md)) |
| **ORCID** | [0009-0000-4681-282X](https://orcid.org/0009-0000-4681-282X) |
| **Citation** | [`CITATION.cff`](CITATION.cff) |

**What this project is, in one paragraph, if you need to quote it:**

> fhir-rust stores HL7® FHIR® standard R3/R4/R5 resources as real relational
> tables — typed columns and child tables — and gives them back losslessly,
> including decimal precision and partial dates (JSON key order is not kept).
> Codes are checked by the library on write, not by database constraints. Six
> SQL engines (PostgreSQL, SQLite, MySQL, MariaDB, SQL Server, Oracle) from one
> normative specification and one shared engine. Pure Rust, no server, no CLI:
> it is a library you embed. Pre-release; the conformance
> matrix says exactly what each port has been shown to do.

**Three things we will not say, and would rather you did not print:** that it is
production-ready (no known deployment), that it is FHIR-conformant (validation
is partial and no Inferno run has been performed), or that any port is
"certified" (nothing here is certified by anyone). The reasoning behind that
list, and what *can* be substantiated, is public in
[`help/outreach/index.md`](help/outreach/index.md) §2.

**If you are writing about this project**, [`RFC.md`](RFC.md) says what it is
asking the world for — chiefly: run your own FHIR bundles through the round-trip
test and tell us what breaks.

**For comparisons with other FHIR implementations**, please read
[`COMPARISONS.md`](COMPARISONS.md) first — it states what other projects do
better, which is usually the part a story needs.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
