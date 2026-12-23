# 10. Operations

Requirements marked **[service]** describe a service layer that does not exist
in this monorepo (`C0.17`). They are retained because the obligations bind
whatever service is eventually built, and a port is not non-conformant for
lacking them.

- **O10.1** **[service]** A service exposes liveness and readiness endpoints off
  the FHIR® base paths, and Prometheus metrics on a separate configurable port
  (request counts/latencies by route, pool stats, per-resource-type row counts).
- **O10.2** Structured logging via `tracing` (JSON in production); every
  operation gets a correlation id. **Logs MUST NOT contain resource content
  (PHI) at default level.** This half is in force for the library: the store
  logs, and a store that logs a patient's name at `debug` has put PHI in a
  system with different retention, different access control, and different
  export paths from the database. `T11.7` is its test.
- **O10.3** **[service]** Connection pooling; pool exhaustion returns 503 with
  `Retry-After`, never queues unboundedly. Statement timeouts are set per pool
  connection. The statement-timeout half is in force wherever a port opens
  connections: an unbounded statement is an unbounded hold on a snapshot
  (`R4.5`) and on a row lock (`H5.4`). The limit MUST apply however the
  connection was configured, a DSN included. Work whose length follows the size
  of the data (`upgrade`, a backfill, chain verification) MUST run without it.
  *Amended 2026-12-23 (audit **F-191**).*
- **O10.4** Schema migrations: a metadata table records artifact versions;
  `init --upgrade` applies generated migration DDL between artifact versions
  transactionally where possible, and refuses destructive changes without an
  explicit acknowledgement. Every release documents its migration.
- **O10.4a** A migration that changes **stored derived values** MUST provide a
  backfill, and MUST NOT be deployable without one. The folded `_norm` columns
  (`P6.6`) are the live case: shipping a corrected fold against a database
  written under the old one leaves stored values that match neither the old
  spelling nor the new, so searches that worked before the fix stop working
  after it. Deploying such a change without backfilling is worse than not
  fixing the bug.
- **O10.4b** *Extends `O10.4`.* A **moved column is not a drop.** When a
  map change relocates an element between tables (`G2.6a`'s force-split is
  the live case — **F-90**), the generic diff expresses the move as an ADD
  in the new table plus a DROP in the old, and `O10.4`'s acknowledgement
  flag was defined for *abandoning* data, not for relocating it. `upgrade`
  MUST therefore detect a dropped column — or a column of a dropped table —
  whose element path reappears in another table, check whether the source
  holds data, and refuse a data-bearing move by name **independent of the
  destructive acknowledgement**; the refusal names the disposition
  (re-put the affected resource types through the new artifact, or
  reload). A move whose source is empty proceeds: that drop abandons
  nothing.
- **O10.4c** *Extends `O10.4b`.* The migration that carries data across a
  relocation is **resource-level re-shred**, never hand-written per-column
  SQL: for each resource of an affected type, reconstruct under the
  *stored* old map (`G2.5`'s asset is what makes this possible), delete
  its rows, shred under the new map, and verify the new-shape
  reconstruction is byte-identical to the old before anything is dropped —
  a per-resource proof built from the same round-trip machinery the whole
  conformance suite already exercises, not new code trusted with data.
  `version_id` and `last_updated` are preserved and **no history entry is
  written**: a representation change is not a new version, and the hash
  chain commits to canonical resource bytes, which do not change. The
  re-shred requires explicit opt-in separate from the destructive
  acknowledgement; it runs after additive DDL (the new tables must exist)
  and before destructive DDL (the old columns must still be readable), and
  the `O10.4b` data check re-runs after it, inside the same failure
  domain, so a miss aborts rather than drops. Each dialect states its
  failure story the way `O10.4` already demands: one transaction where
  the engine allows it, resumable or reported-partial where it does not.
- **O10.4d** *(added 2026-12-05, audit **F-144**)* The re-shred MUST lock a
  resource against writers **before** reading it, and hold the lock until the
  rewrite commits. Read first, and a write landing in between is overwritten
  with the older content under the newer version, which `O10.4c`'s comparison
  cannot see.

- **O10.4e** *(added 2026-12-05, audit **F-145**)* The re-shred MUST rewrite only
  a resource that, under that lock, holds data in at least one moved source
  column; the count it reports is of those. A resource with none has nothing to
  carry, and may already be in the new shape, saved by a writer using the new
  map: read with the old map and rewritten, it would lose what was relocated.
  **Writers still using the old map MUST be stopped:** a write into a moved
  column after the empty-source check and before the drop is lost with the
  column.

- **O10.5** **[service]** TLS: production deployments terminate TLS at a
  fronting proxy, or in-process behind a `tls` feature (rustls). A service binds
  localhost by default; binding non-loopback requires explicit acknowledgement.
  Authentication and authorization (SMART on FHIR, OAuth) are explicitly out of
  scope for a service core and delegated to the deployment perimeter; the spec
  requires documenting this boundary.
- **O10.6** Backup and restore is the engine's own (`pg_dump`/PITR, a copied
  SQLite file, `mysqldump`/binlog, `BACKUP DATABASE`, RMAN). The documentation
  MUST state the invariant that a consistent snapshot is always a valid store,
  and MUST name the engine's mechanism rather than another engine's.
