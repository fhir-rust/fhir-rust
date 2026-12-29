# 14. MariaDB dialect

**Status: ratified.** Ratified 2026-12-16 (`X15.9`); covers every `X15.6` item
against live-verified engine behavior.

This annex records where the MariaDB port departs from the
[monorepo core](../../spec/databases/index.md), and — as importantly — where it
does not. Requirements are numbered `M14.x` and use RFC 2119 keywords. Every
departure MUST preserve the invariants that are not about SQL at all:
round-trip fidelity (section 4), search semantics (section 6), and the history
hash chain (section 12).

Target: MariaDB 10.6 or later, InnoDB, `utf8mb4`. Window functions, `LATERAL`
derived tables, `JSON_TABLE`, and `SIGNAL` are all assumed.

## Relationship to fhir-mysql

This project began as a fork of the sibling `fhir-mysql` port, but the two are
**independent from here on**.

- **M14.0a** This port SHOULD use whatever MariaDB does best, and MUST NOT
  restrict itself to syntax MySQL also accepts. Divergence is expected, not a
  defect to be reconciled.
- **M14.0b** A schema installed by this port is **not** required to be readable
  by `fhir-mysql`, and vice versa. The emitted SQL will differ. No requirement
  anywhere in this specification depends on the two being interchangeable, and
  nothing should be held back to keep them so.
- **M14.0c** What the two ports MUST continue to share is *behaviour*, not SQL:
  round-trip fidelity (section 4), search semantics (section 6), and the
  canonical form the hash chain commits to (M14.19/M14.20). Two servers must
  answer a FHIR® request identically; how they spell the DDL is their own
  business. This is what makes divergence safe — the conformance suite, not the
  schema text, is the shared contract.

### Divergences taken

- **M14.0d** `CREATE OR REPLACE TRIGGER` is used for the append-only guards.
  MySQL has neither `OR REPLACE` nor `IF NOT EXISTS` for triggers and must emit
  a `DROP` first; MariaDB does not, so each guard is a single idempotent
  statement — the PostgreSQL original's exact shape.
- **M14.0e** `ALTER TABLE … ADD COLUMN IF NOT EXISTS` is used for the history
  audit envelope, so the upgrade path is idempotent and callers may apply it
  blindly. This restores a property the PostgreSQL original had and the MySQL
  port cannot offer: there, the caller must first diff against
  `information_schema.columns`.
- **M14.0f** `utf8mb4_nopad_bin` is the exact-comparison collation, MariaDB's
  own NO PAD binary collation. This is a correctness requirement, not a
  preference: the obvious `utf8mb4_bin` is **PAD SPACE**, under which
  `'Smith' = 'Smith '` evaluates true — which would silently widen `:exact`
  matching and weaken primary-key identity. PostgreSQL's `COLLATE "C"` does not
  pad. MySQL spells the same property `utf8mb4_0900_bin`, which MariaDB also
  accepts but which is not its native name.

### Divergences available but not taken

- **M14.0g** `RETURNING` on `INSERT` and `DELETE` (MariaDB 10.5+) has no MySQL
  equivalent and SHOULD be used by the store layer to avoid a round trip when
  reading back `version_id`. Not yet done — see T64.
- **M14.0h** MariaDB `SEQUENCE` objects could replace `AUTO_INCREMENT`. There is
  no benefit here: the two `seq` columns are append-only counters with no
  ordering requirement across tables, so this MUST NOT be adopted merely because
  it is available. Divergence is permitted, not mandatory.
- **M14.0i** MariaDB system-versioned tables (`WITH SYSTEM VERSIONING`) look
  like a natural fit for FHIR history and MUST NOT be used for it. History here
  is not merely a temporal record: every version carries an audit envelope and
  two hash chains computed by the application (M3.15, M3.16), and the rows must
  be append-only *and* individually erasable under M3.18. Ceding row lifetime to
  the engine would put the chain's inputs outside the application's control.

## What does not change

- **M14.1** `fhir-mariadb-gen` MUST NOT change. Its two dialect-looking
  constants are already correct for MariaDB: `PG_MAX_IDENT = 63` is *tighter*
  than MariaDB's 64-character identifier limit, and `SPLIT_WIDTH = 150` is well
  below MariaDB's 1017-column ceiling. Identifier fitting and table splitting
  carry over unmodified.
- **M14.2** `shred.rs`, `reconstruct.rs`, `value.rs`, `fold.rs`, and `model.rs`
  MUST NOT change. They operate on Rust types and never emit SQL.
