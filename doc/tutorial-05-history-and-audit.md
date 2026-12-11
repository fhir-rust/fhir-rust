# Tutorial 5 — history and audit

Everything in this tutorial exists because the data is protected health
information, and because "the perimeter handles security" is not an answer to
"who looked at this patient".

Normative references: [`spec/05`](../spec/databases/05-versioning-and-history.md),
[`spec/03` M3.15–M3.18](../spec/databases/03-storage-model.md),
[`spec/12`](../spec/databases/12-trust-principal-and-audit.md).

## Versions

Every create, update, and delete increments `version_id` and appends a history
row (`H5.1`):

```rust
store.put(&patient, &Audit::cli()).await?;              // v1, op = C
store.put(&updated, &Audit::cli()).await?;              // v2, op = U
store.delete("Patient", "example", &Audit::cli()).await?; // v3, op = D

store.get("Patient", "example").await?;      // None — base rows are gone
store.vread("Patient", "example", 2).await?; // Some(...) — history remains
store.history("Patient", "example").await?;  // all three entries
```

Delete is **soft at the interface**: base and child rows go, history stays
readable (`H5.2`). A deleted id's history is still the record of what existed.

`vread` serves from history; `get` reconstructs the current version from the
relational tables. The two paths agreeing is a test-suite invariant, not a
runtime check (`H5.3`).

## Attribution

There is no default attribution, deliberately (`PR12.3a`):

```text
Audit::principal("dr.jones@clinic.example", "header:X-Fhir-Principal")
Audit::cli()
Audit::unattributed()

// with optional context
Audit::principal(actor, source)
    .with_client(Some("10.0.0.5".into()))
    .with_request_id(Some(req_id))
    .with_reason(Some("treatment".into()))
```

These land in the history row's audit envelope — `actor`, `actor_source`,
`client`, `request_id`, `reason` — written by the **same statement** that
appends the row, in the same transaction as the data change (`M3.15`).

That transactional coupling is the requirement. An audit record that can be lost
independently of the change it describes is not an audit record; it is a hint.

`actor_source` is what lets an auditor distinguish "the perimeter asserted this
identity" from "nobody did". An API that accepted a write with no attribution
and recorded something plausible would turn a deployment mistake into a
permanent false record — and a false attribution survives review in a way a
missing one does not.

## Disclosure logging

Regulators audit reads before writes. A store that records only mutations cannot
answer "who looked at this patient", so every read must append an access record
(`PR12.5`).

**The library does not do this for you.** `get`, `vread`, `history` and
`search` write nothing to the access log; after the reads in this tutorial the
log table is empty. The caller records the disclosure, with `log_access`, and
decides what to do when that fails. `fhir-axum` does both: it logs every
disclosure before it answers and refuses the read (`503`) when the record cannot
be written (`SV3.12`).

<!-- not compiled: `AccessRecord`'s fields are elided with `/* … */`; see the struct for the seven it needs. -->
```rust,ignore
store.log_access(&AccessRecord { /* … */ }).await?;
```

`log_access` is synchronous: the record is committed when the call returns.
That is the mode `PR12.6` calls `sync` and makes the default, because the
failure it prevents cannot be repaired afterwards: a disclosure with no record
is indistinguishable, later, from a disclosure that never happened.

**A disclosure that cannot be recorded must fail closed.** The read is refused,
never served unlogged. In the library that is the caller's `?` on
`log_access`; in `fhir-axum` it is the default, with
`FHIR_AXUM_DISCLOSURE_FAIL_OPEN` as the explicit opt-out.

`PR12.6` also specifies an `async` mode (a bounded queue), an `off` mode, and
four counters (`enqueued`, `written`, `refused`, `lost`). **None of those
exists in any port or in `fhir-axum`** (**F-169**). An earlier revision of this
page described them as if they did.

## The hash chain

Each history row carries a digest over its canonical serialization concatenated
with the previous version's digest, per resource id (`M3.16`).

```rust
let breaks = store.verify_audit().await?;
for b in &breaks {
    println!("{} {} v{} broke under {}", b.rtype, b.id, b.version_id, b.algorithm);
}
```

### Two algorithms, two families

SHA-256 **and** SHA3-256 (`M3.16a`). The point is family diversity, not digest
length: MD5 and SHA-1 both fell to the same line of cryptanalysis, and both are
Merkle–Damgård. SHA-256 is Merkle–Damgård; SHA-3 is a sponge. A clinical record
may be retained for decades — longer than anyone can promise a single
construction will stand.

Both are FIPS-approved (180-4, 202), and verification reports each separately
rather than reducing them to one verdict, so a reader can rely on whichever
their regime recognises.

### What the unkeyed chain actually buys

Stated honestly, because the temptation to over-claim here is strong:

**It detects careless or unaware modification** — a migration, a stray `UPDATE`,
a row restored from the wrong backup. **It supports an external witness**: a
chain head recorded off-box makes truncation and wholesale rewriting detectable
even against an attacker who can recompute digests.

**It does not stop an informed attacker with write access.** The digests are
unkeyed over a published pre-image, so anyone who can write the row can compute
a correct digest for what they wrote.

### The keyed tag, which is the actual fix

