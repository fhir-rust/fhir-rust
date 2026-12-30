# Plan — `fhir` Rust monorepo

Goal: a production-grade, spec-driven Rust monorepo for the HL7® FHIR®
standard — the `fhir/` model family, six `fhir-<engine>/` database ports
governed by one normative core, `fhir-store/` (shared library), and
`fhir-axum/` (HTTP surface); published on crates.io — professionalized for
its real audience: healthcare professionals and the engineers who serve them,
worldwide, in settings where a wrong claim has clinical cost.

Method: **specification-driven development, with an adversarial audit
culture.** Normative behavior lives in `spec/` and `fhir/spec/`; the findings
register ([database audit](spec/databases/audit.md)) exists because
this repository's main failure mode has been confident text that nothing
substantiates. Engineering status is read from the
[conformance matrix](spec/databases/conformance-matrix.md) and the dialect
annexes — never from a checklist. This file holds only what no spec does: the
repository-level professionalization plan. Execution items live in
[`tasks.md`](tasks.md), where a `[x]` means verified, not intended.

## Audit of 2026-12-22

The 2026-12-22 audit (`docs/audits/2026-12-22.md`, deleted 2026-12-30; in git history) found 35 defects. It publishes 27, 4 of
them high, and withholds eight security findings until they are fixed. The
published ones cluster where the tests do not reach: interrupted upgrades,
concurrent writes, long text, and CI configuration. Work goes in this order;
the items are in [`tasks.md`](tasks.md#audit-of-2026-12-22).

| Order | Work | Until it is done |
| --- | --- | --- |
| 1 | Unblock CI and the release workflow: [F-210](spec/databases/audit.md#f-210), [F-204](spec/databases/audit.md#f-204), [F-206](spec/databases/audit.md#f-206), [F-205](spec/databases/audit.md#f-205) | Do not push a `fhir-cli-v*` tag. |
| 2 | Fix, release and then publish the [withheld security findings](spec/databases/audit.md#withheld-2026-12-22) | Report questions through [SECURITY.md](SECURITY.md). |
| 3 | Make upgrades resumable: [F-179](spec/databases/audit.md#f-179), [F-186](spec/databases/audit.md#f-186), [F-188](spec/databases/audit.md#f-188) | Back up before an upgrade, and restore if it is interrupted. |
| 4 | Fix storing, finding and converting data: [F-178](spec/databases/audit.md#f-178), [F-189](spec/databases/audit.md#f-189), [F-190](spec/databases/audit.md#f-190), [F-201](spec/databases/audit.md#f-201) to [F-203](spec/databases/audit.md#f-203) | On PostgreSQL, expect a `put` with a searchable text of several thousand characters to fail. |
| 5 | Bound and speed up the server: [F-191](spec/databases/audit.md#f-191) to [F-193](spec/databases/audit.md#f-193), [F-199](spec/databases/audit.md#f-199), [F-200](spec/databases/audit.md#f-200) | Set `statement_timeout` in the PostgreSQL DSN's `options`. |
| 6 | Make CI test what it claims: [F-207](spec/databases/audit.md#f-207) to [F-209](spec/databases/audit.md#f-209), [F-212](spec/databases/audit.md#f-212) | Run the full corpus locally before a release. |

**On 2026-12-23** the work of orders 2 to 5 was released. What is still open is in
[`tasks.md`](tasks.md#audit-of-2026-12-22). The right-hand column still applies to
earlier versions.

Each fix starts with a failing test for the interrupted, concurrent or
oversized case, because that is the kind of test that was missing. The
owner's remaining decisions are listed with the tasks.

## Production readiness review, 2026-12-11

The same question as the day before, carried past the first page: do the
other tutorials, the recipes and the specification's MUSTs hold against a
running `fhir-sqlite` store and a running `fhir-axum`? The fixes shipped on
2026-12-13. The deployment probes below ran locally.

| Priority | Finding | Deployment decision |
| --- | --- | --- |
| First, what is accepted | A store checks structure, not content it is specified to check. A code outside a `required` value set was stored (`"gender": "banana"`), and so was a resource id the FHIR® id syntax forbids (`PUT /r5/Patient/a%2Fb` answered `201`). Both are refused in all six ports since 2026-12-12 and 2026-12-13, with what was already stored left readable and deletable (`db:R4.6a`, `V9.4a`). Bindings a release cannot enumerate are still not checked (**F-176**). | Check which bindings the validator covers before writing. The model recipe shows `Patient.gender`. External terminology still needs separate validation. [F-176](spec/databases/audit.md#f-176), [F-172](spec/databases/audit.md#f-172), [F-173](spec/databases/audit.md#f-173), [recipe](doc/examples.md#typed-resources-the-model-and-a-store-together) |
| First, conditional create | On SQLite, a conditional create that matched nothing replaced an existing resource of the same id. Fixed in `fhir-sqlite` 0.6.13, released 2026-12-13. Over a *deleted* id both PostgreSQL and SQLite now recreate at `v + 1` and answer `201` (`H5.4e`, `SV2.5a`, resolved 2026-12-16). | On 0.6.12 or earlier, do not supply an id of your own to `conditional_create_audited`; `fhir-axum` assigns a fresh one and is not affected. [F-170](spec/databases/audit.md#f-170) |
| Before an audit | The libraries write a disclosure record only when the caller asks (`log_access`). `fhir-axum` asks on every read and fails closed; a program using a library directly must do the same. The `async` and `off` modes and the counters the specification describes do not exist. | If reads reach a library without `fhir-axum`, call `log_access` on each. [F-169](spec/databases/audit.md#f-169) |
| For the documents | Tutorials 2 to 5 each described something that does not exist; all are corrected and state what was run. Tutorials 1, 3, 4, 5 and 7, a quickstart example and the README program are now executed by gates; relative links and anchors are checked. | A page is verified when a gate runs it. All three gates passed in [hosted run 48754099904](https://github.com/fhir-rust/fhir-rust/actions/runs/48754099904). [Tasks](tasks.md#tutorials-2-to-5-run-as-written--2026-12-10-third-session) |

What held, and is worth as much to an adopter as what did not: 22 awkward
resources round-tripped equal; 47 searches matched FHIR® but for one known
case; three full-parallelism runs of the SQLite suite passed; over HTTP, 40
simultaneous writes to one id produced versions 1 to 40 with no gap, 20
writes on one `If-Match` let exactly one through, and 20 racing conditional
creates made one resource; typed resources
from the model go through a store and come back equal, decimals intact.

## Production readiness review, 2026-12-10

One question, asked the way an adopter would ask it: does the first page a
newcomer follows work, as written, from the published crates? It had not been
tried. The answer was "once".

| Priority | Finding | Deployment decision |
| --- | --- | --- |
| First, start-up | `init` is specified as idempotent (`G2.5`) and was documented so. In every port but PostgreSQL a second call failed, so a service that installs at start-up stopped at its second start. Fixed in five ports and live-tested in all five (SQL Server and Oracle by the hosted jobs), and published 2026-12-10. | Use `fhir-sqlite` 0.6.12, `fhir-mysql` or `fhir-mariadb` 0.6.10, `fhir-mssql` 0.6.11, `fhir-oracle` 0.6.9 or later. On an older release, call `installed_checksum` before `init`. [F-166](spec/databases/audit.md#f-166) |
| Before FHIR® clients | Four refusals made outside the handlers (`405`, `413`, an unrouted `404`, a cross-site `403`) answered `application/problem+json`, which a FHIR® client does not parse. Fixed in `fhir-axum` 0.4.3. | A client of 0.4.2 or earlier must accept a non-FHIR error body for those four statuses. [`SV2.6`](fhir-axum/spec/02-endpoints.md) |
| For the documents | The tutorial's examples compiled in CI throughout. Compiling found none of its five defects; running it found all of them, and F-166. | Treat a `doc/` page as verified only when it names the version and date it was last run against. Tutorials 2 to 5 were run the next day (above). [Tasks](tasks.md#improvement-pass--2026-12-10-second-session) |

What this changes in the method: the audit culture here checks claims against
source. This pass checked one against a running program, from the outside, and
that was the cheaper test. The next ones to run that way are in
[`tasks.md`](tasks.md#improvement-pass--2026-12-10-second-session).

## Production readiness review, 2026-11-18

For an initial deployment evaluation, choose the base release required by
the adopter, one mounted store (SQLite or PostgreSQL), and the interactions
the application uses. The local exercise below used R5.
PostgreSQL has the widest store evidence in the conformance matrix. SQLite
offers a way to exercise the same clinical examples locally. The model,
store and HTTP service each have a different support boundary. A regional
implementation guide also brings its own profiles and terminology.
[Feature support](doc/fhir-feature-support.md) · [Model assurance](fhir/spec/13-assurance.md)

| Priority | Finding | Deployment decision |
| --- | --- | --- |
| First, read integrity | Oracle `get` could mix a root and its children from different committed versions. The 2026-11-19 fix held a single snapshot on Oracle 26ai Free 23.26.2.0.0. | The live test reproduced a torn read before the fix and passed afterward. Check the matrix for the deployment's port and operations. [Matrix](spec/databases/conformance-matrix.md) |
| First, recovery | Both mounted stores recovered a full R5 schema, two signed history entries, and a disclosure in local drills on 2026-11-19. SQLite reopens two snapshot files. PostgreSQL restores a custom archive and verifies the retained chain witness. | Rehearse recovery at the deployment's data volume and with its key configuration. Compare the observed recovery point and time with the operator's targets. [Drill results](spec/databases/audit.md#f-104) |
| Before shared HTTP traffic | The production configuration sets a body limit and timeout. The service spec records the missing concurrency and in-flight limits. | Verify load shedding on the intended request path and recovery after a request releases capacity. [Service limits](fhir-axum/spec/04-operations.md) |
| Before regional rollout | SQLite's folded family search finds both `が` and `か`. Literal search distinguishes them and a read returns the spelling supplied. Different spellings can therefore select several records. | Run the same fixtures on the target engine. Verify the applicable profile and terminology versions separately for each regional support claim. [Search contract](spec/databases/locale-accent-folding.md) |

The [deployment tasks](tasks.md#deployment-verification) give the acceptance
criteria. A successful local exercise supplies evidence for that configuration.
The port matrix remains the source for cross-engine comparisons.

## Where the repository stands

The 2026-12-20 release published 4 crates across two signed units from
`cb16de4` (`fhir-sqlite` `0.6.16` and `fhir-axum` `0.4.6`, with GitHub
Releases and `34/34` `check-published-match.sh` parity): `fhir-sqlite`
`0.6.16` (`rusqlite` `0.44`) and `fhir-axum` `0.4.6` (`axa` `0.26.1`, `snomed`
`0.60.0`, `rusqlite` `0.44`, stateless integration suites folded into
`tests/main.rs`), alongside `Cargo.lock` updates across the other seven
workspaces (`O10.11`).

The 2026-12-16 release published 21 crates across nine signed units from
`cfc03f6`:
[`fhir-derive-macros` 1.6.5](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-derive-macros-v1.6.5),
[`fhir` 4.2.11](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-v4.2.11),
Reference-level
[`fhir-postgresql` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-postgresql-v0.6.12),
Store-level
[`fhir-sqlite` 0.6.15](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-sqlite-v0.6.15),
[`fhir-mysql` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mysql-v0.6.12),
[`fhir-mariadb` 0.6.12](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mariadb-v0.6.12),
[`fhir-mssql` 0.6.14](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-mssql-v0.6.14),
and
[`fhir-oracle` 0.6.11](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-oracle-v0.6.11)
(`map`, `gen`, and `store` each), plus
[`fhir-axum` 0.4.5](https://github.com/fhir-rust/fhir-rust/releases/tag/fhir-axum-v0.4.5).
All 34 publishable crates match crates.io (`0 mismatched, 0 skipped`). The
[hosted jobs](spec/databases/conformance-matrix.md#hosted-ci) also establish
multilingual search coverage across all six ports (F-103). The
[audit register](spec/databases/audit.md#what-remains-and-why) tracks remaining
work and owner decisions. The August baseline below is historical.

### Verified 2026-08-26, end of day

All 34 publishable crates are on crates.io at their current source versions
(republished in full 2026-08-26; `check-published-match.sh`: 34 matched,
0 mismatched), every independently-versioned unit is tagged and carries a
GitHub Release (`spec/git-tags-name-published-versions/`), and the whole
professionalization pass is committed, pushed, and hosted-green. The
canonical special-files set exists in full; trademark fair use is specified,
mechanically gated in CI **tree-wide** — every markdown page and the nine
crate roots' rustdoc; the security surfaces (private vulnerability
reporting, dependabot alerts and security fixes, secret scanning, a
nine-workspace `cargo deny` matrix) are on; and publishing is, by owner
decision, permanently a documented laptop step. Commits and tags remain
signed from 2026-08-27 onward, local-repo SSH signing with the public key
committed at `.github/jph-code-signing.pub`; commits and tags before that
date stay unsigned permanently (MAINTAINERS.md).

## Workstreams — professionalization (2026-08 onward)

Six workstreams, shared with the sibling repositories (`hl7-rust`,
`er7-rust`, `snomed-rust`, `openehr-rust`) so the family converges on one
posture. Open items for each are in `tasks.md`.

1. **Governance.** The document set is complete and candid (single
   maintainer, no escalation path beyond the maintainer, forking as the
   continuity guarantee). `spec/special-files-for-public-repos/AI_STATEMENT.md`
   is the generic cross-repo template; root `AI_STATEMENT.md` (v1.2.0) is this
   repository's tailored statement (the LICENSE.md counts and the special-files
   status line were fixed 2026-08-26 — see `tasks.md`). In a repository whose
   code-of-conduct makes overstating capability a conduct matter, the
   governance files must survive their own standard.

2. **Compliance — licensing and trademarks.** Both frontiers this item used
   to name are closed: the trademark gate widened from root `*.md` + `help/**`
   to every markdown page and the nine crate roots' rustdoc, tree-wide,
   across two tranches (both done 2026-08-26); the ports' `LICENSE-APACHE`
   header-boilerplate files were replaced with the actual license text the
   same day. Remaining work here is maintenance, not scope: keeping the
   gate green as new pages are added (it runs in `gates.yml` on every push
   and PR).

3. **Security and supply chain.** `cargo deny`'s path filter widened from
   `fhir/**` to a nine-workspace matrix (done 2026-08-26) — the gap that let
   **F-67 (High: mssql TLS advisories)** go unscanned on push is closed, and
   F-67 itself closed 2026-08-29 (driver switched from `tiberius` to
   `mssql`; no advisory package remains in the tree). Tags, GitHub Releases,
   and commit/tag signing (SSH, local-repo, public key at
   `.github/jph-code-signing.pub`) all exist, from 2026-08-27 onward. GitHub
   private vulnerability reporting, Dependabot, and secret scanning are on.
   The publish path remains, by owner decision (`spec/publishing.md`), a
   laptop with a long-lived registry token rather than Trusted Publishing or
   CI-driven `publish.yml` workflows — that is a decision, not a gap; see
   "Open decisions" below. Issue templates exist (`.github/ISSUE_TEMPLATE/`);
   no SBOM yet.

4. **Privacy and patient data.** PHI.md exists and is the family's model: a
   privacy-officer Q&A that names its own limits (no certification, no known
   deployment, no Inferno run; redaction/concurrency tests in five of six
   ports — `fhir-oracle` has neither — and the dedicated audit-chain suites
   only in `fhir-postgresql`, corrected 2026-08-26 against the tree).
   Keeping it true as ports advance is the work.

5. **Outreach.** `help/outreach/index.md` is thorough and self-gating: its
   prerequisites (`PM-70`–`PM-75`: tags/releases, signing, F-67 decision,
   GPL-scanner note, licensing fixes) are all now closed — F-67 accepted
   2026-08-28, then resolved outright 2026-08-29 (driver switch). What still
   gates phase 1 is `PM-72`:
   benchmarks exist for one port of six, and the JSONB-vs-relational
   comparison the whole pitch rests on has never been run.

6. **Audit and harmonization.** The audit register's F-73 hygiene defect
   (a summary-table cell whose own text contradicted itself) was fixed
   2026-08-26. **F-98** (`check-published-match.sh` compared the wrong
   manifest for workspace-inherited dependencies) and **F-102** (nothing in
   CI ever called that script, and twelve already-published crates had
   drifted as a result) both closed 2026-09-02. The November review added
   F-103 (multilingual search) and F-104 (recovery drills). This repository also holds the canonical special-files
   list and trademark spec that the siblings have drifted from;
   harmonization means the siblings re-sync from here, and this repo keeps
   its canon accurate.

## Open decisions (awaiting a call, not code)

- ~~**F-67 (High).**~~ Decided 2026-08-28: **accept the risk formally, keep
  shipping on upstream `tiberius`, document it loudly.** The oldest open
  decision in the repo, closed after investigating and pricing three
  alternatives — a from-scratch driver, a fork of the one upstream fix that
  exists (`prisma/tiberius#419`), and one newer alternative crate (`ms-tds`,
  disqualified on sight) — none viable without either an unbounded
  maintenance tail or a cost worse than the flawed incumbent. Full account:
  `M14.34` in `fhir-mssql/spec/14-mssql-dialect.md`.
  **Superseded 2026-08-29: resolved outright**, not just accepted — the
  owner published `mssql`, a `tiberius` fork maintained to carry the fixes
  forward. The advisories no longer exist in the dependency tree.
- ~~**F-51 (Medium).**~~ Fixed 2026-08-29: `tests/oracle_ddl.rs`
  (`fhir-oracle-map`) installs a sampled schema live, on the model of
  `fhir-mssql`'s `mssql_ddl.rs`. The "driver decision" this bullet expected
  turned out to already be decided by evidence this repository had produced
  itself: `fhir-oracle-store` (F-68) already proved the `oracle` crate +
  Instant Client works live. `F-67` closed the same day, but **F-98** was
  filed that same day too (found bumping `sha2`/`sha3`); the audit register
  is not empty — see `spec/databases/audit.md`'s "What remains" table.
- ~~**Publishing shape.**~~ Decided 2026-08-26: **documented laptop
  publishing, permanently** — the owner's judgment that GitHub is not
  reliable enough to hold the publish path, made hours after an Actions
  major outage stalled every hosted run. The six inert `publish.yml`
  workflows are deleted; `spec/publishing.md` is the process; the residual
  (one machine, one person, a long-lived local token) is recorded in
  MAINTAINERS.md. (`PM-70`'s tags and releases exist as of the same day.)

## Non-goals (for now)

- No new engines, no new families, until the six workstreams close.
- No conformance claims beyond what the matrix shows; "the code is shared
  from a port where it works" remains `?`, not `•`.

## Risks & watch items

- Countable claims (crate counts, coverage lists, status lines) are this
  repository's known failure mode — every number in a document needs the
  same verification discipline the audit register applies to code. Found
  recurring 2026-09-03 auditing `spec/index.md`, `fhir-axum/spec/index.md`,
  and this file's own now-fixed items 2–3: a status summary that duplicates
  per-id or per-item text drifts independently of it and goes stale within
  weeks, silently.
- `fhir-rust.github.io`'s `content/` and `static/llms.*` are vendored,
  committed snapshots, not build-time output — the deployed repo is a
  git-subtree push with no sibling monorepo checkout to sync from. They
  drift the same way a duplicated summary does, silently, until someone
  runs `npm run sync` and diffs the result; `scripts/check-site-sync.sh`
  (added 2026-09-03, wired into `gates.yml`) is the fix.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
