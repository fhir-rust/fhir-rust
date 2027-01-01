# 6. Search

- **P6.1** All standard SearchParameters of each version MUST be compiled by the
  generator into SQL predicate templates over the normalized columns. Search
  types supported: token, string, date, number, quantity, reference, uri;
  composite and special parameters MAY be deferred (documented per parameter in
  generated docs).
- **P6.1a** A parameter MUST compile every element its expression names that
  can hold a value the parameter matches. Where one cannot be compiled, the
  whole parameter MUST be refused as unsupported (`P6.5`), not searched over
  the rest: that answer leaves out matches and does not say so. A branch that
  does not start at the resource type, and a choice variant of a type that
  cannot hold a matching value (a `string` under a date parameter), are not
  missing elements. *Added 2026-12-31 (audit **F-251**).*
- **P6.1b** A date parameter matches a `Timing` by its `event` values and its
  `repeat.boundsPeriod`; a bounding duration or range names no date. `sa` and
  `eb` ask this of all those dates together: a resource matches `sa` when some
  date starts after the value and none of its `Timing` dates for the parameter
  is at or before it, and `eb` likewise. A quantity or number parameter matches
  a `Range` by its two bounds: `eq` and `ap` need the value to cover both,
  `gt` and `ge` compare the high bound, `lt` and `le` the low bound (a
  missing bound is open), and `sa` and `eb` need the whole range above or
  below the value. *Added 2026-12-31 (audit **F-251**).*
- **P6.2** String search default is case-insensitive prefix match (`:exact` and
  `:contains` modifiers supported). Token search matches `system|code`
  semantics. Date search implements FHIR® range/prefix semantics (eq, ne, lt, gt,
  ge, le, sa, eb) against the `_sort` columns with precision-aware ranges.
- **P6.2a** No date prefix, `ne` included, matches a resource that has no
  value for the parameter. In a Period that has one boundary, an absent
  `start` is the indefinite past and an absent `end` the indefinite future.
  A boundary written with partial precision (`2018-02`) covers all of it.
- **P6.2b** A comma separates OR alternatives; `\,` is a literal comma and
  `\\` a literal backslash. Every port splits with
  `fhir_store::search::split_or`.
- **P6.2g** `\|`, `\$`, `\,` and `\\` stand for the second character in every
  value, and an escaped `|` does not separate `system|code` or the parts of a
  quantity. A value MUST be split while still escaped, and each part unescaped
  afterwards, so that `\\|` is a backslash followed by a separator. Every port
  uses `fhir_store::search` (`split_or_escaped`, `split_pipes`, `unescape`).
  *Added 2026-12-05 (audit **F-150**).*
- **P6.2h** What a date search matches MUST NOT depend on a session or server
  time-zone setting. A value written without an offset is UTC, as a stored one
  is. Nor may the order of a history page or what its `since` names; a `since`
  without an offset MUST be refused. *Added 2026-12-05 (audits **F-153**,
  **F-154**).*
- **P6.2i** A point value written with year, month or day precision covers that
  whole span, not only its first instant. `eq` matches when the span lies inside
  the searched range, so `birthdate=2018-06` misses a stored `2018` and
  `birthdate=2018-01-01` no longer matches it. `gt`, `ge` and `eb` use the end
  of the stored span, as they do for a Period end. A value with a time is a
  point at its own precision. *Added 2026-12-06 (audit **F-119**).* A search
  value with a time MUST NOT be cut to a day to compare it with a date column.
  *Added 2026-12-07 (audit **F-157**).*
- **P6.2c** Token, `:exact`, `uri` and reference matching is exact: case,
  accents and composition distinguish values, whatever the engine's collation
  does by default. `Patient/A` never matches `Patient/a`.
- **P6.2j** A reference written with more than `Type/id`, such as
  `Patient/p1/_history/2`, is stored as written and MUST be matched by its
  whole text. A search for `Patient/p1` does not find it: a caller that stores
  versioned references has to search for the versioned text. *Added 2026-12-31
  (audit **F-267**).*
