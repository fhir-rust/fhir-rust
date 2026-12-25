# 5. Versioning and history

- **H5.1** Every create/update/delete increments `version_id` and appends one
  row to `<resource>_history(id, version_id, last_updated, op, resource)` where
  `op` ∈ C/U/D and `resource` is a `Jsonb` column (`M3.6c`). History is an
  immutable audit archive; a whole-resource snapshot is acceptable there because
  it is written once and read only by vread, history, and audit.

  This is the sanctioned exception to fully relational storage: normalizing
  every historical version would multiply the hardest part of the system for no
  query benefit. The "not merely JSON" constraint governs live queryable data,
  which stays fully relational.

- **H5.2** Delete is soft at the interface level (history row with `op = D`;
  base and child rows removed); a deleted id's history remains readable.
- **H5.3** vread serves any historical version from history; read serves the
  current version reconstructed from the relational tables. A checksum
  comparison between the two paths is part of the test suite, not runtime.
- **H5.4** `version_id` MUST be assigned under a lock that serializes writers
  for a given resource id, so two concurrent writers cannot be handed the same
  version. The lock is the same one the chain append relies on (`M3.16`): the
  digest of version *n* commits to the digest of version *n−1*, so a race that
  interleaved two appends would produce two rows claiming the same predecessor
  and a chain that verifies for neither.
- **H5.4a** A version precondition and the write it guards MUST be one database
  transaction: the check, the mutation and the history append commit together
  or not at all, and the guarantee MUST hold between independent handles and
  processes, not only between tasks sharing a store object. Of N writers
  presenting one expected version, exactly one succeeds and each of the others
  receives the version conflict, not a lock or constraint error from the
  engine. `0` means "must not exist yet", under the same terms. A writer that
  waits longer than the engine's configured lock timeout MAY fail with the
  engine's error; it MUST NOT have written.
- **H5.4b** The lock of `H5.4` MUST hold for every operation that changes a
  resource id's current version, delete and erasure included, and for an id
  with no current row. A conditional create or delete MUST match its criteria
  and act in that same transaction, and a conditional delete MUST NOT delete a
  resource that has stopped matching by the time it is locked.
- **H5.4d** A conditional create or delete MUST refuse criteria that are empty,
  or that hold a value, or one alternative of a value, that is empty once folded.
  Such criteria match every resource, so the operation would act on whichever
  one happened to be alone. *Added 2026-12-06 (audit **F-156**).*
- **H5.4e** `expected_version = 0` (`H5.4a`, `If-Match: W/"0"`) and
  `conditional_create` (`If-None-Exist` matching nothing) mean **"no active
  current resource exists at this id"**: they MUST succeed both when the id has
  never existed (`Unknown`, writing `version_id = 1`, `op = 'C'`, `Created`) and
  when the id's latest state is deleted with no current row (`Deleted(v)`,
  recreating it at `version_id = v + 1`, `op = 'C'`, `Created`, preserving prior
  history `1..=v`), and MUST fail with the version conflict for expected version
  `0` (`H5.4a`) and write nothing when an active current row exists (`Live(v)`).
  A create that answers "created" after writing over a live record has destroyed
  the current state of that record and told the caller the opposite. *Added
  2026-12-10 (audit **F-170**); amended 2026-12-16 per `C0.22` and owner
  decision, driven by `fhir-postgresql` (Reference) and standard FHIR®
  `PUT`-after-`DELETE` semantics.*
- **H5.4f** `last_updated` MUST be read from the clock after the writer holds the
  lock of `H5.4`, and MUST NOT be earlier than that of the id's previous version:
  a clock that reads earlier is overruled by it. Otherwise a writer that waited
  commits a later version with an earlier time, and a client that polls with
  `_since` never receives it. *Added 2026-12-25 (audit **F-226**).*
- **H5.4g** A conditional create whose criteria match nothing MUST refuse a
  resource of another type than the criteria are for, and write nothing. The
  criteria would never match what was written, so every repetition would create
  one more. *Added 2026-12-25 (audit **F-230**).*
- **H5.4c** A store that offers a guarded write (`put_audited`) MUST offer the
  guarded delete (`delete_expected_audited`) on the same terms (`H5.4a`,
  `H5.4e`): the expected version is checked inside the deleting transaction, a
  mismatch is the same version conflict, and a refused delete removes nothing
  and appends no history row. With no current version (`Unknown` or
  `Deleted`), `expected_version = Some(0)` succeeds reporting that nothing was
  deleted (`false`); a non-zero expectation conflicts (`H5.4a`). Without an
  expectation it behaves as the unguarded delete.

---

Part of the [fhir-databases specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