- **M14.3** `chain.rs` MUST NOT change except as required by M14.16.
- **M14.4** The transport surface MUST stay encrypted and verifying by
  default, in this port's own mechanism (amended 2026-08-06; **F-54**).
  Unlike the SQLite port, MariaDB is a network server, so there is a link to
  protect — but not with the PostgreSQL original's machinery: the store reads
  `FHIR_MARIADB_SSL_MODE` in MariaDB's own `--ssl-mode` vocabulary (not
  libpq's `sslmode`/`PGSSLMODE`) via `ssl::SslMode`, defaulting to
  `VERIFY_IDENTITY`. The [live tests](../crates/fhir-mariadb-store/tests/main/ssl_live.rs)
  cover the untrusted certificate. The [TLS-only test](../scripts/test-tls.sh)
  exercises the default with a trusted CA and checks that the server refuses
  plaintext (T32, T72). The library binds no listening socket.

## Accent and case folding

- **M14.5** The port MUST NOT emit a `_norm` SQL function. In the PostgreSQL
  original the function `fhir_postgresql_norm` is emitted into the schema but
  never called: folding is performed in Rust by `fold::fold` on the write path
  (the shredder fills the materialized `_norm` column), on the read path (the
  search term is folded before binding), and in the upgrade backfill. Every
  index is on a plain materialized column, not a function expression.
- **M14.6** The port MUST NOT substitute a MariaDB accent-insensitive collation
  (`utf8mb4_0900_ai_ci`) for the folded column. It is tempting — MariaDB can do
  accent- and case-insensitive comparison natively and indexably — but it would
  put the fold rules in the server, where they can no longer be guaranteed to
  agree with `fold::fold`. Two folding implementations that disagree produce a
  patient who cannot be found, which is precisely the failure `fold.rs` exists
  to prevent. Folding stays in Rust.
- **M14.7** Conversely, `ColTy::TextC` MUST map to an explicitly binary
  collation. MariaDB's *default* collation is accent- and case-insensitive, so a
  column declared plain `TEXT` would silently acquire fuzzy equality — the
  opposite of what `text COLLATE "C"` means, and enough to break `:exact`
  matching, primary-key identity, and the prefix range scans in section 6.

## The `ords` column

- **M14.8** `ords` MUST be a `VARBINARY(255)` column, on the `Elem`, `Ext`, and
  `Deep` table kinds. It MUST NOT be modelled as a set of fixed ordinal
  columns, nor as a normalized side table. (`Contained` carries a scalar
  `ord smallint`, not `ords`; that becomes `SMALLINT` and is unaffected.)
- **M14.9** The stored image MUST remain the array literal produced by
  `fmt_ords` — `{1,2}`, `{}`, `{-1,3}` — so that `fmt_ords` and `parse_ords`
  are unchanged and a database can be compared value-for-value against a
  PostgreSQL instance. `VARBINARY` rather than `VARCHAR` because the image is
  pure ASCII, making it one byte per character against the index key budget of
  M14.12, and because binary comparison is exact by construction.

  *Rationale.* `ords` looks like the hardest thing to port and is not. The
  database never orders, compares, subscripts, or unnests it: there is no
  `ORDER BY ords` anywhere in the tree, no `@>`, `&&`, `array_length`, or
  `unnest` applied to it, `search.rs` does not mention `ords` at all (child
  tables correlate on `rid` alone), and reconstruction is order-insensitive by
  construction — rows land in hash maps keyed on `ords` before any resource is
  rebuilt, and array order comes from the numeric value of the last ordinal
  (`reconstruct.rs:38-90`, `:276`, `:414`). Reads are already issued unordered
  and pipelined concurrently, so row arrival order is arbitrary by design. The
  only thing the database does with `ords` is enforce uniqueness as part of a
  primary key and return it intact. It already crosses the wire as text in
  both directions — `($n::text)::smallint[]` on insert, `SELECT "ords"::text`
  on read — so the change is: alter the type in three `CREATE TABLE` branches
  in `ddl.rs`, and drop the three casts and three projections in
  `store/src/lib.rs`.

- **M14.10** Three properties of the value domain MUST survive:
  - **Negative ordinals are meaningful.** When two cyclic `contentReference`
    referrers share one table, the second pushes negated ordinals so paths stay
    unambiguous (`model.rs:211`; 3 such elements in R5, 2 in R4, 1 in R3). The
    domain is `-32767..=-1 ∪ 1..=32767`; `0` never occurs. Any unsigned or
    magnitude-only encoding is wrong.
  - **The empty array is valid and frequent.** Resource-level extensions and
    element ids shred with `ords = {}` into a `NOT NULL` primary-key column.
    Empty MUST remain storable and distinguishable from `NULL` and from every
    other value; note that MariaDB permits the empty string in a `NOT NULL`
    column, so `{}` stores as the two-byte image and no special case is needed.
  - **Depth is unbounded for recursive types.** Non-recursive tables reach
    depth 6 at most in R5, but 23 R5 resource types (18 R4, 13 R3) own
    recursive tables — `Questionnaire.item.item`, `QuestionnaireResponse`,
    `ImplementationGuide`, `StructureMap`, and others — whose depth is
    data-dependent and uncapped.