- **O10.7** **The database connection carries PHI and MUST be encrypted**,
  except where the connection does not leave the process. A port connecting over
  a network MUST support the engine's TLS modes, MUST default to verifying the
  server certificate, and MUST document which mode is the production setting.
  Starting a networked service over an unencrypted database connection MUST
  refuse without an explicit override: the two halves of the trust boundary are
  decided together or not at all.
- **O10.7a** Where a port's own code configures TLS, the connection MUST offer
  the hybrid post-quantum key exchange `X25519MLKEM768` and prefer it, and MUST
  keep classical groups on offer: refusing a peer for being old is the
  deployment's decision. A provider the application installed is left in place.
  A port that cannot do this declares an `M14.x` departure. What the *server*
  negotiates is the server's configuration, and no port may claim a link is
  post-quantum on the client's account
  ([inventory](../../doc/post-quantum-cryptography.md)).

  An embedded engine (SQLite) has no connection to encrypt, and its annex MUST
  say so rather than leave a TLS requirement standing unmet. Its equivalent
  obligation is at-rest: the database file carries PHI and its permissions and
  storage encryption are the deployment's to set.

- **O10.8** **[service]** Resource limits are enforced at the edge, not only at
  the pool: a per-request timeout, a bounded concurrency limit, and a maximum
  in-flight request count, all configurable, all shedding load as 503 with
  `Retry-After` rather than queueing. Pool size is configurable, not a
  compiled-in constant.
- **O10.9** **[service]** Metrics and health endpoints MUST be servable on a
  separate bind address from the FHIR API, so operational endpoints are not
  exposed to the same network as clinical data. Latency MUST be reported as a
  histogram, not a running total, so p99 is answerable.
- **O10.10** Releases ship supply-chain evidence: `cargo deny` (advisories,
  licenses, bans) and `cargo audit` in CI, a CycloneDX SBOM per release
  artifact, and checksums for every published binary. This is the IEC 62304 /
  FDA cybersecurity expectation for a component handling clinical data, and it
  is cheap to keep green from the start.
- **O10.11** A published version MUST match the source that claims it. A
  crates.io version is immutable, so a tree carrying an already-published
  version number MUST be byte-identical to what was published, and CI MUST fail
  otherwise.

  Without the check the divergence is invisible: every local build resolves the
  path dependency and never fetches the registry copy, so the tree stays green
  while the artifact someone downloads is different code. It surfaces only when
  a third party packages a dependent, as an error about code they did not write.
  For a component handling clinical data, "the released artifact is the reviewed
  source" is the claim the whole audit trail rests on — `O10.10`'s SBOM
  describes the artifact, and it is worth nothing if the artifact is not the
  source.

- **O10.12** A port's local development script and its CI pipeline MUST
  provision the **engine that port targets**, at the version its annex declares.
  A pipeline that starts a substitute engine produces green builds and no
  evidence (`C0.10`), and is worse than having no live gate, because the summary
  says the gate passed. Originating defect **F-06**, fixed; the per-family
  workflows were also inert in the monorepo until consolidated to the root
  (**F-49**, 2026-08-06) — the [conformance matrix](conformance-matrix.md)
  `O10.12` row records the current state.

---

Part of the [fhir-databases specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
