# CLAUDE.md — fhir-mariadb

Start with [`AGENTS.md`](AGENTS.md) in this directory, then
[`../CLAUDE.md`](../CLAUDE.md) for the monorepo-wide traps.

**Engine:** MariaDB 11.4 · **Level:** Store

Three things to know before editing anything here:

1. The pure-Rust core in `map/src` and `gen/src` is byte-identical across all
   six ports. Change it in all six or not at all (`X15.1`, `W16.7`).
2. Version-guarded writes (`put_audited`, `delete_expected_audited`) exist since 0.7.4, conditional operations and `transact_audited` since 0.7.5. Each takes its named locks before the transaction, criteria first, then ids in order (`M14.24a`). `upgrade` and
   `backfill_norm` **do** exist now (**F-15** closed here) — note `M14.36`:
   MariaDB has no idempotent `CREATE INDEX` as emitted, so the reconcile step
   filters against `information_schema`, and both filters run *after* the adds.
   The live suites need a DSN — `scripts/db.sh up` prints it; they found F-20,
   F-21, F-23, F-24 and F-28.
3. Normative behaviour is [`../spec/`](../spec/databases/index.md), not this directory.
   Check [`../spec/audit.md`](../spec/databases/audit.md) before reporting a defect — it
   may already be tracked.