- **M14.11** Because a primary-key column MUST be bounded in MariaDB, M14.10's
  unbounded depth becomes a real limit rather than a theoretical one.
  `VARBINARY(255)` admits roughly 36 levels of nesting at the worst-case seven
  bytes per level (`-32767,`), and far more in practice. Exceeding it MUST fail
  loudly at shred time with a dedicated error naming the resource and path —
  it MUST NOT be silently truncated, which would collide two distinct rows in
  the primary key and corrupt reconstruction. `push_ord` already has the shape
  for this (it rejects over-long arrays with `"array too long"`).

- **M14.12** **The hardest problem in this port, and it is not `ords`.**
  InnoDB limits an index key to 3072 bytes, and MariaDB cannot index an
  unbounded `TEXT` column at all without a prefix length. The `Ext` and `Deep`
  primary keys both include `path` and `leaf`, which are unbounded `text` in
  the PostgreSQL original:

  - `Ext`: `PRIMARY KEY (rid, path, ords, modifier, ext_ord, leaf)`
  - `Deep`: `PRIMARY KEY (rid, path, ords, leaf)`

  A prefix index MUST NOT be used to satisfy these. A prefix index does not
  enforce uniqueness over the full value, so two rows differing only beyond the
  prefix would be rejected as duplicates — silently losing data that
  reconstruction would then report as an ordinal gap.

  The port MUST therefore replace the natural primary key on `Ext` and `Deep`
  with a surrogate: a `BINARY(32)` column holding a SHA-256 over the
  canonically-joined natural key components, declared `PRIMARY KEY`, with the
  natural columns retained as ordinary columns and a non-unique index on
  `rid` to serve the read path (which only ever filters `WHERE rid = ?`).

  **Open decisions.** (a) Whether `Elem` also needs this — its key is only
  `(rid, ords)`, which at `VARCHAR(64)` + `VARBINARY(255)` fits comfortably, so
  probably not, and keeping the natural key where possible is preferable. (b)
  Whether `rid` should be `VARCHAR(64)` with the `ascii` charset: the FHIR `id`
  type is constrained to `[A-Za-z0-9\-\.]{1,64}`, so 64 ASCII bytes is exact
  and spec-faithful rather than an arbitrary cap. This SHOULD be adopted.
  (c) Whether the surrogate hash should be a MariaDB `GENERATED` column
  (self-maintaining, but puts the canonical join rule in the server) or
  computed in Rust (consistent with M14.6's reasoning). Rust is recommended,
  for the same reason.

- **M14.13** One user-facing behaviour regresses and MUST be documented rather
  than quietly dropped. `book/src/querying.md:29-30` teaches PostgreSQL array
  idioms to end users: `ords = '{1}'` addresses the first instance of a
  repeating element, and `ords[1] = 1` matches any descendant of the first
  instance. The equality form survives verbatim; the subscript form does not.
  This is the only array subscripting in the repo, and the book MUST be amended
  for this port — with `ords LIKE '{1,%'` offered as the nearest equivalent,
  noting that it is a prefix match on the stored image rather than a typed
  subscript.

## Type mapping

- **M14.14** `col_sql` MUST map `ColTy` as follows.

  | `ColTy` | PostgreSQL | MariaDB |
  |---|---|---|
  | `Bool` | `boolean` | `TINYINT(1)` |
  | `Int` | `integer` | `INT` |
  | `BigInt` | `bigint` | `BIGINT` |
  | `Numeric` | `numeric` | `TEXT` (verbatim `M3.6`; range/order via `CAST(… AS DECIMAL(38,12))` per `M3.6a`) |
  | `Text` | `text` | `LONGTEXT` (`utf8mb4`) |
  | `TextC` | `text COLLATE "C"` | `LONGTEXT COLLATE utf8mb4_nopad_bin` — see M14.0f, M14.7 |
  | `Date` | `date` | `DATE` |
  | `Timestamptz` | `timestamptz` | `DATETIME(6)`, UTC — see M14.16 |
  | `Jsonb` | `jsonb` | `LONGTEXT` — see M14.19/M14.20 |

- **M14.15** FHIR `decimal` cannot be stored as `DECIMAL`: M3.6 requires that
  a decimal's "original textual precision MUST survive round-trip", and
  `DECIMAL(65,30)` returns `1.50` as `1.500000000000000000000000000000` — a
  fixed declared scale cannot preserve a per-value lexical form. `DOUBLE` is
  worse. PostgreSQL satisfies M3.6 with `numeric` alone because `numeric`
  preserves the scale as written.

  Under amended `M3.6a` (2026-12-16, **F-175** closed), this port stores the
  verbatim lexical form in a `TEXT` column and satisfies numeric/quantity range
  and order search via query-time `CAST(col AS DECIMAL(38, 12))`
  (`mariadb_search.rs`). Retrieval reads the verbatim `TEXT` column so
  round-trip lexical precision is exact (a materialized sort column remains an
  optional future indexing optimization, not an open defect).

- **M14.16** `Timestamptz` MUST become `DATETIME(6)` with values normalized to
  UTC in Rust before binding. `TIMESTAMP` MUST NOT be used: it silently
  converts on the session time zone and its range ends in 2038. Fidelity is
  unaffected — under M3.6 the verbatim value already lives in a separate `text`
  column, so this is an ordering key only. The sentinel
  `'infinity'::timestamptz` MUST be replaced by `'9999-12-31 23:59:59.999999'`;
  `+ interval '1 second'` becomes `+ INTERVAL 1 SECOND`, which MariaDB supports
  natively.
- **M14.17** `bytea` MUST become `VARBINARY(n)` where a bound is known and
  `BLOB` otherwise; `bigserial` MUST become `BIGINT AUTO_INCREMENT` (MariaDB
  permits one per table and requires it be indexed); `char(1)` MUST become
  `CHAR(1)`.
- **M14.18** Every generated table MUST stay within MariaDB's 65,535-byte
  row-size limit. `TEXT` and `BLOB` columns cost only their in-row pointer, so
  a 150-column table of `TEXT` is safe; the requirement exists because
  substituting `VARCHAR(n)` for `TEXT` as a local optimisation would silently
  blow the limit on wide tables. `VARCHAR` MUST NOT be introduced for data
  columns without re-checking the row budget.

- **M14.18a** *Amends `M14.18`.* The 65,535-byte limit is not the one that
  binds. InnoDB runs a second, stricter check at CREATE time against the
  row-format page limit (~8,126 bytes with the default `DYNAMIC` format),
  and under it a `TEXT` column is *not* just a pointer: it charges ~41
  bytes (measured by bisection on a live server: 195 `TEXT` columns
  install, 196 fail with `ERROR 1118` — **F-90**). "A 150-column table of
  `TEXT` is safe" therefore held only per expansion, not per table: sibling
  expansions summed past the check. The bound is now enforced where the
  table shapes are decided — the shared generator's `G2.6a` charged-byte
  budget — not in this dialect; this annex's obligation is unchanged from
  `M14.18`'s second half: substituting `VARCHAR(n)` for `TEXT` as a local
  optimisation still requires re-checking the row budget, which `G2.6a`'s
  charge model does not cover.

## Canonical JSON and the hash chain

- **M14.19** This is the port's most consequential departure after M14.12, and
  MUST be settled before any store code is written.

  The history hash chain does not commit to the submitted resource text. It
  commits to *PostgreSQL's* `jsonb` canonical rendering: `store/src/lib.rs`
  computes `(($1::text)::jsonb)::text AS canon`, and `chain.rs:218` states the
  requirement — "`resource` MUST be the **stored** normalized form
  (`jsonb::text`), not the submitted text: `jsonb` reorders keys and rewrites
  number spellings". MariaDB's `JSON` type also normalizes and sorts keys, but
  not by PostgreSQL's rule and not with PostgreSQL's serialization, so the
  bytes differ and every chain would fail verification against a PostgreSQL
  original.

- **M14.20** Canonicalization MUST therefore move out of SQL and into Rust,
  with a single defined serializer used by both the writer and the verifier.

  **RFC 8785 (JSON Canonicalization Scheme) MUST NOT be used.** It is the
  obvious standard to reach for and it is wrong here: JCS §3.2.2.3 serializes
  numbers via ECMAScript `Number::toString`, i.e. as IEEE-754 doubles. That
  renders `1.50` as `1.5` and `123456789012345678901234567890.123` as
  `1.2345678901234568e29` — destroying exactly the decimal precision M3.6
  requires, and making two resources that differ in a clinically meaningful
  decimal hash identically.

  The canonical form MUST instead be:
  - **Object keys** sorted by UTF-8 byte order. (A fresh rule is chosen rather
    than reproducing PostgreSQL's `jsonb` ordering — which sorts by key length
    first, then bytewise — because compatibility with existing chains is
    already being broken and a simple rule is easier to reimplement.)
  - **Numbers** emitted as their parsed lexeme, verbatim. `serde_json` with
    the `arbitrary_precision` feature — already enabled workspace-wide — does
    this: `1.50`, `0.1`, and 30-significant-digit decimals all survive
    unchanged. Note it does normalize an exponent's sign (`1e2` → `1e+2`),
    which is deterministic and therefore acceptable.
  - **Strings** escaped minimally and deterministically: only the escapes JSON
    requires, `\uXXXX` lowercase-hex for control characters, no gratuitous
    escaping of non-ASCII.
  - **No insignificant whitespace**, and no space after `:` or `,`.
  - **Duplicate object keys** are out of scope for the canonicalizer: by the
    time a resource is a parsed value they cannot exist, because the JSON
    parser has already collapsed them (last one wins). Any policy about
    rejecting them MUST be enforced on ingest instead. The canonicalizer is
    consequently **infallible** — every parsed value has exactly one canonical
    form — and MUST NOT carry an error path no caller can reach.

  Implemented as `canon::canonicalize` in the map crate, with the properties
  above pinned by unit tests (`crates/fhir-mariadb-map/src/canon.rs`). It is
  deliberately in the map crate rather than the store crate: it is
  dialect-neutral and depends on nothing but `serde_json`.

  *Consequence, and an argument for doing this upstream.* Once the canonical
  form is Rust-side, a history chain becomes portable: the same resource yields
  the same preimage in PostgreSQL, SQLite, and MariaDB, so a database can be
  migrated between dialects and re-verified. Under the status quo it cannot be.
  This is a breaking change to existing PostgreSQL chains, but the machinery to
  absorb it already exists — `ALGORITHMS` is a versioned array, and
  `resign_history` / `chain-resign` exist to re-sign.

## Namespaces, atomicity, and concurrency

- **M14.21** A PostgreSQL schema maps to a MariaDB *database*. The
  `"{schema}"."{table}"` qualified-name shape therefore survives, with
  backtick quoting substituted for double quotes throughout.
- **M14.22** **The atomic-install guarantee is lost and the spec MUST say so.**
  MariaDB DDL implicitly commits, so the staged install the PostgreSQL original
  performs — build under a temporary schema, then `DROP SCHEMA … CASCADE` and
  `ALTER SCHEMA … RENAME TO` in one transaction — has no MariaDB equivalent.
  `RENAME TABLE` is atomic per statement but cannot practically carry 7,355
  tables.

  `init` installs into the target database in place and records `map_checksum` in
  `fhir_mariadb_meta` as its last step (`G2.5`, **F-166**): a repeat `init` with
  the same checksum returns `0`, a different artifact is refused before any DDL
  runs, and an interrupted install leaves no checksum recorded and fails on retry
  with a message stating that the schema is left partial (`M14.22`). Section 10
  is amended accordingly: an interrupted install leaves partial tables behind
  that an operator has to drop, which is a real operational regression from
  PostgreSQL and MUST be documented rather than discovered.
- **M14.23** `pg_tables` and `information_schema.schemata` introspection MUST
  be replaced by `information_schema.tables` and
  `information_schema.schemata` (which MariaDB also provides).
- **M14.24** The isolation and locking constructs port cleanly, and MariaDB is
  the better fit of the two targets here:
  - `REPEATABLE READ READ ONLY` for `snapshot()` → `START TRANSACTION READ
    ONLY`; InnoDB's default isolation is already `REPEATABLE READ`.
  - `SELECT … FOR UPDATE` → supported natively, unchanged.
  - `SELECT pg_advisory_xact_lock($1)` → `SELECT GET_LOCK(?, ?)`. Note the
    semantic difference that MUST be handled: MariaDB's named locks are
    *session*-scoped, not transaction-scoped, so they MUST be released
    explicitly (`RELEASE_LOCK`) on every path including error paths, rather
    than relying on transaction end.
  - `put`, `delete` and `purge` MUST take a named lock on (schema, type, id)
    before they start their transaction (`H5.4b`). `FOR UPDATE` cannot
    serialise writers of an id that has no current row: InnoDB grants the same
    gap lock to several transactions. The base row is still locked as well,
    because the re-shred takes only that. Named locks are global to the server
    and at most 64 characters, so the name is a digest that includes the schema.
    - The time of a version MUST be taken once these locks are held, and MUST NOT
    be earlier than the previous version's (**F-197**).
- **M14.24a** *(added 2026-12-25, `H5.4b`, `T11.6`)* A conditional write MUST take
  a named lock on its criteria, whatever their order, before the one on the id, and
  MUST run its search again as the first statement of the transaction, so that the
  snapshot is no older than the locks. `transact` MUST take the locks of all its ids
  before the transaction, in one order for all callers, on one connection.
- **M14.25** `SET LOCAL fhir_mariadb.erasure = 'on'` MUST become a MariaDB user
  session variable (`SET @erasure = 'on'`), which is a close analogue. `SET
  LOCAL search_path` MUST be dropped in favour of qualified names, and
  `plan_cache_mode = force_generic_plan` has no equivalent — the EXPLAIN audit
  MUST be rewritten against MariaDB's `EXPLAIN FORMAT=JSON` and its guarantees
  restated, since the forced-generic-plan premise does not hold.
- **M14.26** The append-only history guard MUST be reimplemented as MariaDB
  `BEFORE UPDATE` / `BEFORE DELETE` triggers raising
  `SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = …`, with the erasure escape
  conditioned on M14.25's session variable. plpgsql, `TG_OP`, and
  `current_setting` have no equivalents; note that MariaDB needs one trigger per
  event per table, so the emitted trigger count doubles.
- **M14.26a** *(added 2026-12-23)* `TRUNCATE TABLE` fires no trigger on MariaDB
  and no guard can refuse it. It needs the `DROP` privilege, so the
  application's account MUST NOT hold `DROP` on the schema; install and upgrade
  with a separate account. `REPLACE` fires the `DELETE` trigger and is refused.
  Checked by hand on MariaDB 11.4.13, 2026-12-23
  (**F-215**); no automated test covers either statement.

## Driver and query construction

- **M14.27** The port SHOULD use `mysql_async`. Decision D5's reasoning for
  rejecting `sqlx` — that the SQL is generated and dynamic, so compile-time
  checked queries buy nothing — applies unchanged.
- **M14.28** Placeholders MUST become `?`, and the "everything crosses the wire
  as text with explicit casts" convention MUST be replaced by native typed
  binding. The 65,535-parameter chunking in `insert_shredded` remains correct
  (MariaDB shares that limit) but MUST additionally respect
  `max_allowed_packet`, which bounds total statement size and has no
  PostgreSQL counterpart.
- **M14.29** Query-construction changes, all mechanical:
  - `ON CONFLICT DO NOTHING` → `INSERT … ON DUPLICATE KEY UPDATE` on a
    no-op assignment (preferred over `INSERT IGNORE`, which also swallows
    unrelated errors).
  - `SELECT DISTINCT ON (…)` → `ROW_NUMBER()` in a subquery.
  - `unnest($1::text[])` → `JSON_TABLE`, or a `VALUES` list.
  - `LEFT JOIN LATERAL` → supported natively in 8.0.14+, unchanged.
  - `= ANY($1)` → `IN (…)` with generated placeholders.
  - `ILIKE` → `LIKE` against the folded column from M14.5, *not* against a
    `_ci` collation.
  - `LIKE … ESCAPE '\'` → unchanged, but note MariaDB also treats `\` as a
    string escape, so the pattern needs double-escaping.
  - `ORDER BY … NULLS LAST` → MariaDB has no `NULLS LAST`; it MUST be emulated
    with a leading `ISNULL(col)` sort term.

## Testing

- **M14.30** The test strategy carries over largely unchanged, since MariaDB is
  a server: `*_TEST_DB` still gates the live suite, and CI still supplies the
  database as a service container.
- **M14.31** The `--test-threads=1` constraint MUST be re-evaluated rather than
  copied. It was adopted because concurrent full-schema installs exhaust
  *PostgreSQL's* `max_locks_per_transaction` budget; MariaDB's DDL does not take
  transaction-scoped locks the same way, so the constraint may be unnecessary —
  but MariaDB has its own table-count and metadata-lock pressures, so this MUST
  be measured, not assumed.
- **M14.32** `concurrency.rs` SHOULD port with only the locking-primitive
  substitutions of M14.24, since MariaDB is genuinely multi-writer. The
  session-scoped `GET_LOCK` semantics of M14.24 MUST have their own test.

## Upgrade

*Added when `upgrade` landed here, closing this port's share of **F-15**.*

- **M14.33** `init` MUST record the **map asset itself** in `fhir_mariadb_meta`,
  gzipped and hex-coded under `map_asset`, alongside `map_checksum` and
  `fhir_version`.

  This is what makes an upgrade possible at all: an upgrade diffs the installed
  map against the current one, and a checksum says only *that* something
  changed, never *what*. Hex rather than base64 to match every other port byte
  for byte.

  An install predating this MUST be refused with a message distinguishing it
  from "not installed" — the remedies differ, `init` versus a reload.

- **M14.34** `fhir_mariadb_meta`.`value` MUST be `LONGTEXT`, not `TEXT`.

  MariaDB's `TEXT` caps at 65,535 bytes. The hex-coded R5 map asset is **about
  2.4 MB** — 37x over — so `M14.33` is impossible in a `TEXT` column: the insert
  fails outright in strict mode, and in a non-strict configuration it
  **truncates**. A truncated map asset still decodes far enough to look like a
  map and would produce a *wrong diff*, which is the worst failure an upgrade
  can have. `TEXT` was what the column had before this revision, so no installed
  database can hold an asset; those must be reinstalled.

- **M14.35** An upgrade MUST report how many statements it had already applied
  when one fails.

  MariaDB commits DDL implicitly (`M14.22`), so an upgrade that fails partway
  leaves a schema that is neither the old one nor the new one. Unlike
  `fhir-sqlite`, where the whole upgrade is one transaction, that cannot be
  prevented here — so it MUST be *reported*, naming the count, the fact that
  those statements remain, and the failing statement.

- **M14.36** The reconcile step MUST filter the access-log index statements
  against `information_schema.statistics`, and the history audit envelope
  against `information_schema.columns`.

  `schema_wide_objects` is only partly idempotent: its two tables carry
  `IF NOT EXISTS`, its three indexes do not, because the emitter writes a bare
  `CREATE INDEX` — MariaDB *does* support `CREATE INDEX IF NOT EXISTS`, and the
  emitter simply does not use it. Re-applying the list wholesale therefore fails with
  `Duplicate key name` on the second run (**F-28**). The doc comment on that
  function claimed unqualified idempotence until F-28; nothing had noticed
  because nothing re-applied the list.

  Both filters MUST be computed **after** the additive statements have been
  applied, not before. A history table created moments earlier by `create_table`
  already carries the audit envelope, so a filter built beforehand emits an
  `ADD COLUMN` for every column that table is about to gain and fails with
  `Duplicate column name 'actor'`. This was written the wrong way round first
  and a live server is what caught it.

- **M14.37** The `_norm` backfill (`L13`, `L14`) MUST run as **part of** the
  upgrade, not as a step afterwards. An upgrade that adds a folded column
  without populating it leaves every existing row NULL, and since every
  non-`:exact` string search compares that column, those resources silently stop
  matching their own values.

  It MUST fold distinct *values* rather than rows, in bounded batches, selecting
  only rows still NULL — which is what makes it resumable.


- **M14.38** The `O10.4c` re-shred MUST run as **one transaction per
  resource**, and the upgrade as a whole is **reported-partial, not atomic**.

  This is `M14.22` reaching migration: MariaDB commits DDL implicitly, so an
  upgrade cannot be a single transaction and a failure part-way already leaves
  a schema that is neither the old one nor the new one — which `M14.35`
  requires be *reported*, with how many statements had been applied. The
  re-shred inherits exactly that and adds one guarantee of its own, which the
  storage engine can give even though the DDL cannot: each resource moves
  inside an InnoDB transaction, so **no resource is ever half-carried**.

  What a deployment MUST be told, in the documentation as well as here:

  - **Nothing is dropped until every moved source is verified empty**, in the
    same call, so a failure leaves the data in place and the old columns
    readable.
  - **Rerunning resumes** (**F-179**). The plan MUST be made against
    `information_schema` as well as the recorded map, so that tables, columns
    and indexes an interrupted run already added or dropped are left out. A
    table or column of the right name but another shape MUST be refused, not
    adopted. A resource already carried re-shreds to itself and costs a read.
  - **One upgrade of a schema runs at a time**, held by a named lock. A rerun
    waits for a statement the interrupted run left executing on the server.
  - **Search is refused until it is complete** (`L13`, **F-186**, **F-189**).
    The new checksum, `fold_version` and `backfill_pending` MUST be recorded in
    one transaction, together with emptying the `_norm` values an older fold
    wrote; `backfill_pending` is removed only once the backfill has finished.
    Until then `search_ready`, and `init` with an equal checksum, MUST refuse.
  - **No older build may write after the upgrade.** It would store values folded
    the old way, which nothing marks as stale.
  - **Reads of un-carried resources under-return the moved element while it
    runs.** Once the additive DDL has landed, a resource not yet carried
    reconstructs under the new map, which no longer reads the old column. The
    window closes when the last resource is carried. SQLite has no such window
    because its whole upgrade is one transaction (`fhir-sqlite M14.31`);
    PostgreSQL has the same window for the same reason as here
    (`fhir-postgresql M14.29`). `M14.x` is per-port under `C0.7`, so those
    citations are qualified by port and a bare number in this annex means this
    annex.

  The third point is the one that a dialect story is tempted to omit. `O10.4`
  requires each dialect to state its failure story; stating only the two
  reassuring halves would satisfy that on paper and not in fact.

- **M14.39** Every session MUST carry a statement time limit, 30 s unless
  `FHIR_MARIADB_STATEMENT_TIMEOUT_MS` or `connect_with_timeout` sets another
  (**F-191**). An unusable value, zero included, MUST be refused (`O10.8a`).

  The limit is `max_statement_time`, in seconds, which MariaDB applies to
  statements of every kind, writes and DDL included.

  Work whose length follows the size of the data (`init`, `upgrade`,
  `backfill_norm`, `drop_schema`, `verify_audit`, `chain_witness`,
  `resign_history`) MUST run without the limit, on a connection that is reset
  before anything else uses it.

- **M14.40** *(added 2026-12-23, audit **F-216**)* Token indexes MUST lead with
  the code: `(code, system)`. MariaDB 11.4 did not skip over a leading system: on
  300,000 rows a bare code took 60 ms, and 2 ms with the code first. A search for a
  system alone then scans the child table. Each base table MUST have an index on
  `last_updated`, and each history table one on `(last_updated, version_id, id)`, the
  order a history page is read in (*added 2026-12-25*). `upgrade` MUST compare indexes with the catalogue, not with the
  installed map, because they can change while the map does not, and MUST drop a
  replaced index only after its replacement exists.

- **M14.41** *(added 2026-12-25, audit **F-224**)* A column that holds a FHIR®
  string of any length MUST be `LONGTEXT`: every `Text` and `TextC` column, and
  `url` and `v_text` of the extension and deep tables. `TEXT` ends at 65,535
  bytes, and an attachment is often larger. `Numeric` stays `TEXT`. `upgrade`
  MUST compare the live columns with the catalogue and widen those an older
  version made, because the map does not record the difference. A `TEXT` column
  that an interrupted upgrade of an older version left (`M14.38`) MUST be taken as
  the column meant, and widened. MariaDB rebuilds each
  table to do so.

  What bounds a resource now is the server's `max_allowed_packet` (by default
  16 MiB on MariaDB 11.4), which each statement has to fit in, the history copy of the whole
  resource included. A larger resource is refused, not cut.

## X15.6 dialect checklist

1. **Engine floor (`S1.4`):** MariaDB 10.6+ (CI tests 11.4). Set by `CREATE OR
   REPLACE TRIGGER` (`M14.0d`), `ADD COLUMN IF NOT EXISTS` (`M14.0e`), window
   functions, `JSON_TABLE`, `SIGNAL`, and NO PAD `utf8mb4_nopad_bin` collation
   (`M14.0f`).
2. **Namespace mechanism (`S1.2`):** Each FHIR® release (`r5`, `r4`, `r3`) maps
   to its own MariaDB database (`M14.21`).
3. **`ColTy` binding (`M3.6`):** Full table in `M14.14`. `Numeric` binds `TEXT`
   to satisfy `M3.6`, with numeric range/order search via query-time
   `CAST(… AS DECIMAL(38, 12))` per `M3.6a` (**F-175** closed); `TextC` binds
   `LONGTEXT COLLATE utf8mb4_nopad_bin` (`M3.6b`, NO PAD binary); `Jsonb` binds
   `LONGTEXT` verbatim (`M3.6c`, not `JSON`, so neither keys nor numbers
   re-normalize — `M14.19`).
4. **`ords` binding (`M3.4a`):** `VARBINARY(255)` storing `{d1,d2,…}` (`M14.8`–
   `M14.11`); negative ordinals and `{}` empty arrays survive natively, and
   `ddl::ORDS_MAX_BYTES = Some(255)` rejects deeper recursive paths at shred time
   before SQL (**F-177**).
5. **Install atomicity (`G2.5`):** DDL commits implicitly (`M14.22`, non-atomic);
   `init` writes `map_checksum` last in `fhir_mariadb_meta` so repeated same-map
   calls are no-ops (`0`), mismatched maps fail before DDL, and an interrupted
   install fails explicitly as partial (**F-166**). An installed schema that is
   not `search_ready` is refused (`M14.38`).
6. **Snapshot isolation (`db:R4.5`):** InnoDB `REPEATABLE READ` via `START
   TRANSACTION READ ONLY` (`M14.24`).
7. **Write serialization (`H5.4`):** a `GET_LOCK` named lock per resource id,
   then `SELECT … FOR UPDATE` row locking within InnoDB transactions
   (`M14.24`, **F-24**, **F-196**).
8. **Append-only enforcement (`M3.17`):** Per-table `CREATE OR REPLACE TRIGGER`
   `BEFORE UPDATE` and `BEFORE DELETE` guards (`M14.0d`) raising
   `SQLSTATE '45000'` unless session variable `@fhir_mariadb_erasure` is set
   (`M14.25`, `M14.26`).
9. **Index limits (`P6.4a`):** InnoDB 3072-byte index key cap and no full `TEXT`
   key without prefix length — search indexes use prefix lengths while `Ext` and
   `Deep` use SHA-256 `BINARY(32)` surrogate primary keys (`M14.12`, `M14.18a`);
   `TEXT_ADJUNCTS = false` (`U9`).
10. **Paging and placeholders:** `LIMIT ? OFFSET ?` (plus keyset cursor on
    `search_page`) and `?` positional placeholders (`M14.28`).
11. **Transport security (`O10.7`):** TLS required and verified by default
    (`FHIR_MARIADB_SSL_MODE` defaulting to `VERIFY_IDENTITY` over `rustls`,
    `M14.4`, **F-54**).
12. **Unmet core requirements (`C0.12`):** `G2.5` atomic DDL rollback on
    mid-install failure (`M14.22`), `M3.4a` depths above 255 bytes (`M14.11`,
    **F-177**).

---

Part of the [fhir-mariadb specification](index.md), which is part of the
[fhir-databases specification](../../spec/databases/index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