`HMAC-SHA-256` over the same pre-image, stored as `<key-id>:<hex>` (`M3.16b`).
The key lives in the process and **never in the database**. That is the whole
idea: a key stored where the attacker already has write access protects nothing.

Rules that are easy to get wrong:

- **Use a file, not an environment variable.** Environment is visible in
  `/proc/<pid>/environ`, survives into crash dumps, is reported by
  orchestrators, and is inherited by every child process. A file is none of
  those, and is what Kubernetes secrets and systemd credentials already produce.
- **A key file readable by group or other is refused**, not warned about. A
  warning is read once at startup; the file stays readable for the life of the
  deployment.
- **Generate with `ChainKey::generate_to_file`**, never
  `openssl rand -hex 32 > key` — the shell applies the umask (commonly `022`, producing a file that must be
  refused) and leaves the secret world-readable in the window before `chmod`.
- **The key id travels with the tag**, so rotation is additive. Retired keys stay
  loadable. Without the id, rotating would invalidate all history at once —
  indistinguishable from mass tampering.
- **Only a tag mismatch is a finding.** A missing tag, a tag naming a key this
  process does not hold, and a malformed tag are each reported as what they are.
  Reporting a key-distribution problem as forgery burns an incident response.

### The checkpoint, which catches what the tag cannot

A MAC proves a row was not rewritten. It says nothing about a row that is
**gone** — and a chain missing its most recent version verifies perfectly,
because nothing left behind refers to what was removed.

> **`fhir-postgresql` and `fhir-sqlite`.** On the four non-witness ports
> (`mysql`, `mariadb`, `mssql`, `oracle`), `chain_witness` is not implemented.

```rust
let checkpoint = store.chain_witness().await?;
```

One value covering every chain head in the namespace, such that it changes if
any chain gains a version, loses one, or has its head altered (`M3.16c`).
Checkpoints are also emitted as INFO lines on a dedicated `audit_checkpoint`
log target — they carry no PHI, only counts and digests, so they can be retained
far longer than ordinary application logs and shipped somewhere patient data
must not go.

**The value is only a witness if it lands somewhere the database cannot reach.**
Logs shipped off-host qualify; logs written to a table in the same database, or
to a disk the same compromised account can rewrite, do not. The library cannot
enforce that, and does not pretend to.

### Never backfill a chain

`upgrade` adds new digest columns but does **not** backfill them
(`M3.16e`). The rows are recoverable and the digests could be computed — but a
chain assembled after the fact attests only that the rows look consistent *now*,
which is exactly what an attacker who rewrote them would produce. Verification
reports the new chain as beginning where its first digest appears.

Manufacturing evidence is worse than admitting its absence.

## Append-only, enforced by the database

`init` emits a `BEFORE UPDATE OR DELETE` trigger on every history table that
raises an exception (`M3.17`). The documentation also describes the
`REVOKE UPDATE, DELETE` grants a deployment applies to the application role.

Both, not either. A revocable grant and an in-database guard fail differently,
and the point is defence that survives an application bug.

## Erasure

GDPR Art. 17 is the one sanctioned deletion, and it is explicit (`M3.18`):

```rust
// The reason travels on the Audit, not as a separate argument: it is recorded
// on the tombstone the same way it is recorded on every other write, so an
// erasure cannot be attributed differently from a normal change.
let audit = Audit::cli().with_reason(Some("GDPR Art.17 request #4711".into()));
store.purge("Patient", "example", &audit).await?;
```

History rows are removed and replaced by a **tombstone** recording who purged
what, when, why, and the chain it terminated — so an erased record leaves a
*verifiable hole* rather than a silent one. Run on SQLite, the three history
rows of the example above were erased (`versions_erased: 3`), one tombstone row
with `op = X` and the reason remained, and `verify_audit` still reported no
break. The library call takes no separate acknowledgement: the `Audit` and its
reason are the record, and who may call it is the caller's decision.

## Availability by port

| | pg | sqlite | mysql | mariadb | mssql | oracle |
| --- | :-: | :-: | :-: | :-: | :-: | :-: |
| history, vread, audit envelope | • | • | • | • | • | • |
| `verify_audit` (incl. counter-signatures) | • | • | • | • | • | • |
| `purge` | • | • | • | • | • | • |
| `emit_checkpoint` | • | • | — | — | — | — |
| `chain_witness` | • | • | — | — | — | — |
| `resign_history` | • | • | — | — | — | — |

All six ports now ship Store-level crates implementing history, hash-chain
verification, counter-signature verification, and erasure (`M3.15`–`M3.18`),
using the shared canonical serializer (`canon.rs`, closing **F-07**). For which
guarantees are live-tested versus unverified on each engine, consult the
[conformance matrix](../spec/databases/conformance-matrix.md) — shared code is
not evidence that a port has been exercised against its live engine.

## What was run

The `put`, `delete`, `get`, `vread`, `history`, `verify_audit`,
`chain_witness` and `purge` calls on this page were run in that order on
2026-12-10 against a `fhir-sqlite` 0.6.12 store, and the results stated are
what came back. Not run for this check: the keyed tag and key files,
`log_access`, `upgrade`, the grants, and any other engine.

## Next

- [Tutorial 6 — porting to a new database](tutorial-06-porting.md)
- [The trust boundary](trust-boundary.md) — the one table version of all this