- **P6.2k** A boolean token on a `boolean` or `dateTime` choice, such as
  `Patient?deceased=false`, reads the values only. An element that is present
  with an extension and no value (a death date marked unknown) counts as
  absent, so such a resource matches `deceased=false`. A caller for whom that
  matters has to read the element. *Added 2026-12-31 (audit **F-268**).*
- **P6.2d** `_sort` on a number or quantity orders numerically.
- **P6.2e** A `dateTime` or `instant` search value stands for one unit of the
  precision it is written to, and its range is half-open: a minute, a second, or
  10⁻ⁿ seconds for n fraction digits (`…00.123Z` is
  `[…00.123000, …00.124000)`), carrying into the next second, day or year.
  Storage resolves microseconds, so six or more digits stand for one
  microsecond; the digits past the sixth are dropped, except where the engine
  itself reads the value (PostgreSQL), which rounds them as it rounded the
  stored value. A range that runs to the end of 9999 has no
  upper bound, so its last day and last microsecond are found (amended
  2026-12-23, audit **F-211**). Every port takes the unit from
  `fhir_store::search` (`date_range_utc`, `date_range_ymd`,
  `date_step_micros`).
- **P6.2f** A quantity query's `system` or `code` that has no column to be
  tested against MUST NOT be dropped. A `Money` element has no `system`
  column and its code is an ISO 4217 currency, so the system
  `urn:iso:std:iso:4217` is implied there; any other system matches nothing
  (**F-133**).
- **P6.3** Result parameters: `_count` (default 50, max 1000), paging via opaque
  cursor, `_sort` on searchable params, `_id`, `_lastUpdated`,
  `_total=accurate|estimate`, `_include`/`_revinclude` (single hop).
- **P6.3a** The store's page cursor (`after_id`) is a logical id, so it MUST be
  accepted only where the results are ordered by id: with no sort or `_id`
  ascending it selects ids after the cursor, with `_id` descending ids before
  it. A cursor with any other sort, including `_id` followed by further keys,
  MUST be refused as unsupported, naming the reason; such a sort is paged by
  offset. The cursor comparison MUST use the collation the `ORDER BY` uses.
  The cursor never narrows `_total`.
- **P6.3c** *(added 2026-12-10, audit **F-171**)* A store MUST refuse a
  negative count or offset as unsupported, and MUST NOT pass one to the
  engine. Engines disagree on what it means: to SQLite a negative `LIMIT` is
  no limit at all. The store's `search` applies no default and no maximum to
  the count it is given; the default of 50 and the maximum of 1000 in `P6.3`
  are the HTTP surface's (`SV2.12`), and a caller of the library chooses its
  own bound.
- **P6.3b** *(added 2026-12-05, audit **F-147**)* A search within the engine's
  limit on bound values MUST run, however its values are distributed among
  parameters, and one beyond it MUST be refused as unsupported, naming the
  limit. The limits applied are 32,766 on SQLite, 65,535 on PostgreSQL, MySQL,
  MariaDB and Oracle, and 2,098 on SQL Server (`M14.42`); each counts the
  values for paging where those are bound.
- **P6.3d** `_sort` by a parameter that searches more than one element MUST be
  refused as unsupported, naming the parameter: ordering by the first element
  alone puts the resources that use another one in the wrong place. *Added
  2026-12-31 (audit **F-252**).*
- **P6.4** The generator MUST emit indexes for: every base-table search column,
  every child-table foreign key + `ords`, reference `(ref_type, ref_id)` pairs,
  and token pairs. `last_updated` is a base-table search column. A token index
  SHOULD lead with the code, because an index that leads with the system cannot
  serve a search for a bare code, or serves it more slowly the more systems there
  are. All six ports do (`fhir-sqlite M14.37`, `fhir-postgresql M14.32`,
  `fhir-mysql M14.40`, `fhir-mariadb M14.40`, `fhir-mssql M14.44`,
  `fhir-oracle M14.43`). *Amended 2026-12-23 (audits **F-193**, **F-216**).*
- **P6.4a** Where an engine cannot index a column as bound — a `TEXT`/`MAX`
  column that exceeds an index key limit — the port MUST NOT silently drop the
  index and leave the search to scan. It MUST either narrow the bound type for
  that column or add an indexable derived column holding a bounded prefix, and
  MUST record which in its annex. A search parameter that compiles to SQL and
  then scans the table is `P6.1`-conformant and useless.

  [Unbounded string search](unbounded-string-search-must-have-bounded-adjunct-and-checksum-adjunct.md)
  settles *how*, for the ports that need it.

- **P6.5** Unknown, unmapped, or unsupported search parameters and modifiers MUST
  be refused by name (`StoreError::Unsupported` → HTTP `400 Bad Request`
  `OperationOutcome`, `SV2.13`), rather than silently ignored under
  `Prefer: handling=lenient`. Silently dropping an unimplemented filter returns
  more clinical records than the caller asked for and cannot be distinguished by
  a caller from an exact match (**F-168**). *(Amended 2026-12-16 per `C0.22`,
  driven by all six database stores and `fhir-axum` `SV2.13`.)*
- **P6.6** String search MUST be insensitive to **case, accents, and Unicode
  composition** — FHIR requires it, and a system serving Ærø, Ångström, Müller,
  Muñoz, and Ślusarczyk cannot ship a case-insensitive `LIKE` alone.

  Each string search target column gets a companion `_norm` column holding the
  folded value, **computed by the engine in Rust at write time** (NFD, drop
  combining marks, lowercase, drop marks again, then expand the letters that
  have no decomposition — see [Locale and accent folding](locale-accent-folding.md),
  which is normative for the fold). Queries fold the search term with the same
  function and compare against that column, so there is exactly one definition
  of string equality in the system rather than one in SQL and one in Rust that
  must agree for every codepoint. The column is bound to `TextC` (`M3.6b`), so
  ordering is by Unicode codepoint.

  Folding in Rust is what makes the fold portable: no port depends on an engine
  extension, an engine's collation tables, or an engine's Unicode version, and
  two ports fold a name to the same bytes by construction (`X15.4`). An earlier
  design built on PostgreSQL's `unaccent` needed an IMMUTABLE wrapper, an
  expression index the planner would not use with a parameterized pattern, and a
  deployment-time check for an extension that managed-database tenants often
  cannot install — and it would have had no counterpart on five of six engines.

- **P6.6a** A prefix search MUST be emitted as a **range predicate** — `col >=
  term AND col < upper(term)`, with the upper bound computed in Rust — not as
  `LIKE $1 || '%'`. Query planners extract a prefix from a *constant* pattern
  only, so a `LIKE` against a bound parameter degrades to a sequential scan in
  the generic plan while looking correct in any hand-run `EXPLAIN` with a
  literal.

  `:exact` compares the stored column, not the folded one, because it is defined
  as the literal string. `:contains` folds both sides and remains a scan, as an
  unanchored match must.

- **P6.7** A single search request MUST have a bounded cost. Result
  materialization MUST batch (one query per resource type, not one per
  resource); `_include`/`_revinclude` expansion MUST be capped and, when the cap
  truncates, MUST report the truncation. Silent truncation of clinical results
  is a patient-safety defect, not a performance trade.
- **P6.8** Every generated SQL predicate MUST bind its user-supplied values as
  **parameters**. A search term MUST NOT reach the engine by string
  concatenation, including in `LIMIT`/`OFFSET`, sort direction, and cursor
  decoding. Identifiers that the generator emits — table and column names — come
  from the relational map and are quoted by the dialect's own rule; they are the
  only interpolated fragments, and a value MUST NOT be routed through that path.

  The fuzz corpus committed under `fuzz/seeds/search_sql/injection.txt` is part
  of the evidence for this requirement, and `T11.9` requires it be run.

- **P6.9** A text column an engine cannot index or compare as bound MUST be
  given a **bounded adjunct** and a **checksum adjunct** in the generated map,
  per `U1`–`U10`. Both are required: a bounded adjunct cannot answer equality
  and a checksum adjunct cannot answer a prefix.

  The rules live in their own section because they change the map, which is
  shared verbatim across all six ports (`X15.1`), and because several sections
  depend on them without any one owning them.

---

Part of the [fhir-databases specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
