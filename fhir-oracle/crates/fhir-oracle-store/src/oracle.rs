//! The Oracle store.
//!
//! # Live-verified, 2026-08-04 (`T11.2`, **F-68**)
//!
//! Written 2026-08-04 with no Oracle Instant Client on this build host, and
//! for a time unverified beyond a clean `cargo build` (**F-66**: ODPI-C
//! loads `libclntsh` via `dlopen` at connection time, not link time, so
//! `cargo check`/`cargo build` succeed with no client library at all; a
//! minimal probe confirmed the real wall was `DPI-1047` at `Connection::
//! connect`, not at build time).
//!
//! Instant Client for macOS arm64 downloads directly from Oracle with no
//! login required. Installed, this file connected to a live
//! `gvenzl/oracle-free:23-slim-faststart` for the first time, and
//! `tests/oracle_store.rs` now runs its full surface against it — 7 of 7
//! green, 0 ignored. Getting there found and fixed five real defects, none
//! visible from reading the code:
//!
//! 1. **Uppercase schema case-folding (`M14.5`).** Oracle folds an
//!    *unquoted* username to uppercase for session identity regardless of
//!    how `CREATE USER` quoted it; a lowercase schema made every DDL
//!    statement `ORA-01031` against a session that was really `"R5"`. Fixed
//!    by creating users unquoted and setting `RelMap.schema` to match,
//!    uppercase — the opposite convention from every other port.
//! 2. **Post-DDL read isolation (`M14.19`).** `SET TRANSACTION READ ONLY`
//!    returned `ORA-01466` immediately after DDL. The store now uses a
//!    serializable transaction for the queries in `get` (`db:R4.5`).
//! 3. **Double schema-qualification (`ORA-00926`).** `insert_row` took a
//!    `schema` argument *and*, at several call sites, an already-qualified
//!    table string. Fixed by taking one pre-qualified `target: &str`.
//! 4. **Timestamp binding relied on session NLS settings (`ORA-01843`).**
//!    Plain-string binds leaned on Oracle's implicit conversion, which reads
//!    `NLS_TIMESTAMP_FORMAT`, not ISO 8601. Fixed with real `oracle::sql_type::Timestamp`-typed
//!    binds (`Bound::Timestamp`, `Bound::CalDate`).
//! 5. **A boolean bound as text in token search (`ORA-01722`)**, found by
//!    `tests/oracle_store.rs` itself — see `oracle_search.rs`'s module doc.
//!
//! **Conformance level: Store (`C0.8`).** The live suite covers `get`
//! under concurrent writes. Racing writers for `H5.4` remain unverified.
//! See the [conformance matrix](../../../spec/databases/conformance-matrix.md).
//!
//! # What is implemented and live-tested
//!
//! `connect`, `init`, `put`, `get`, `delete`, `history`, `vread`,
//! `verify_audit`, `purge`, `log_access`, `search`/`search_full` — the same
//! surface `fhir-mssql-store` and `fhir-mysql-store` expose, all exercised by
//! `tests/oracle_store.rs`. `search_page` exists and is called transitively
//! but has no test calling it directly with a cursor. `upgrade` and
//! `backfill_norm` exist too (2026-08-09, closing this port's share of
//! **F-15**), exercised by `tests/upgrade.rs` — see their doc comments for
//! the three engine-specific rules (`M14.35`–`M14.37`). `get_all`, `refs_of` and
//! `access_log_for` came on 2026-12-25 (`tests/main/reads.rs`). `export` is not
//! written, as in every port.
//!
//! # Architecture, and why it differs from every other port but SQLite
//!
//! - **The driver is synchronous.** `oracle::Connection` calls into ODPI-C,
//!   which calls into OCI, which blocks the calling OS thread on network
//!   I/O — there is no async Oracle driver for Rust. Every public method
//!   here wraps its whole body in one `tokio::task::spawn_blocking`, the same
//!   shape `fhir-sqlite` uses for `rusqlite`, the only other synchronous
//!   driver among the six ports. Unlike SQLite, Oracle is a real server with
//!   real concurrent clients, so this port pools connections — via the
//!   `oracle` crate's own `oracle::pool::Pool` (`pool.rs`), not a
//!   hand-written `bb8::ManageConnection` the way `fhir-mssql` needed for
//!   `tiberius`, which ships no pool of its own.
//! - **Transactions are Rust calls, not SQL statements.** Oracle has no
//!   `BEGIN TRANSACTION`; a transaction is implicitly open from the first
//!   DML statement on a connection and closed by `Connection::commit()` or
//!   `Connection::rollback()`.
//! - **Writers on one resource id are serialised by `SELECT … FOR UPDATE`** on
//!   its newest history row, then on its current row (`lock_id`): history is
//!   still there when there is no current row.
//! - **The erasure flag travels in `CLIENT_INFO`**
//!   (`DBMS_APPLICATION_INFO.SET_CLIENT_INFO`), per `M14.29` — Oracle has no
//!   session-variable or `SESSION_CONTEXT` equivalent reachable without a
//!   `CREATE ANY CONTEXT` privilege this port's install does not require.
//!   `CLIENT_INFO` is general-purpose and shared with monitoring tools, so —
//!   exactly as `fhir-mssql` does for `SESSION_CONTEXT` on a *pooled*
//!   connection — it MUST be set immediately before the erasing `DELETE` and
//!   cleared immediately after, on the same connection, never assumed to
//!   reset itself between pool checkouts.
//! - **`Ext`/`Deep` carry a hash surrogate key** (`M14.9`), for a sharper
//!   reason than SQL Server's: their natural key includes a `CLOB`, which on
//!   this engine cannot be indexed *or* `=`-compared at all (`ORA-02327`,
//!   `ORA-22848`), not merely excluded from a key.
//! - **Booleans bind as `NUMBER(1)` (0/1 via `i64`), never the `oracle`
//!   crate's native `bool` binding.** `impl ToSql for bool` in the driver
//!   targets Oracle's `BOOLEAN` type, which arrived in 23ai; this port's
//!   floor is 12.2 (`M14.2`, `M14.4`) and its schema's `Bool` columns are
//!   `NUMBER(1)`. Binding a Rust `bool` directly would send the wrong wire
//!   type for every boolean column this store ever writes — found reading
//!   the driver source, not by running anything, which is exactly the class
//!   of defect this file cannot promise is the only one it has.
//! - **Adjunct-aware search.** Unlike `fhir-mssql`, which deliberately lets
//!   `Text`-typed search targets scan unindexed because `NVARCHAR(MAX)` still
//!   answers `=`, an Oracle `CLOB` answers **no** comparison at all. Every
//!   comparison this port's search builder (`oracle_search.rs`) makes against
//!   a `Text`/`Jsonb`-typed column goes through the `U1`–`U10` adjunct pair
//!   instead of the source column. `U6`'s `DBMS_LOB.COMPARE` confirmation
//!   step is not implemented — see that module's doc comment.

use std::sync::Arc;

use fhir_oracle_map::fold::{FOLD_VERSION, fold, stale_fold_marker};
use fhir_oracle_map::model::{ColTy, RelMap};
use oracle::sql_type::{OracleType, ToSql};
use oracle::{Connection, Row, SqlValue};

use crate::StoreError;
use crate::pool::{self, OraclePool};

/// What the newest history row gives the next one:
/// `(its version_id, sha256 link, sha3 link, the newest row's time)`.
type ChainTip = (i64, Option<Vec<u8>>, Option<Vec<u8>>, Option<String>);

/// What a writer finds once it holds the lock for a resource id.
struct Locked {
    /// The version the next history row gets.
    version_id: i64,
    /// Its time: taken here, so that a writer that waited does not stamp the
    /// moment it started waiting, and never earlier than the previous version's.
    last_updated: String,
    prev_256: Option<Vec<u8>>,
    prev_3: Option<Vec<u8>>,
    /// The version of the current row.
    live: Option<i64>,
}

/// A map from its stored form.
fn stored_map(hex: &str) -> Result<RelMap, StoreError> {
    let bytes =
        crate::chain::hex_decode(hex).map_err(|_| StoreError::Other("bad hex asset".into()))?;
    RelMap::from_gz_bytes(&bytes)
        .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))
}

fn db_err(e: oracle::Error) -> StoreError {
    if is_away(e.oci_code(), e.dpi_code()) {
        StoreError::Pool(e.to_string())
    } else {
        StoreError::Db(e.to_string())
    }
}

/// Whether the server cannot be reached, is starting or closing, or no session
/// became free in time: the same request can succeed later.
fn is_away(oci: Option<i32>, dpi: Option<i32>) -> bool {
    match oci {
        // A pool can time out waiting for an idle session or opening a new one
        // under load. Both are temporary failures (M14.19a).
        Some(24457 | 24459) => true,
        // Starting or stopping, stopping now, connection lost.
        Some(1033 | 1034 | 1089 | 1090 | 1092 | 3113 | 3114 | 3135 | 25408) => true,
        // TNS: the listener or the network is not there.
        Some(12170 | 12514 | 12516..=12520 | 12528 | 12537 | 12541 | 12543 | 12545 | 12547) => true,
        Some(_) => false,
        // The driver found its connection closed.
        None => matches!(dpi, Some(1010 | 1080)),
    }
}

/// Column `idx` decoded as `Option<T>`: `None` is SQL NULL, which is a value
/// only for NULL-able columns, and a column that does not decode is an error
/// (RCA-IN-6), never a default. Oracle stores `''` as NULL, so a NULL in a
/// column that may legitimately hold an empty string is the caller's to
/// interpret, marked `// RCA-IN-3: absent only`.
fn col_opt<T: oracle::sql_type::FromSql>(
    row: &Row,
    idx: usize,
    name: &str,
) -> Result<Option<T>, StoreError> {
    row.get::<usize, Option<T>>(idx)
        .map_err(|e| StoreError::Other(format!("column {name} ({idx}): {e}")))
}

/// Column `idx` of a NOT NULL column decoded as `T`. A NULL is corrupt stored
/// data (RCA-IN-6) and fails the read. Oracle rejects `''` in a NOT NULL
/// column at write time, so no legitimate row reads back as NULL here.
fn col<T: oracle::sql_type::FromSql>(row: &Row, idx: usize, name: &str) -> Result<T, StoreError> {
    col_opt(row, idx, name)?
        .ok_or_else(|| StoreError::Other(format!("column {name} ({idx}) is NULL")))
}

/// A `COUNT(*)` scalar. The query always yields a row, so a NULL means the
/// engine returned nothing, which is not zero (RCA-IN-6); a negative count is
/// corrupt too.
fn count_of(row: &Row, what: &str) -> Result<i64, StoreError> {
    let n: i64 = col(row, 0, what)?;
    if n < 0 {
        return Err(StoreError::Other(format!("{what}: negative count {n}")));
    }
    Ok(n)
}

/// The version after the chain tip's `version_id`, with the tip's hashes. A
/// history table with no row for the id is legitimately empty (version 1,
/// no links); any other failure, an undecodable tip, or overflow is an error.
fn chain_tip(prev_row: Result<Row, oracle::Error>) -> Result<ChainTip, StoreError> {
    match prev_row {
        Ok(r) => {
            let v: i64 = col(&r, 0, "version_id")?;
            Ok((
                v.checked_add(1).ok_or_else(|| {
                    StoreError::Other(format!("version_id {v} cannot be incremented"))
                })?,
                col_opt(&r, 1, "row_hash")?,
                col_opt(&r, 2, "row_hash_sha3")?,
                Some(fmt_ora_micros(&col(&r, 3, "last_updated")?)),
            ))
        }
        // RCA-IN-3: absent only
        Err(e) if e.kind() == oracle::ErrorKind::NoDataFound => Ok((1, None, None, None)),
        Err(e) => Err(db_err(e)),
    }
}

/// What a resource is when its newest version came from `op`. An erasure
/// (`P`, `M3.18a`) leaves nothing to read, just as a delete does.
fn status_after(op: char, version: i64) -> Result<crate::ResourceStatus, StoreError> {
    match op {
        'C' | 'U' => Ok(crate::ResourceStatus::Active(version)),
        'D' | 'P' => Ok(crate::ResourceStatus::Deleted(version)),
        _ => Err(StoreError::Other(format!("bad history op {op:?}"))),
    }
}

/// The one-letter `op` code of a history row (`CHAR(1) NOT NULL`).
fn op_char(op: &str) -> Result<char, StoreError> {
    let mut it = op.chars();
    match (it.next(), it.next()) {
        (Some(c), None) => Ok(c),
        _ => Err(StoreError::Other(format!("bad history op {op:?}"))),
    }
}

/// A `NUMBER(1)` boolean column: 0 or 1, anything else is corrupt.
fn flag(v: i64, name: &str) -> Result<bool, StoreError> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(StoreError::Other(format!("bad {name} {other}"))),
    }
}

fn join_err(e: tokio::task::JoinError) -> StoreError {
    StoreError::Other(format!("blocking task panicked: {e}"))
}

/// `"schema"."table"`, both double-quoted, matching `ddl.rs`.
///
/// Oracle's *unquoted* identifiers fold to uppercase; a quoted identifier is
/// exact-case and is what `ddl.rs` emits throughout, so this store must quote
/// the same way or it would address a same-named-but-different object.
fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Write one meta value in chunks small enough to bind as `VARCHAR2` in SQL
/// context (< 4000 bytes; `ORA-01461` otherwise — the map asset is around a
/// megabyte of hex, far past any string-bind limit, and chunked rows sidestep
/// the LOB-binding API entirely). The base key holds the chunk count; chunks
/// live at `<key>.<i>`.
fn write_meta_chunked(
    conn: &Connection,
    meta: &str,
    key: &str,
    value: &str,
) -> Result<(), StoreError> {
    const CHUNK: usize = 3000;
    let merge = format!(
        "MERGE INTO {meta} tgt USING (SELECT :1 AS k, :2 AS v FROM DUAL) src \
         ON (tgt.\"key\" = src.k) \
         WHEN MATCHED THEN UPDATE SET \"value\" = src.v \
         WHEN NOT MATCHED THEN INSERT (\"key\", \"value\") VALUES (src.k, src.v)"
    );
    if value.len() <= CHUNK {
        conn.execute(&merge, &[&key, &value]).map_err(db_err)?;
        return Ok(());
    }
    // Stale chunks from a longer previous value must not survive the write.
    conn.execute(
        &format!("DELETE FROM {meta} WHERE \"key\" LIKE :1 || '.%'"),
        &[&key],
    )
    .map_err(db_err)?;
    let chunks: Vec<&str> = value
        .as_bytes()
        .chunks(CHUNK)
        .map(|c| std::str::from_utf8(c).expect("hex is ASCII"))
        .collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let k = format!("{key}.{i}");
        conn.execute(&merge, &[&k.as_str(), chunk])
            .map_err(db_err)?;
    }
    let count = format!("chunks:{}", chunks.len());
    conn.execute(&merge, &[&key, &count.as_str()])
        .map_err(db_err)?;
    Ok(())
}

/// Read a value `write_meta_chunked` wrote, reassembling chunks.
/// The row a single-row query found. Only "no data" is absence; every other
/// failure is an error, never "not there".
fn found(row: oracle::Result<oracle::Row>) -> Result<Option<oracle::Row>, StoreError> {
    match row {
        Ok(r) => Ok(Some(r)),
        Err(e) if e.kind() == oracle::ErrorKind::NoDataFound => Ok(None),
        Err(e) => Err(db_err(e)),
    }
}

/// As [`found`], for the meta table, which does not exist before the first
/// install (ORA-00942).
fn found_meta(row: oracle::Result<oracle::Row>) -> Result<Option<oracle::Row>, StoreError> {
    match row {
        Err(e) if e.db_error().is_some_and(|d| d.code() == 942) => Ok(None),
        other => found(other),
    }
}

fn read_meta_chunked(
    conn: &Connection,
    meta: &str,
    key: &str,
) -> Result<Option<String>, StoreError> {
    read_meta_chunked_with(
        key,
        |base_key| {
            let row = conn.query_row(
                &format!("SELECT \"value\" FROM {meta} WHERE \"key\" = :1"),
                &[&base_key],
            );
            match found_meta(row)? {
                Some(r) => col_opt(&r, 0, "value"),
                None => Ok(None),
            }
        },
        |chunk_key| {
            let row = conn.query_row(
                &format!("SELECT \"value\" FROM {meta} WHERE \"key\" = :1"),
                &[&chunk_key],
            );
            match found(row)? {
                Some(r) => col_opt(&r, 0, "value"),
                None => Ok(None),
            }
        },
    )
}

/// Read a chunked metadata value given explicit base and chunk lookups so
/// every error branch (`found_meta`, `found`, missing chunk, corrupt count)
/// can be verified without a live database.
fn read_meta_chunked_with<FBase, FChunk>(
    key: &str,
    mut query_base: FBase,
    mut query_chunk: FChunk,
) -> Result<Option<String>, StoreError>
where
    FBase: FnMut(&str) -> Result<Option<String>, StoreError>,
    FChunk: FnMut(&str) -> Result<Option<String>, StoreError>,
{
    let Some(base) = query_base(key)? else {
        return Ok(None);
    };
    let Some(n) = base.strip_prefix("chunks:") else {
        return Ok(Some(base));
    };
    let n: usize = n
        .parse()
        .map_err(|_| StoreError::Other("bad chunk count in meta".into()))?;
    let mut out = String::new();
    for i in 0..n {
        let k = format!("{key}.{i}");
        let chunk = query_chunk(&k)?.ok_or_else(|| {
            StoreError::Other(format!("meta value {key:?} is missing chunk {i} of {n}"))
        })?;
        out.push_str(&chunk);
    }
    Ok(Some(out))
}

/// Meta key: the `FOLD_VERSION` the stored folded values were written under
/// (`L12a`).
const FOLD_VERSION_KEY: &str = "fold_version";

/// Meta key: present while an upgrade has recorded its map but not finished
/// filling the folded columns (`L13`).
const BACKFILL_PENDING_KEY: &str = "backfill_pending";

/// What the stored folded values that need refolding contain, or `None` when
/// they are current. No recorded version means version 1 (`L12a`).
fn stale_marker(
    conn: &Connection,
    meta: &str,
    schema: &str,
) -> Result<Option<&'static str>, StoreError> {
    let version = match read_meta_chunked(conn, meta, FOLD_VERSION_KEY)? {
        None => 1,
        Some(v) => v.parse().map_err(|_| {
            StoreError::Other(format!("schema {schema}: fold_version is not a number"))
        })?,
    };
    stale_fold_marker(version).map_err(|e| {
        StoreError::Other(format!("schema {schema}: {e}; use a release that knows it"))
    })
}

/// Every `(table, column)` this user has. An interrupted upgrade leaves the
/// schema between two maps, so neither map says what exists (`M14.35`).
fn installed_columns(
    conn: &Connection,
) -> Result<std::collections::HashSet<(String, String)>, StoreError> {
    let rows = conn
        .query("SELECT table_name, column_name FROM user_tab_columns", &[])
        .map_err(db_err)?;
    let mut out = std::collections::HashSet::new();
    for row in rows {
        let row = row.map_err(db_err)?;
        out.insert((col(&row, 0, "table_name")?, col(&row, 1, "column_name")?));
    }
    Ok(out)
}

/// Refold in place every stored folded value containing `marker` (`L13`): the
/// `_norm` columns and the folded bounded adjuncts, including those
/// without a paired string target. Returns how many values
/// changed. Batches commit as they go; running it again finds what is left.
fn refold_stale(conn: &Connection, map: &RelMap, marker: &str) -> Result<usize, StoreError> {
    const BATCH: usize = 500;
    let have = installed_columns(conn)?;
    let mut total = 0usize;
    for t in map.resources.values().flat_map(|rm| &rm.tables) {
        let norms = t.norm_cols.iter().map(|(_, folded)| folded);
        let bounded = t.adjunct_cols.iter().filter_map(|a| a.bounded.as_ref());
        for name in norms.chain(bounded) {
            if !have.contains(&(t.name.clone(), name.clone())) {
                continue;
            }
            let (tq, c) = (qualified(&map.schema, &t.name), quote_ident(name));
            let select = format!(
                "SELECT ROWIDTOCHAR(ROWID), {c} FROM {tq} \
                 WHERE INSTR({c}, :1) > 0 AND (:2 IS NULL OR ROWID > CHARTOROWID(:2)) \
                 ORDER BY ROWID FETCH FIRST {BATCH} ROWS ONLY"
            );
            let update = format!("UPDATE {tq} SET {c} = :1 WHERE ROWID = CHARTOROWID(:2)");
            let mut after: Option<String> = None;
            loop {
                let mut rows: Vec<(String, String)> = Vec::new();
                for row in conn.query(&select, &[&marker, &after]).map_err(db_err)? {
                    let row = row.map_err(db_err)?;
                    rows.push((col(&row, 0, "rowid")?, col(&row, 1, "folded value")?));
                }
                for (rid, old) in &rows {
                    conn.execute(&update, &[&fold(old), rid]).map_err(db_err)?;
                }
                conn.commit().map_err(db_err)?;
                total += rows.len();
                let Some((last, _)) = rows.pop() else { break };
                after = Some(last);
            }
        }
    }
    Ok(total)
}

/// Refuse to create a resource of another type than the criteria are for
/// (`H5.4g`): the criteria would go on matching nothing, so every repetition would
/// create one more. A resource that names no type is refused by the write.
fn require_same_type(rtype: &str, resource: &serde_json::Value) -> Result<(), StoreError> {
    match resource.get("resourceType").and_then(|t| t.as_str()) {
        Some(t) if t != rtype => Err(StoreError::Unsupported(
            "a conditional create needs a resource of the type it searches".to_string(),
        )),
        _ => Ok(()),
    }
}

/// H5.4d: a conditional operation acts on "the one resource that matches", so
/// criteria that narrow nothing would pick whatever resource happens to be
/// alone. An empty value matches every value, as does one that folds to empty.
fn require_criteria(criteria: &[(String, String)]) -> Result<(), StoreError> {
    let vague = |value: &str| {
        fhir_store::search::split_or(value)
            .iter()
            .any(|alternative| fhir_oracle_map::fold::fold(alternative).is_empty())
    };
    if criteria.is_empty() || criteria.iter().any(|(_, value)| vague(value)) {
        return Err(StoreError::Unsupported(
            "a conditional operation needs criteria, each with a value".into(),
        ));
    }
    Ok(())
}

/// The search a conditional write depends on (`H5.4b`). It runs again in the
/// writing transaction, once the locks are held.
struct Criteria {
    query: crate::oracle_search::CompiledQuery,
    /// Names the criteria, whatever order they are in, so that writers with the
    /// same ones take turns.
    lock: String,
    /// What the search must find for the write to go ahead.
    wanted: Vec<String>,
    /// What it found, when that was something else.
    other: std::sync::Mutex<Option<Vec<String>>>,
}

impl Criteria {
    fn new(
        map: &RelMap,
        rtype: &str,
        criteria: &[(String, String)],
        wanted: Vec<String>,
    ) -> Result<Self, StoreError> {
        let rm = map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        // Two results tell none, one and several apart.
        let query = crate::oracle_search::build_search_sql(map, rm, criteria, 2, 0, &[], None)?;
        let mut sorted: Vec<_> = criteria.iter().collect();
        sorted.sort();
        let lock = serde_json::to_string(&("criteria", &map.schema, rtype, sorted))
            .map_err(|e| StoreError::Other(format!("criteria: {e}")))?;
        Ok(Self {
            query,
            lock,
            wanted,
            other: std::sync::Mutex::new(None),
        })
    }

    /// Compare what the search found in the writing transaction.
    fn settle(&self, found: Vec<String>) -> Result<(), StoreError> {
        let mut other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        if found == self.wanted {
            *other = None;
            return Ok(());
        }
        *other = Some(found);
        Err(StoreError::Other(
            "the criteria match other resources than before".into(),
        ))
    }

    /// After a failed write: what the criteria matched instead, or the error
    /// when it was not about them.
    fn instead(&self, error: StoreError) -> Result<Vec<String>, StoreError> {
        let mut other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        other.take().ok_or(error)
    }
}

/// Wait for other transactions that lock `what` to end, then hold it until this
/// one does (`M14.46`). It serves what no row can stand for: search criteria, and
/// the ids of a transaction, which may not exist yet.
///
/// Oracle's named locks need a grant this port does not ask for. A second insert
/// of a key waits until the transaction of the first ends, and that one has
/// deleted the row by then, so nothing stays behind.
fn take_turn(conn: &Connection, map: &RelMap, what: &str) -> Result<(), StoreError> {
    let meta = qualified(&map.schema, "fhir_oracle_meta");
    let key = format!("lock:{}", hex_encode(&fhir_oracle_map::fold::digest(what)));
    conn.execute(
        &format!("INSERT INTO {meta} (\"key\", \"value\") VALUES (:1, '-')"),
        &[&key],
    )
    .map_err(db_err)?;
    conn.execute(&format!("DELETE FROM {meta} WHERE \"key\" = :1"), &[&key])
        .map(drop)
        .map_err(db_err)
}

/// Search again, inside the writing transaction, with the locks held.
fn settle(conn: &Connection, criteria: &Criteria) -> Result<(), StoreError> {
    search_session(conn)?;
    let binds = criteria.query.binds.iter().cloned();
    let params: Vec<Bound> = binds.map(bind_to_bound).collect();
    let refs: Vec<&dyn ToSql> = params.iter().map(|b| b as &dyn ToSql).collect();
    let mut found = Vec::new();
    for row in conn.query(&criteria.query.sql, &refs).map_err(db_err)? {
        found.push(col(&row.map_err(db_err)?, 0, "id")?);
    }
    criteria.settle(found)
}

/// Whether a serializable read failed only because of what others did meanwhile:
/// `ORA-08177` (cannot serialize) or `ORA-08176` (no rollback data). Both occur
/// above all when the first row of a table gives the table its storage.
fn read_again(error: &str) -> bool {
    error.contains("ORA-08177") || error.contains("ORA-08176")
}

/// Read in one serializable transaction (`R4.5`, `M14.19`), which is rolled back.
///
/// Not `READ ONLY`: that can fail with `ORA-01466` right after a schema change.
/// The engine can fail this one too, though it only reads, while others write
/// ([`read_again`]). Nothing was changed, so it is read again.
fn snapshot<T>(
    conn: &Connection,
    read: impl Fn() -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    const ATTEMPTS: u32 = 8;
    let mut attempt = 1;
    loop {
        conn.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
            .map_err(db_err)?;
        let result = read();
        if let Err(err) = conn.rollback() {
            let _ = conn.close_with_mode(oracle::conn::CloseMode::Drop);
            return Err(db_err(err));
        }
        match result {
            Err(e) if attempt < ATTEMPTS && read_again(&e.to_string()) => {
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Lock one resource id against every other writer until the transaction ends
/// (`H5.4`, `H5.4b`, `M14.42`), and return what the next version starts from.
///
/// The newest history row comes first, because it exists whether or not there
/// is a current row: a create of a deleted id cannot commit in the middle of an
/// erasure. While this waited, a newer version may have been written, so the
/// row locked must still be the newest. The current row is locked second, for a
/// re-shred, which locks only that (`O10.4d`). Every writer uses this order.
///
/// An id with neither has nothing to lock: racing first creates of it still
/// meet on the primary key, and one is refused.
fn lock_id(
    conn: &Connection,
    s: &str,
    base: &str,
    hist: &str,
    id: &str,
) -> Result<Locked, StoreError> {
    let newest = format!("SELECT MAX(\"version_id\") FROM {hist} WHERE \"id\" = :1");
    let tip = loop {
        let tip = chain_tip(conn.query_row(
            &format!(
                "SELECT \"version_id\", \"row_hash\", \"row_hash_sha3\", \"last_updated\" FROM {hist} \
                 WHERE \"id\" = :1 AND \"version_id\" = ({newest}) FOR UPDATE"
            ),
            &[&id],
        ))?;
        // The tip holds the version after the one locked, 1 when there is none.
        let row = conn.query_row(&newest, &[&id]).map_err(db_err)?;
        if col_opt::<i64>(&row, 0, "version_id")?.is_none_or(|v| v < tip.0) {
            break tip;
        }
    };
    let live = found(conn.query_row(
        &format!("SELECT \"version_id\" FROM {s}.{base} WHERE \"id\" = :1 FOR UPDATE"),
        &[&id],
    ))?
    .map(|r| col(&r, 0, "version_id"))
    .transpose()?;
    let (version_id, prev_256, prev_3, previous) = tip;
    Ok(Locked {
        version_id,
        last_updated: not_before(
            utc_micros(std::time::SystemTime::now()),
            previous.as_deref(),
        ),
        prev_256,
        prev_3,
        live,
    })
}

/// The version precondition of a guarded write or delete (`H5.4a`, `H5.4c`,
/// `H5.4e`), tested with the id locked. `live` is the version of the current
/// row; `latest` that of the newest history row, 0 when there is none. An
/// expected 0 means "no current resource", deleted ones included.
fn check_expected(live: Option<i64>, latest: i64, expected: Option<i64>) -> Result<(), StoreError> {
    match expected {
        Some(expected) if live.unwrap_or(0) != expected => Err(StoreError::Conflict {
            expected,
            found: live.unwrap_or(latest),
        }),
        _ => Ok(()),
    }
}

/// `now`, or the previous version's time when the clock reads earlier than that.
/// Both are the fixed-width form, so text order is time order.
fn not_before(now: String, previous: Option<&str>) -> String {
    match previous {
        Some(p) if p > now.as_str() => p.to_string(),
        _ => now,
    }
}

/// Wrap a statement so a rerun survives "already applied" (`M14.15`'s shape).
///
/// Oracle has no transactional DDL: a failed `upgrade` leaves everything
/// before the failure applied, and the recovery is to run it again — which
/// only works if every statement tolerates having already run. Statements
/// `ddl.rs` emits pre-wrapped (`BEGIN\n  EXECUTE IMMEDIATE …`) pass through
/// untouched: wrapping them again would nest `q'{…}'` literals, which cannot
/// nest.
fn resumable(stmt: &str, codes: &[i32]) -> String {
    if stmt.starts_with("BEGIN\n  EXECUTE IMMEDIATE") {
        return stmt.to_string();
    }
    assert!(
        !stmt.contains("}'"),
        "q'{{...}}' literal would terminate early: {stmt}"
    );
    let list = codes
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "BEGIN\n  EXECUTE IMMEDIATE q'{{{stmt}}}';\n\
         EXCEPTION WHEN OTHERS THEN\n  IF SQLCODE NOT IN ({list}) THEN RAISE; END IF;\nEND;"
    )
}

/// A pool bound to one relational map.
pub struct OracleStore {
    pool: OraclePool,
    map: Arc<RelMap>,
    keys: crate::chain::KeyRing,
}

impl OracleStore {
    /// Connect using Oracle's three-part credential (`pool.rs`).
    ///
    /// # Errors
    /// If Oracle Instant Client cannot load, the initial connection fails, or
    /// the session pool cannot be built.
    pub async fn connect(
        username: &str,
        password: &str,
        connect_string: &str,
        map: Arc<RelMap>,
    ) -> Result<Self, StoreError> {
        let username = username.to_string();
        let password = password.to_string();
        let connect_string = connect_string.to_string();
        let pool = tokio::task::spawn_blocking(move || {
            pool::connect_pool(&username, &password, &connect_string)
        })
        .await
        .map_err(join_err)??;
        Ok(Self {
            pool,
            map,
            keys: crate::chain::KeyRing::default(),
        })
    }

    /// Sign the hash chain with these keys instead of leaving it unkeyed.
    #[must_use]
    pub fn with_chain_keys(mut self, keys: crate::chain::KeyRing) -> Self {
        self.keys = keys;
        self
    }

    /// The map this store serves.
    #[must_use]
    pub fn map(&self) -> &Arc<RelMap> {
        &self.map
    }

    /// The id of the signing key, if this store is keyed.
    #[must_use]
    pub fn chain_key_id(&self) -> Option<String> {
        self.keys.signing().map(|k| k.id().to_string())
    }

    /// Confirm the server is reachable.
    ///
    /// # Errors
    /// If the pool cannot produce a working connection.
    pub async fn ping(&self) -> Result<(), StoreError> {
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            conn.query_row("SELECT 1 FROM DUAL", &[]).map_err(db_err)?;
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// Apply the generated DDL as a fresh install.
    ///
    /// Every statement `ddl.rs` emits for a `CREATE TABLE`/`CREATE INDEX`/
    /// trigger is already idempotent (`M14.15`, `M14.31` — a PL/SQL block
    /// swallowing `ORA-00955`/`ORA-01408`), **except** the per-resource table
    /// and index statements from `create_table`/`ddl_in`'s main loop, which
    /// are not wrapped the same way there. So a completed install is detected
    /// by its recorded checksum instead (`G2.5`): a second call with the same
    /// `checksum` does nothing and returns `0`, and a schema installed from a
    /// different one is refused. So is one that is not
    /// [`search_ready`](Self::search_ready): run [`upgrade`](Self::upgrade).
    ///
    /// # Errors
    /// On the first statement that fails to apply, a schema installed from
    /// a different map, or one whose folded search columns are out of date.
    pub async fn init(&self, checksum: &str) -> Result<usize, StoreError> {
        // G2.5: installing the same artifact again does nothing, and a schema
        // installed from another artifact is refused before any statement runs.
        if let Some(installed) = self.installed_checksum().await? {
            if installed == checksum {
                self.search_ready().await?;
                return Ok(0);
            }
            return Err(StoreError::Other(format!(
                "schema {} was installed from a different map (checksum {installed}); refusing",
                self.map.schema
            )));
        }
        let pool = self.pool.clone();
        let map = self.map.clone();
        let checksum = checksum.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let meta = qualified(&map.schema, "fhir_oracle_meta");
            let statements = fhir_oracle_map::ddl::ddl(&map);
            let mut applied = 0usize;
            for stmt in &statements {
                conn.execute(stmt, &[]).map_err(|e| {
                    StoreError::Other(format!(
                        "init: statement {} of {} failed: {e}\n{stmt}",
                        applied + 1,
                        statements.len()
                    ))
                })?;
                applied += 1;
            }
            // MERGE, Oracle's UPSERT, available well below the M14.2 floor.
            // The map asset itself is stored beside the checksum — it is what
            // `upgrade` diffs against, and an install that records only the
            // checksum cannot be upgraded later (the pre-F-15 mssql defect).
            let asset_hex = hex_encode(
                &map.to_gz_bytes()
                    .map_err(|e| StoreError::Other(e.to_string()))?,
            );
            for (k, v) in [
                ("checksum", checksum.as_str()),
                ("fhir_version", map.fhir_version.as_str()),
                ("map_asset", asset_hex.as_str()),
                (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
            ] {
                write_meta_chunked(&conn, &meta, k, v)?;
            }
            conn.commit().map_err(db_err)?;
            Ok(applied)
        })
        .await
        .map_err(join_err)?
    }

    /// Whether string searches can be trusted (`L13`): the folded columns were
    /// written by the fold this build searches with, and no backfill is left
    /// unfinished. Otherwise resources would silently not be found.
    ///
    /// A server calls this before it serves a schema.
    ///
    /// # Errors
    /// Names what is out of date and the remedy; also when the schema is not
    /// installed, or on a database error.
    pub async fn search_ready(&self) -> Result<(), StoreError> {
        let schema = self.map.schema.clone();
        if self.installed_checksum().await?.is_none() {
            return Err(StoreError::Other(format!(
                "schema {schema} is not installed; run `init`"
            )));
        }
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let meta = qualified(&schema, "fhir_oracle_meta");
            if stale_marker(&conn, &meta, &schema)?.is_some() {
                return Err(StoreError::Other(format!(
                    "schema {schema}: the folded search columns were written by an earlier \
                     release and would miss names (L13); run `upgrade`"
                )));
            }
            if read_meta_chunked(&conn, &meta, BACKFILL_PENDING_KEY)?.is_some() {
                return Err(StoreError::Other(format!(
                    "schema {schema}: an upgrade stopped before the folded search columns were \
                     filled, so searches would miss resources (L13); run `upgrade` to finish it"
                )));
            }
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// The checksum recorded by the last successful `init`, if any.
    ///
    /// # Errors
    /// On a connection or query failure. A missing meta table is **not** an
    /// error — it means this schema has never been installed — and is folded
    /// into `Ok(None)`.
    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreError> {
        let pool = self.pool.clone();
        let map = self.map.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let meta = qualified(&map.schema, "fhir_oracle_meta");
            let row = conn.query_row(
                &format!("SELECT \"value\" FROM {meta} WHERE \"key\" = :1"),
                &[&"checksum"],
            );
            match found_meta(row)? {
                Some(r) => col_opt(&r, 0, "value"),
                None => Ok(None),
            }
        })
        .await
        .map_err(join_err)?
    }

    /// The map the installed schema was generated from (`M14.30`), or `None` when
    /// nothing is installed or the schema records none. A caller compares it with
    /// the map it is about to serve.
    ///
    /// # Errors
    /// If the stored map cannot be read, or on a database failure.
    pub async fn installed_map(&self) -> Result<Option<RelMap>, StoreError> {
        if self.installed_checksum().await?.is_none() {
            return Ok(None);
        }
        let map = self.map.clone();
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let meta = qualified(&map.schema, "fhir_oracle_meta");
            let hex = read_meta_chunked(&conn, &meta, "map_asset")?;
            hex.map(|hex| stored_map(&hex)).transpose()
        })
        .await
        .map_err(join_err)?
    }

    /// Upgrade an installed schema to this store's map (`O10.4a`, `L12`).
    ///
    /// Oracle has no transactional DDL: every statement autocommits, so a
    /// failure leaves everything before it applied. The recovery is to run
    /// `upgrade` again — every statement this method applies tolerates
    /// having already run (`resumable`), so a rerun completes the remainder
    /// rather than failing on what the first attempt achieved. That is this
    /// dialect's half-applied-upgrade story, and the annex states it.
    ///
    /// The reconciliation step re-applies the **whole** current DDL with
    /// every statement made resumable — new tables, their indexes, the
    /// schema-wide objects, and the `CREATE OR REPLACE` triggers all
    /// converge in one pass. On a full R5 install that is thousands of
    /// swallowed `ORA-00955`s; an upgrade is rare enough that simple and
    /// self-healing beats fast here.
    ///
    /// Folded values written under an earlier fold are refolded, also when the
    /// checksum is already the installed one (`L12a`, `L13`). Until the
    /// backfill has finished [`search_ready`](Self::search_ready) refuses, and
    /// running the upgrade again finishes it.
    ///
    /// # Errors
    /// If the schema is not installed, predates upgrade support (no stored
    /// map asset), needs destructive changes without `allow_destructive`, a
    /// column changed type (a migration somebody must design, `L12`), or on
    /// a database failure.
    pub async fn upgrade(
        &self,
        checksum: &str,
        allow_destructive: bool,
    ) -> Result<crate::UpgradeReport, StoreError> {
        self.upgrade_with(
            checksum,
            crate::UpgradeOpts {
                allow_destructive,
                ..crate::UpgradeOpts::default()
            },
        )
        .await
    }

    /// [`upgrade`](Self::upgrade) with the full option set: `reshred_moved`
    /// additionally carries data across relocated columns (`O10.4c`) — each
    /// affected resource reconstructed under the *stored* old map, shredded
    /// under the new one, `version_id` and `last_updated` preserved, no history
    /// entry (a representation change is not a new version), verified
    /// byte-identical before anything is dropped.
    ///
    /// **Oracle's failure story is resumable** (`M14.40`), which is what this
    /// port's whole upgrade already is: every DDL statement here commits
    /// implicitly and tolerates "already applied", so the migration is a state
    /// machine that can be re-entered rather than a transaction that can be
    /// rolled back. The re-shred matches it — one commit per resource, so a
    /// failure part-way leaves each resource wholly in the old shape or wholly
    /// in the new, nothing dropped, and a rerun carries what is left.
    pub async fn upgrade_with(
        &self,
        checksum: &str,
        opts: crate::UpgradeOpts,
    ) -> Result<crate::UpgradeReport, StoreError> {
        let pool = self.pool.clone();
        let map = self.map.clone();
        let checksum = checksum.to_string();
        let (additive, destructive, reshredded, refolded) = tokio::task::spawn_blocking(
            move || -> Result<(usize, usize, usize, usize), StoreError> {
                let conn = pool.get().map_err(db_err)?;
                let meta = qualified(&map.schema, "fhir_oracle_meta");

                // "Never installed" and "installed before the asset was
                // recorded" have different remedies; distinguish them.
                let installed: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM user_tables WHERE table_name = 'fhir_oracle_meta'",
                        &[],
                    )
                    .map_err(db_err)?
                    .get(0)
                    .map_err(db_err)?;
                if installed == 0 {
                    return Err(StoreError::Other(format!(
                        "schema {} is not installed",
                        map.schema
                    )));
                }
                // Refuses a fold version this build does not know, before any
                // change.
                let stale = stale_marker(&conn, &meta, &map.schema)?;
                let old_hex = read_meta_chunked(&conn, &meta, "map_asset")?;
                let old_hex = old_hex.ok_or_else(|| {
                    StoreError::Other(
                        "installed schema predates upgrade support (no stored map asset); \
                         reinstall with `init` to make later upgrades possible"
                            .into(),
                    )
                })?;
                let old_map = stored_map(&old_hex)?;

                let (adds, drops) = diff_maps(&map, &old_map)?;
                // O10.4b: a moved column is not a drop. A map change that
                // relocates an element between tables (G2.6a's force-split,
                // F-90) reaches the diff as an ADD plus a DROP, and
                // `allow_destructive` was defined for abandoning data, not
                // relocating it. Refuse a data-bearing move by name,
                // independent of the flag; an empty source proceeds. Checked
                // before the destructive gate: "rerun with allow_destructive"
                // is the wrong advice for a relocation.
                // A source an interrupted upgrade already dropped was empty by
                // then (step 3 checks every one first), so it has nothing to
                // move, and asking it anything fails (`M14.35`).
                let have = installed_columns(&conn)?;
                let mut moved = old_map.moved_columns(&map);
                moved.retain(|(t, c, _)| have.contains(&(t.clone(), c.clone())));
                let mut data_bearing: Vec<String> = Vec::new();
                for (t, col, nt) in &moved {
                    let has: i64 = conn
                        .query_row(
                            &format!(
                                "SELECT COUNT(*) FROM (SELECT 1 FROM {} WHERE \"{col}\" \
                                 IS NOT NULL FETCH FIRST 1 ROWS ONLY)",
                                qualified(&map.schema, t)
                            ),
                            &[],
                        )
                        .map_err(db_err)?
                        .get(0)
                        .map_err(db_err)?;
                    if has != 0 {
                        data_bearing.push(format!("{t}.{col} → {nt}"));
                    }
                }
                if !data_bearing.is_empty() && !opts.reshred_moved {
                    return Err(StoreError::Other(format!(
                        "upgrade refuses {} moved column(s) holding data (O10.4b, F-90): {}. \
                         allow_destructive does not cover relocation; rerun with \
                         reshred_moved (O10.4c), re-put the affected resource types \
                         through this artifact, or reload",
                        data_bearing.len(),
                        data_bearing.join(", ")
                    )));
                }
                if !drops.is_empty() && !opts.allow_destructive {
                    return Err(StoreError::Other(format!(
                        "upgrade requires {} destructive change(s); rerun with allow_destructive \
                         (first: {})",
                        drops.len(),
                        drops.first().expect("non-empty")
                    )));
                }
                let (n_add, n_drop) = (adds.len(), drops.len());

                let apply = |stmt: &str, codes: &[i32]| -> Result<(), StoreError> {
                    conn.execute(&resumable(stmt, codes), &[])
                        .map(|_| ())
                        .map_err(|e| StoreError::Other(format!("upgrade: {e}\n{stmt}")))
                };

                // 1. The additive diff: new tables and new columns.
                for stmt in &adds {
                    apply(stmt, &[-955, -1430])?;
                }
                // 2. Audit-envelope columns on history tables that predate
                //    them — Oracle's ADD is not idempotent (ddl.rs's own
                //    warning), so ORA-01430 is swallowed instead of diffed.
                for rm in map.resources.values() {
                    if let Some((_, hist)) =
                        rm.find_table(fhir_oracle_map::model::TableKind::History)
                    {
                        for stmt in
                            fhir_oracle_map::ddl::history_audit_columns(&map.schema, &hist.name)
                        {
                            apply(&stmt, &[-1430])?;
                        }
                    }
                }
                // 3. Reconcile everything else by re-applying the current DDL.
                for stmt in fhir_oracle_map::ddl::ddl(&map) {
                    apply(&stmt, &[-955, -1408, -1430])?;
                }
                for rm in map.resources.values() {
                    for stmt in fhir_oracle_map::ddl::drop_superseded_indexes(&map.schema, rm) {
                        apply(&stmt, &[-1418])?;
                    }
                }
                // 3b. O10.4c: carry data across relocated columns. After the
                //     additive and reconcile passes (the new tables must
                //     exist) and before the drops (the old columns must still
                //     be readable). One commit per resource: this port's DDL
                //     commits implicitly, so the whole upgrade is resumable
                //     rather than atomic (M14.40), and the re-shred is built
                //     the same way.
                let mut reshredded = 0usize;
                if opts.reshred_moved && !moved.is_empty() {
                    let s_q = quote_ident(&map.schema);
                    let mut rtypes: std::collections::BTreeSet<&str> =
                        std::collections::BTreeSet::new();
                    for (t, _, _) in &moved {
                        for (name, orm) in &old_map.resources {
                            if orm.tables.iter().any(|tt| &tt.name == t) {
                                rtypes.insert(name.as_str());
                            }
                        }
                    }
                    for rtype in rtypes {
                        let old_rm = &old_map.resources[rtype];
                        let Some(new_rm) = map.resources.get(rtype) else {
                            return Err(StoreError::Other(format!(
                                "{rtype} has moved columns but the new map does not carry \
                                 the resource; re-shred cannot target it"
                            )));
                        };
                        let base_raw = old_rm.base_table().name.clone();
                        if base_raw != new_rm.base_table().name {
                            return Err(StoreError::Other(format!(
                                "{rtype}: base table renamed {base_raw} → {}; re-shred \
                                 does not support that",
                                new_rm.base_table().name
                            )));
                        }
                        let base_q = quote_ident(&base_raw);
                        let ids: Vec<String> = {
                            let sql = format!("SELECT \"id\" FROM {s_q}.{base_q} ORDER BY \"id\"");
                            let rows = conn.query(&sql, &[]).map_err(db_err)?;
                            let mut out = Vec::new();
                            for r in rows {
                                let r = r.map_err(db_err)?;
                                out.push(r.get::<_, String>(0).map_err(db_err)?);
                            }
                            out
                        };
                        // O10.4e: this resource's moved sources, as one question each.
                        let sources: Vec<String> = moved
                            .iter()
                            .filter(|(t, _, _)| old_rm.tables.iter().any(|tt| &tt.name == t))
                            .map(|(t, c, _)| {
                                let key = if t == &old_rm.base_table().name {
                                    "id"
                                } else {
                                    "rid"
                                };
                                format!(
                                    "SELECT COUNT(*) FROM {s_q}.{} WHERE {} = :1 AND {} IS NOT NULL",
                                    quote_ident(t),
                                    quote_ident(key),
                                    quote_ident(c)
                                )
                            })
                            .collect();
                        for id in ids {
                            let row = conn.query_row(
                                &format!(
                                    "SELECT \"version_id\", \
                                     TO_CHAR(\"last_updated\", \
                                     'YYYY-MM-DD\"T\"HH24:MI:SS.FF6') \
                                     FROM {s_q}.{base_q} WHERE \"id\" = :1 FOR UPDATE"
                                ),
                                &[&id],
                            );
                            // Gone since the id was listed: nothing to carry.
                            // A failed read must stop the upgrade.
                            let Some(row) = found(row)? else { continue };
                            // O10.4e: nothing in a moved source, nothing to carry. This resource may
                            // already be in the new shape, and rewriting it from the old shape would
                            // drop what was relocated.
                            let mut holds = false;
                            for sql in &sources {
                                let n: i64 = conn
                                    .query_row_as::<i64>(sql, &[&id])
                                    .map_err(db_err)?;
                                if n > 0 {
                                    holds = true;
                                    break;
                                }
                            }
                            if !holds {
                                conn.rollback().map_err(db_err)?;
                                continue;
                            }
                            // Read only now that the row is locked (O10.4d).
                            let Some(value) = recon_with_map(&conn, &s_q, old_rm, &id)? else {
                                conn.rollback().map_err(db_err)?;
                                continue;
                            };
                            let version_id: i64 = row.get(0).map_err(db_err)?;
                            let ts: String = row.get(1).map_err(db_err)?;
                            conn.execute(
                                &format!("DELETE FROM {s_q}.{base_q} WHERE \"id\" = :1"),
                                &[&id],
                            )
                            .map_err(db_err)?;
                            let out = fhir_oracle_map::shred::shred_stored(new_rm, &value)?;
                            write_shredded(
                                &conn, &s_q, &base_q, new_rm, &id, version_id, &ts, &out,
                            )?;
                            let back =
                                recon_with_map(&conn, &s_q, new_rm, &id)?.ok_or_else(|| {
                                    StoreError::Other(format!(
                                        "re-shred wrote {rtype}/{id} but it did not read back"
                                    ))
                                })?;
                            if fhir_oracle_map::canon::canonicalize(&back)
                                != fhir_oracle_map::canon::canonicalize(&value)
                            {
                                conn.rollback().map_err(db_err)?;
                                return Err(StoreError::Other(format!(
                                    "re-shred verification failed for {rtype}/{id}: the \
                                     new-shape reconstruction is not byte-identical. This \
                                     resource is rolled back, {reshredded} carried before \
                                     it remain carried, and no column has been dropped \
                                     (M14.40)"
                                )));
                            }
                            conn.commit().map_err(db_err)?;
                            reshredded += 1;
                        }
                    }
                    // Every moved source must now be empty, checked before the
                    // drops so a miss stops with the data still in place.
                    for (t, col, nt) in &moved {
                        let has: i64 = conn
                            .query_row(
                                &format!(
                                    "SELECT COUNT(*) FROM {s_q}.{} WHERE {} IS NOT NULL",
                                    quote_ident(t),
                                    quote_ident(col)
                                ),
                                &[],
                            )
                            .map_err(db_err)?
                            .get(0)
                            .map_err(db_err)?;
                        if has != 0 {
                            return Err(StoreError::Other(format!(
                                "re-shred left data behind in {t}.{col} (destined for \
                                 {nt}); nothing has been dropped — rerun to resume"
                            )));
                        }
                    }
                }

                // 4. Destructive last, each tolerating "already gone".
                for stmt in &drops {
                    apply(stmt, &[-942, -904])?;
                }
                // 4b. F-47 step 5: legacy "path" columns to the recorded
                //     bound (M14.38, M14.39) — a catalog-driven state
                //     machine, resumable like everything above, run before
                //     the meta write so a refusal leaves the old asset
                //     recorded.
                let converted = convert_path_columns(&conn, &map.schema, map.path_bound())?;
                // 5. Refold what an earlier fold left stale (L13), before the
                //    fold version is recorded, so an interruption repeats it.
                let refolded = match stale {
                    Some(marker) => refold_stale(&conn, &map, marker)?,
                    None => 0,
                };
                // 6. Record what is now installed, in one transaction, with
                //    the backfill still to do.
                let new_hex = hex_encode(
                    &map.to_gz_bytes()
                        .map_err(|e| StoreError::Other(e.to_string()))?,
                );
                for (k, v) in [
                    ("checksum", checksum.as_str()),
                    ("fhir_version", map.fhir_version.as_str()),
                    ("map_asset", new_hex.as_str()),
                    (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
                    (BACKFILL_PENDING_KEY, "1"),
                ] {
                    write_meta_chunked(&conn, &meta, k, v)?;
                }
                conn.commit().map_err(db_err)?;
                Ok((n_add + converted, n_drop, reshredded, refolded))
            },
        )
        .await
        .map_err(join_err)??;

        let folded = refolded + self.backfill_norm().await?;
        // Only now: until here a rerun must know there is a backfill to finish.
        let pool = self.pool.clone();
        let meta = qualified(&self.map.schema, "fhir_oracle_meta");
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let conn = pool.get().map_err(db_err)?;
            conn.execute(
                &format!("DELETE FROM {meta} WHERE \"key\" = :1"),
                &[&BACKFILL_PENDING_KEY],
            )
            .map_err(db_err)?;
            conn.commit().map_err(db_err)
        })
        .await
        .map_err(join_err)??;
        Ok(crate::UpgradeReport {
            reshredded,
            additive,
            destructive,
            folded,
        })
    }

    /// Fill `_norm` columns rows written before them left NULL (`O10.4a`).
    ///
    /// ROWID-keyset batches, not DISTINCT source values: `DISTINCT` and `=`
    /// are both illegal on a `CLOB` source (ORA-00932 / ORA-22848), and the
    /// cursor guarantees progress even where a folded value is empty —
    /// Oracle stores `''` as NULL, so under a values-based loop such a row
    /// would match the `IS NULL` predicate forever. Resumable by
    /// construction: the predicate is the work list, and batches commit as
    /// they go.
    ///
    /// # Errors
    /// On a database failure; a partial backfill is resumed by calling again.
    pub async fn backfill_norm(&self) -> Result<usize, StoreError> {
        const BATCH: usize = 500;
        let pool = self.pool.clone();
        let map = self.map.clone();
        tokio::task::spawn_blocking(move || -> Result<usize, StoreError> {
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            let mut total = 0usize;
            for rm in map.resources.values() {
                for t in &rm.tables {
                    struct BackfillCol<'a> {
                        src: &'a str,
                        norm: Option<&'a str>,
                        bounded: Option<&'a str>,
                        digest: Option<&'a str>,
                    }
                    let mut work: Vec<BackfillCol<'_>> = Vec::new();
                    for (src, dst) in &t.norm_cols {
                        let adjunct = t.adjunct_cols.iter().find(|a| a.source == *src);
                        work.push(BackfillCol {
                            src,
                            norm: Some(dst),
                            bounded: adjunct.and_then(|a| a.bounded.as_deref()),
                            digest: adjunct.and_then(|a| a.digest.as_deref()),
                        });
                    }
                    for a in &t.adjunct_cols {
                        if t.norm_cols.iter().any(|(src, _)| src == &a.source)
                            || (a.bounded.is_none() && a.digest.is_none())
                            || !t.cols.iter().any(|c| c.name == a.source)
                        {
                            continue;
                        }
                        work.push(BackfillCol {
                            src: &a.source,
                            norm: None,
                            bounded: a.bounded.as_deref(),
                            digest: a.digest.as_deref(),
                        });
                    }
                    let table = quote_ident(&t.name);
                    for BackfillCol {
                        src,
                        norm,
                        bounded,
                        digest,
                    } in work
                    {
                        let src_c = quote_ident(src);
                        let has_folded = norm.is_some() || bounded.is_some();
                        // A new search target can add `_norm`, `_idx`, and/or `_h`
                        // (or `_idx`/`_h` alone for URI, token, reference, or
                        // filter columns). Leaving any adjunct NULL would
                        // silently exclude existing rows from search (O10.4a,
                        // U1a, U4a).
                        let mut sets = Vec::new();
                        let mut missings = Vec::new();
                        if let Some(dst) = norm {
                            let c = quote_ident(dst);
                            sets.push(format!("{c} = :folded"));
                            missings.push(format!("{c} IS NULL"));
                        }
                        if let Some(idx) = bounded {
                            let c = quote_ident(idx);
                            sets.push(format!("{c} = :folded"));
                            missings.push(format!("{c} IS NULL"));
                        }
                        if let Some(h) = digest {
                            let c = quote_ident(h);
                            sets.push(format!("{c} = :digest"));
                            missings.push(format!("{c} IS NULL"));
                        }
                        let set = sets.join(", ");
                        let missing = missings.join(" OR ");
                        let mut update = format!(
                            "UPDATE {s}.{table} SET {set} WHERE ROWID = CHARTOROWID(:rid) \
                             AND ({missing})"
                        );
                        // Oracle stores an empty fold as NULL. On later runs
                        // that row still qualifies, but its digest is complete.
                        if has_folded && let Some(h) = digest {
                            let c = quote_ident(h);
                            update.push_str(&format!(" AND (:folded IS NOT NULL OR {c} IS NULL)"));
                        }
                        let h_flag_expr = match (has_folded, digest) {
                            (true, Some(h)) => {
                                format!(", CASE WHEN {} IS NULL THEN 1 ELSE 0 END", quote_ident(h))
                            }
                            _ => String::new(),
                        };
                        let mut cursor: Option<String> = None;
                        loop {
                            let rows: Vec<(String, String, bool)> = {
                                let sql = match &cursor {
                                    None => format!(
                                        "SELECT ROWIDTOCHAR(ROWID), {src_c}{h_flag_expr} \
                                         FROM {s}.{table} \
                                         WHERE ({missing}) AND {src_c} IS NOT NULL \
                                         ORDER BY ROWID FETCH FIRST {BATCH} ROWS ONLY"
                                    ),
                                    Some(_) => format!(
                                        "SELECT ROWIDTOCHAR(ROWID), {src_c}{h_flag_expr} \
                                         FROM {s}.{table} \
                                         WHERE ({missing}) AND {src_c} IS NOT NULL \
                                         AND ROWID > CHARTOROWID(:1) \
                                         ORDER BY ROWID FETCH FIRST {BATCH} ROWS ONLY"
                                    ),
                                };
                                let result = match &cursor {
                                    None => conn.query(&sql, &[]),
                                    Some(c) => conn.query(&sql, &[c]),
                                }
                                .map_err(db_err)?;
                                let mut out = Vec::new();
                                for row in result {
                                    let row = row.map_err(db_err)?;
                                    let rid: String = row.get(0).map_err(db_err)?;
                                    let v: String = row.get(1).map_err(db_err)?;
                                    let h_missing = if !h_flag_expr.is_empty() {
                                        let flag: i64 = row.get(2).map_err(db_err)?;
                                        flag != 0
                                    } else {
                                        digest.is_some()
                                    };
                                    out.push((rid, v, h_missing));
                                }
                                out
                            };
                            if rows.is_empty() {
                                break;
                            }
                            let n = rows.len();
                            for (rid, v, h_missing) in &rows {
                                match (has_folded, digest.is_some()) {
                                    (true, true) => {
                                        // `ColTy::TextIdx` on Oracle is `VARCHAR2(450 CHAR)`:
                                        // bound the folded key so >450-char strings do not
                                        // fail with `ORA-12899`.
                                        let folded =
                                            fhir_oracle_map::fold::bounded(v, NORM_BOUND_CHARS);
                                        if folded.is_empty() && !*h_missing {
                                            continue;
                                        }
                                        let h = fhir_oracle_map::fold::digest(v);
                                        conn.execute_named(
                                            &update,
                                            &[
                                                ("folded", &folded),
                                                ("digest", &h.as_slice()),
                                                ("rid", rid),
                                            ],
                                        )
                                        .map_err(db_err)?;
                                        total = total.checked_add(1).ok_or_else(|| {
                                            StoreError::Other(
                                                "backfill count overflowed".to_string(),
                                            )
                                        })?;
                                    }
                                    (true, false) => {
                                        let folded =
                                            fhir_oracle_map::fold::bounded(v, NORM_BOUND_CHARS);
                                        if folded.is_empty() {
                                            continue;
                                        }
                                        conn.execute_named(
                                            &update,
                                            &[("folded", &folded), ("rid", rid)],
                                        )
                                        .map_err(db_err)?;
                                        total = total.checked_add(1).ok_or_else(|| {
                                            StoreError::Other(
                                                "backfill count overflowed".to_string(),
                                            )
                                        })?;
                                    }
                                    (false, true) => {
                                        let h = fhir_oracle_map::fold::digest(v);
                                        conn.execute_named(
                                            &update,
                                            &[("digest", &h.as_slice()), ("rid", rid)],
                                        )
                                        .map_err(db_err)?;
                                        total = total.checked_add(1).ok_or_else(|| {
                                            StoreError::Other(
                                                "backfill count overflowed".to_string(),
                                            )
                                        })?;
                                    }
                                    (false, false) => {}
                                }
                            }
                            conn.commit().map_err(db_err)?;
                            cursor = Some(rows.last().expect("non-empty").0.clone());
                            if n < BATCH {
                                break;
                            }
                        }
                    }
                }
            }
            Ok(total)
        })
        .await
        .map_err(join_err)?
    }

    /// Execute one raw statement, for tests that must manufacture a state the
    /// public surface refuses to produce — an install that predates the stored
    /// map asset, for example. Not part of the store's contract.
    #[doc(hidden)]
    pub async fn exec_raw(&self, sql: &str) -> Result<(), StoreError> {
        let pool = self.pool.clone();
        let sql = sql.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            conn.execute(&sql, &[]).map_err(db_err)?;
            conn.commit().map_err(db_err)?;
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// Drop every table this map generated, plus the schema-wide objects.
    ///
    /// # Errors
    /// On a database failure other than "object does not exist" (tolerated,
    /// same as every other port's `drop_schema`).
    pub async fn drop_schema(&self) -> Result<(), StoreError> {
        let pool = self.pool.clone();
        let map = self.map.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            // Constraints (the Ext/Deep -> base FKs) first, or the table
            // drops below fail on a referenced parent. `user_constraints`
            // is scoped to the connecting user; since `M14.5` puts each
            // FHIR version in its own Oracle user, this connection's own
            // constraints are exactly this schema's.
            //
            // Catalog-driven, like `fhir-mssql`'s `sys.tables` sweep, not
            // map-driven (F-93): each FHIR version is its own Oracle user
            // (`M14.5`), so `user_tables` is exactly this store's world. A
            // map-driven loop left tables the connected map did not name —
            // a relocated-column table from an earlier `O10.4c` upgrade,
            // say — standing with their rows but without their FKs, and a
            // later re-shred collided with that residue (ORA-00001).
            drop_schema_with(
                &s,
                || {
                    let fks = conn.query(
                        "SELECT constraint_name, table_name FROM user_constraints \
                         WHERE constraint_type = 'R'",
                        &[],
                    );
                    let mut out = Vec::new();
                    for row in fks.map_err(db_err)? {
                        let row = row.map_err(db_err)?;
                        let cname: String = col(&row, 0, "constraint_name")?;
                        let tname: String = col(&row, 1, "table_name")?;
                        out.push((cname, tname));
                    }
                    Ok(out)
                },
                || {
                    let tables = conn.query("SELECT table_name FROM user_tables", &[]);
                    let mut out = Vec::new();
                    for row in tables.map_err(db_err)? {
                        let row = row.map_err(db_err)?;
                        out.push(col(&row, 0, "table_name")?);
                    }
                    Ok(out)
                },
                |ddl| {
                    let _ = conn.execute(ddl, &[]);
                },
            )?;
            // Not attached to a table, so no `DROP TABLE` above removed it.
            let _ = conn.execute(&fhir_oracle_map::ddl::drop_truncate_guard(&map.schema), &[]);
            conn.commit().map_err(db_err)?;
            Ok(())
        })
        .await
        .map_err(join_err)?
    }
}

/// Execute catalog-driven schema teardown over explicit FK and table listings
/// so a failed catalog listing stops teardown instead of looking like an empty
/// schema (`F-132`).
fn drop_schema_with<FFks, FTables, FExec>(
    schema_quoted: &str,
    list_fks: FFks,
    list_tables: FTables,
    mut exec_ddl: FExec,
) -> Result<(), StoreError>
where
    FFks: FnOnce() -> Result<Vec<(String, String)>, StoreError>,
    FTables: FnOnce() -> Result<Vec<String>, StoreError>,
    FExec: FnMut(&str),
{
    for (cname, tname) in list_fks()? {
        let ddl = format!(
            "ALTER TABLE {schema_quoted}.{} DROP CONSTRAINT {}",
            quote_ident(&tname),
            quote_ident(&cname)
        );
        exec_ddl(&ddl);
    }
    for tname in list_tables()? {
        let ddl = format!(
            "DROP TABLE {schema_quoted}.{} CASCADE CONSTRAINTS",
            quote_ident(&tname)
        );
        exec_ddl(&ddl);
    }
    Ok(())
}

// ------------------------------------------------------------------- put

struct PreparedPut<'a> {
    rm: &'a fhir_oracle_map::model::ResourceMap,
    out: fhir_oracle_map::shred::ShredOut,
    id: String,
    canon: String,
    base: String,
    hist: String,
}

/// Oracle stores `''` as NULL, so an empty string would be lost without a word
/// (`M14.44`). FHIR allows none, so it is refused by path.
fn refuse_empty_strings(
    v: &serde_json::Value,
    path: &str,
) -> Result<(), fhir_oracle_map::ShredError> {
    use serde_json::Value;
    match v {
        Value::String(s) if s.is_empty() => Err(fhir_oracle_map::ShredError::at(
            path,
            "a string must not be empty (M14.44)",
        )),
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| refuse_empty_strings(item, path)),
        Value::Object(members) => members.iter().try_for_each(|(key, member)| {
            if path.is_empty() {
                refuse_empty_strings(member, key)
            } else {
                refuse_empty_strings(member, &format!("{path}.{key}"))
            }
        }),
        _ => Ok(()),
    }
}

fn prepare_put<'a>(
    map: &'a RelMap,
    resource: &serde_json::Value,
) -> Result<PreparedPut<'a>, StoreError> {
    let rtype = resource
        .get("resourceType")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::Other("resource has no resourceType".into()))?
        .to_string();
    let rm = map
        .resources
        .get(&rtype)
        .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
    // First: what this engine cannot hold is refused by the same path wherever
    // it stands, also inside a contained resource.
    refuse_empty_strings(resource, "")?;
    let out = fhir_oracle_map::shred::shred_in_map(map, rm, resource)?;
    let id = out
        .id
        .clone()
        .ok_or_else(|| StoreError::Other("resource has no id".into()))?;
    let canon = fhir_oracle_map::canon::canonicalize(resource);
    let base = quote_ident(&rm.base_table().name);
    let hist = qualified(
        &map.schema,
        &rm.find_table(fhir_oracle_map::model::TableKind::History)
            .map(|(_, t)| t.name.clone())
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?,
    );
    Ok(PreparedPut {
        rm,
        out,
        id,
        canon,
        base,
        hist,
    })
}

impl OracleStore {
    /// Create or replace a resource, appending one history row (spec T1/T2).
    ///
    /// # Errors
    /// If the resource fails to shred, or on a database failure.
    pub async fn put(
        &self,
        resource: &serde_json::Value,
        audit: &crate::Audit,
    ) -> Result<crate::PutOutcome, StoreError> {
        self.put_audited(resource, None, audit).await
    }

    /// Write a resource, optionally guarded by the version the caller expects
    /// (`H5.4a`). `Some(0)` means "no current resource"; with any other version
    /// than the current one nothing is written, and the caller gets
    /// [`StoreError::Conflict`]. The check and the write are one transaction.
    ///
    /// # Errors
    /// As [`Self::put`], and on a version conflict.
    pub async fn put_audited(
        &self,
        resource: &serde_json::Value,
        expected_version: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<crate::PutOutcome, StoreError> {
        self.put_if(resource, expected_version, None, audit).await
    }

    /// [`Self::put`] under a version precondition and search criteria.
    async fn put_if(
        &self,
        resource: &serde_json::Value,
        expected_version: Option<i64>,
        criteria: Option<Arc<Criteria>>,
        audit: &crate::Audit,
    ) -> Result<crate::PutOutcome, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        let resource = resource.clone();
        let audit = audit.clone();
        tokio::task::spawn_blocking(move || {
            let prep = prepare_put(&map, &resource)?;
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);

            let settled = criteria.map_or(Ok(()), |c| {
                take_turn(&conn, &map, &c.lock)?;
                settle(&conn, &c)
            });
            let outcome =
                settled.and_then(|()| put_in_tx(&conn, &keys, &s, &prep, expected_version, &audit));
            let Err(e) = outcome else {
                conn.commit().map_err(db_err)?;
                return outcome;
            };
            let _ = conn.rollback();
            // Racing first creates of an id have nothing to lock (M14.42) and
            // meet on the primary key. To the loser that is a version conflict.
            if expected_version.is_some() && e.to_string().contains("ORA-00001") {
                let winner = lock_id(&conn, &s, &prep.base, &prep.hist, &prep.id);
                let _ = conn.rollback();
                let winner = winner?;
                check_expected(winner.live, winner.version_id - 1, expected_version)?;
            }
            Err(e)
        })
        .await
        .map_err(join_err)?
    }
}

fn put_in_tx(
    conn: &Connection,
    keys: &crate::chain::KeyRing,
    s: &str,
    write: &PreparedPut<'_>,
    expected: Option<i64>,
    audit: &crate::Audit,
) -> Result<crate::PutOutcome, StoreError> {
    let PreparedPut {
        rm,
        out,
        id,
        canon,
        base,
        hist,
    } = write;
    let Locked {
        version_id,
        last_updated,
        prev_256,
        prev_3,
        live,
    } = lock_id(conn, s, base, hist, id)?;
    let ts = last_updated.as_str();
    check_expected(live, version_id - 1, expected)?;

    let existed = live.is_some();
    if existed {
        conn.execute(&format!("DELETE FROM {s}.{base} WHERE \"id\" = :1"), &[id])
            .map_err(db_err)?;
    }

    write_shredded(conn, s, base, rm, id, version_id, ts, out)?;

    let op = if existed { "U" } else { "C" };
    let pre = crate::chain::preimage(id, version_id, ts, op, Some(canon), audit.into());
    let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
    let row_mac = keys
        .signing()
        .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

    let cols = [
        "\"id\"",
        "\"version_id\"",
        "\"last_updated\"",
        "\"op\"",
        "\"resource\"",
        "\"actor\"",
        "\"actor_source\"",
        "\"client\"",
        "\"request_id\"",
        "\"reason\"",
        "\"prev_hash\"",
        "\"row_hash\"",
        "\"prev_hash_sha3\"",
        "\"row_hash_sha3\"",
        "\"row_mac\"",
    ]
    .map(String::from)
    .to_vec();
    let vals = vec![
        Bound::Str(Some(id.to_string())),
        Bound::I64(Some(version_id)),
        Bound::Timestamp(parse_ts(ts)),
        Bound::Str(Some(op.to_string())),
        Bound::Str(Some(canon.to_string())),
        Bound::Str(Some(audit.actor.clone())),
        Bound::Str(audit.actor_source.clone()),
        Bound::Str(audit.client.clone()),
        Bound::Str(audit.request_id.clone()),
        Bound::Str(audit.reason.clone()),
        Bound::Bytes(prev_256),
        Bound::Bytes(Some(row_hash)),
        Bound::Bytes(prev_3),
        Bound::Bytes(Some(row_sha3)),
        Bound::Str(row_mac),
    ];
    insert_row(conn, hist, &cols, &vals)?;

    Ok(crate::PutOutcome {
        id: id.to_string(),
        version_id,
        last_updated: ts.to_string(),
        created: !existed,
    })
}

// ------------------------------------------------------------------- get

impl OracleStore {
    /// Read a resource back, reconstructed from its rows.
    ///
    /// # Errors
    /// As [`Self::get_all`].
    pub async fn get(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        Ok(self.get_versioned(rtype, id).await?.map(|got| got.resource))
    }

    /// A resource with the version it has and the time that was written.
    ///
    /// All three come from one snapshot, so the version is the body's own: a caller
    /// can send it back as the version it expects ([`Self::put_audited`]).
    ///
    /// # Errors
    /// As [`Self::get_all`].
    pub async fn get_versioned(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Option<crate::Got>, StoreError> {
        let one = [(rtype.to_string(), id.to_string())];
        Ok(self.get_all(&one).await?.pop().flatten())
    }

    /// Several resources, in the order asked for and all from one snapshot
    /// (`db:R4.5`). `None` stands where there is no such resource.
    ///
    /// Each table of a type is read once for every `READ_AT_ONCE` ids, however
    /// many are asked for (`P6.7`).
    ///
    /// # Errors
    /// If a resource type is unknown, a stored row cannot be read, or on a database
    /// failure.
    pub async fn get_all(
        &self,
        items: &[(String, String)],
    ) -> Result<Vec<Option<crate::Got>>, StoreError> {
        let mut wanted = std::collections::BTreeMap::new();
        for (rtype, id) in items {
            if !self.map.resources.contains_key(rtype) {
                return Err(StoreError::Unsupported("unknown resource type".to_string()));
            }
            wanted
                .entry(rtype.clone())
                .or_insert_with(std::collections::BTreeSet::new)
                .insert(id.clone());
        }
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let items = items.to_vec();
        let map = self.map.clone();
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            let found = snapshot(&conn, || {
                let mut found = std::collections::HashMap::new();
                for (rtype, ids) in &wanted {
                    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                    let mut of_type = GotById::new();
                    for some in ids.chunks(READ_AT_ONCE) {
                        of_type.extend(read_some(&conn, &s, &map.resources[rtype], some)?);
                    }
                    found.insert(rtype.clone(), of_type);
                }
                Ok(found)
            })?;
            // Copied, not moved: one resource may be asked for twice.
            Ok(items
                .iter()
                .map(|(rtype, id)| {
                    let got = found.get(rtype)?.get(id)?;
                    Some(crate::Got {
                        resource: got.resource.clone(),
                        version_id: got.version_id,
                        last_updated: got.last_updated.clone(),
                    })
                })
                .collect())
        })
        .await
        .map_err(join_err)?
    }

    /// What a reference search parameter points at, from the resources in `ids`:
    /// `(type, id)` pairs, each once. This is what `_include` needs.
    ///
    /// # Errors
    /// If the type or the parameter is unknown, if the parameter is not a reference,
    /// or on a database failure.
    pub async fn refs_of(
        &self,
        rtype: &str,
        ids: &[String],
        param: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        use fhir_oracle_map::model::TargetKind;
        let map = self.map.clone();
        let rm = map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let def =
            rm.search.iter().find(|d| d.code == param).ok_or_else(|| {
                StoreError::Other(format!("unknown _include parameter {param:?}"))
            })?;
        let mut references = Vec::new();
        for t in &def.targets {
            if let TargetKind::Reference {
                c_type,
                c_id,
                types,
                ..
            } = &t.kind
            {
                references.push((t.table, c_type, c_id, types, &t.filter));
            }
        }
        if references.is_empty() {
            return Err(StoreError::Other(format!(
                "search parameter {param:?} is not a reference"
            )));
        }
        let s = quote_ident(&map.schema);
        struct RefFilterSpec {
            col_q: String,
            dig_q: Option<String>,
            is_clob: bool,
            val: String,
            dig: Vec<u8>,
        }
        struct RefReadSpec {
            sql: String,
            types: Vec<String>,
            filters: Vec<RefFilterSpec>,
        }
        // No `DISTINCT`: Oracle has none for a `CLOB`.
        let reads: Vec<RefReadSpec> = references
            .into_iter()
            .map(|(table_idx, c_type, c_id, types, filters)| {
                let key = if table_idx == 0 { "id" } else { "rid" };
                let tmeta = &rm.tables[fhir_oracle_map::model::index(table_idx)];
                let table = quote_ident(&tmeta.name);
                let (c_type, c_id) = (quote_ident(c_type), quote_ident(c_id));
                let sql = format!(
                    "SELECT {c_type}, {c_id} FROM {s}.{table} \
                     WHERE {c_type} IS NOT NULL AND {c_id} IS NOT NULL AND \"{key}\" IN "
                );
                let fspecs = filters
                    .iter()
                    .map(|f| {
                        let dig_col = tmeta
                            .adjunct_cols
                            .iter()
                            .find(|a| a.source == f.col)
                            .and_then(|a| a.digest.clone());
                        let is_clob = tmeta.cols.iter().any(|c| {
                            c.name == f.col
                                && matches!(
                                    c.ty,
                                    fhir_oracle_map::model::ColTy::Text
                                        | fhir_oracle_map::model::ColTy::Jsonb
                                )
                        });
                        RefFilterSpec {
                            col_q: quote_ident(&f.col),
                            dig_q: dig_col.map(|h| quote_ident(&h)),
                            is_clob,
                            val: f.value.clone(),
                            dig: fhir_oracle_map::fold::digest(&f.value).to_vec(),
                        }
                    })
                    .collect();
                RefReadSpec {
                    sql,
                    types: types.clone(),
                    filters: fspecs,
                }
            })
            .collect();
        let ids = ids.to_vec();
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let mut out = std::collections::BTreeSet::new();
            for RefReadSpec {
                sql,
                types,
                filters: fspecs,
            } in &reads
            {
                for some in ids.chunks(READ_AT_ONCE) {
                    let (marks, mut params) = in_list(some);
                    let mut filter_clause = String::new();
                    for RefFilterSpec {
                        col_q: fc,
                        dig_q: dig_col,
                        is_clob,
                        val,
                        dig,
                    } in fspecs
                    {
                        if let Some(hc) = dig_col {
                            params.push(dig as &dyn ToSql);
                            let hp = params.len();
                            filter_clause.push_str(&format!(" AND {hc} = :{hp}"));
                        }
                        if *is_clob {
                            params.push(val as &dyn ToSql);
                            let vp = params.len();
                            filter_clause.push_str(&format!(
                                " AND DBMS_LOB.COMPARE({fc}, TO_CLOB(:{vp})) = 0"
                            ));
                        } else {
                            params.push(val as &dyn ToSql);
                            let vp = params.len();
                            filter_clause.push_str(&format!(" AND {fc} = :{vp}"));
                        }
                    }
                    let rows = conn
                        .query(&format!("{sql}({marks}){filter_clause}"), &params)
                        .map_err(db_err)?;
                    for row in rows {
                        let row = row.map_err(db_err)?;
                        let rt: String = col(&row, 0, "reference type")?;
                        if types.is_empty() || types.contains(&rt) {
                            out.insert((rt, col::<String>(&row, 1, "reference id")?));
                        }
                    }
                }
            }
            Ok(out.into_iter().collect())
        })
        .await
        .map_err(join_err)?
    }
}

/// How many resources one statement reads at most (`P6.7`). Before 23ai a list
/// holds at most 1,000 values.
const READ_AT_ONCE: usize = 900;

type ReconInputs = std::collections::HashMap<String, fhir_oracle_map::reconstruct::ReconIn>;

/// The current resources of one type, by id.
type GotById = std::collections::HashMap<String, crate::Got>;

/// The markers and the parameters of an `IN` list.
fn in_list<'a>(ids: &'a [&'a str]) -> (String, Vec<&'a dyn ToSql>) {
    let marks: Vec<String> = (1..=ids.len()).map(|n| format!(":{n}")).collect();
    (
        marks.join(","),
        ids.iter().map(|id| id as &dyn ToSql).collect(),
    )
}

/// The input of the resource that `row` belongs to, named in its column `owner`.
fn input_of<'a>(
    inputs: &'a mut ReconInputs,
    row: &Row,
    owner: usize,
) -> Result<&'a mut fhir_oracle_map::reconstruct::ReconIn, StoreError> {
    let id: String = col(row, owner, "owner")?;
    inputs.get_mut(&id).ok_or_else(unread_owner)
}

fn unread_owner() -> StoreError {
    StoreError::Other("a stored row belongs to a resource that was not asked for".into())
}

// --------------------------------------------------------- history / vread

impl OracleStore {
    fn hist_target(&self, rtype: &str) -> Result<(String, String), StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let hist = rm
            .find_table(fhir_oracle_map::model::TableKind::History)
            .map(|(_, t)| quote_ident(&t.name))
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
        Ok((quote_ident(&self.map.schema), hist))
    }

    /// Every stored version of a resource, newest first.
    ///
    /// # Errors
    /// If the resource type is unknown, a stored resource fails to parse, or
    /// on a database failure.
    pub async fn history(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::HistEntry>, StoreError> {
        let (s, hist) = self.hist_target(rtype)?;
        let pool = self.pool.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let rows = conn
                .query(
                    &format!(
                        "SELECT \"version_id\",\"last_updated\",\"op\",\"resource\" FROM {s}.{hist} \
                         WHERE \"id\" = :1 ORDER BY \"version_id\" DESC"
                    ),
                    &[&id],
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(hist_entry(&row.map_err(db_err)?)?);
            }
            Ok(out)
        })
        .await
        .map_err(join_err)?
    }

    /// One specific version, as it was stored.
    ///
    /// # Errors
    /// If the resource type is unknown, the stored resource fails to parse,
    /// or on a database failure.
    pub async fn vread(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<crate::HistEntry>, StoreError> {
        let (s, hist) = self.hist_target(rtype)?;
        let pool = self.pool.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let row = conn.query_row(
                &format!(
                    "SELECT \"version_id\",\"last_updated\",\"op\",\"resource\" FROM {s}.{hist} \
                     WHERE \"id\" = :1 AND \"version_id\" = :2"
                ),
                &[&id, &version_id],
            );
            match row {
                Ok(r) => Ok(Some(hist_entry(&r)?)),
                Err(e) if e.kind() == oracle::ErrorKind::NoDataFound => Ok(None),
                Err(e) => Err(db_err(e)),
            }
        })
        .await
        .map_err(join_err)?
    }

    /// Delete a resource, leaving a tombstone in history.
    ///
    /// # Errors
    /// If the resource type is unknown or on a database failure.
    pub async fn delete(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, StoreError> {
        self.delete_if(rtype, id, None, None, audit).await
    }

    /// Delete, reporting whether there was anything to delete.
    ///
    /// # Errors
    /// As [`Self::delete`].
    pub async fn delete_audited(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<bool, StoreError> {
        Ok(self.delete(rtype, id, audit).await?.is_some())
    }

    /// Delete only if the current version is the one the caller expects
    /// (`H5.4c`), the delete counterpart of [`Self::put_audited`].
    ///
    /// `None` is [`Self::delete_audited`]. With no current resource, `Some(0)`
    /// answers `false` and any other version conflicts. A conflict deletes
    /// nothing and appends no history row.
    ///
    /// # Errors
    /// As [`Self::delete`], and on a version conflict.
    pub async fn delete_expected_audited(
        &self,
        rtype: &str,
        id: &str,
        expected_version: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<bool, StoreError> {
        Ok(self
            .delete_if(rtype, id, expected_version, None, audit)
            .await?
            .is_some())
    }

    /// [`Self::delete`] under a version precondition and search criteria.
    async fn delete_if(
        &self,
        rtype: &str,
        id: &str,
        expected: Option<i64>,
        criteria: Option<Arc<Criteria>>,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        let rtype = rtype.to_string();
        let id = id.to_string();
        let audit = audit.clone();
        tokio::task::spawn_blocking(move || {
            let rm = map
                .resources
                .get(&rtype)
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            let base = quote_ident(&rm.base_table().name);
            let hist = qualified(
                &map.schema,
                &rm.find_table(fhir_oracle_map::model::TableKind::History)
                    .map(|(_, t)| t.name.clone())
                    .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?,
            );
            let settled = criteria.map_or(Ok(()), |c| {
                take_turn(&conn, &map, &c.lock)?;
                // Locked before the search, so what matches then still does when
                // it is deleted.
                lock_id(&conn, &s, &base, &hist, &id)?;
                settle(&conn, &c)
            });
            let outcome = settled
                .and_then(|()| delete_in_tx(&conn, &keys, &s, &base, &hist, &id, expected, &audit));
            match &outcome {
                Ok(_) => conn.commit().map_err(db_err)?,
                Err(_) => {
                    let _ = conn.rollback();
                }
            }
            outcome
        })
        .await
        .map_err(join_err)?
    }
}

#[allow(clippy::too_many_arguments)]
fn delete_in_tx(
    conn: &Connection,
    keys: &crate::chain::KeyRing,
    s: &str,
    base: &str,
    hist: &str,
    id: &str,
    expected: Option<i64>,
    audit: &crate::Audit,
) -> Result<Option<i64>, StoreError> {
    let Locked {
        version_id,
        last_updated: ts,
        prev_256,
        prev_3,
        live,
    } = lock_id(conn, s, base, hist, id)?;
    check_expected(live, version_id - 1, expected)?;
    if live.is_none() {
        return Ok(None);
    }
    conn.execute(&format!("DELETE FROM {s}.{base} WHERE \"id\" = :1"), &[&id])
        .map_err(db_err)?;

    let pre = crate::chain::preimage(id, version_id, &ts, "D", None, audit.into());
    let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
    let row_mac = keys
        .signing()
        .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

    let cols = [
        "\"id\"",
        "\"version_id\"",
        "\"last_updated\"",
        "\"op\"",
        "\"actor\"",
        "\"actor_source\"",
        "\"client\"",
        "\"request_id\"",
        "\"reason\"",
        "\"prev_hash\"",
        "\"row_hash\"",
        "\"prev_hash_sha3\"",
        "\"row_hash_sha3\"",
        "\"row_mac\"",
    ]
    .map(String::from)
    .to_vec();
    let vals = vec![
        Bound::Str(Some(id.to_string())),
        Bound::I64(Some(version_id)),
        Bound::Timestamp(parse_ts(&ts)),
        Bound::Str(Some("D".to_string())),
        Bound::Str(Some(audit.actor.clone())),
        Bound::Str(audit.actor_source.clone()),
        Bound::Str(audit.client.clone()),
        Bound::Str(audit.request_id.clone()),
        Bound::Str(audit.reason.clone()),
        Bound::Bytes(prev_256),
        Bound::Bytes(Some(row_hash)),
        Bound::Bytes(prev_3),
        Bound::Bytes(Some(row_sha3)),
        Bound::Str(row_mac),
    ];
    insert_row(conn, hist, &cols, &vals)?;
    Ok(Some(version_id))
}

// --------------------------------------------------------------- audit chain

impl OracleStore {
    /// Recompute every history chain and report anywhere the stored hashes
    /// or keyed tag disagree with what the rows themselves imply.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn verify_audit(&self) -> Result<Vec<crate::ChainBreak>, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let (breaks, _) = verify_audit_in(&conn, &map, &keys)?;
            Ok(breaks)
        })
        .await
        .map_err(join_err)?
    }

    /// Single cryptographic summary of every resource chain tip (`M3.16c`).
    ///
    /// Reads inside a consistent `SERIALIZABLE` snapshot (`M14.19`) and
    /// hashes `(resource type, id, latest version, row_hash, row_hash_sha3)`
    /// sorted by resource type then `id`, formatted as
    /// `<chains>:<sha256-hex>`, or signed via [`crate::chain::mac`] when a
    /// signing key is configured.
    ///
    /// # Errors
    /// On a database failure or count overflow.
    pub async fn chain_witness(&self) -> Result<String, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        tokio::task::spawn_blocking(move || -> Result<String, StoreError> {
            use sha2::{Digest as _, Sha256};

            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);

            for attempt in 0..4u8 {
                conn.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
                    .map_err(db_err)?;
                let work: Result<(u64, [u8; 32]), StoreError> = (|| {
                    let mut acc = Sha256::new();
                    let mut chains = 0u64;
                    for rm in map.resources.values() {
                        let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::History) else {
                            continue;
                        };
                        let hist = quote_ident(&t.name);
                        let rows = conn
                            .query(
                                &format!(
                                    "SELECT h.\"id\", h.\"version_id\", h.\"row_hash\", h.\"row_hash_sha3\" \
                                     FROM {s}.{hist} h \
                                     WHERE h.\"version_id\" = ( \
                                         SELECT MAX(h2.\"version_id\") FROM {s}.{hist} h2 WHERE h2.\"id\" = h.\"id\" \
                                     ) \
                                     ORDER BY h.\"id\" ASC"
                                ),
                                &[],
                            )
                            .map_err(db_err)?;
                        for row in rows {
                            let row = row.map_err(db_err)?;
                            let id: String = col(&row, 0, "id")?;
                            let version: i64 = col(&row, 1, "version_id")?;
                            let h256: Option<Vec<u8>> = col_opt(&row, 2, "row_hash")?;
                            let h3: Option<Vec<u8>> = col_opt(&row, 3, "row_hash_sha3")?;
                            acc.update(rm.name.as_bytes());
                            acc.update(b"|");
                            acc.update(id.as_bytes());
                            acc.update(b"|");
                            acc.update(version.to_string().as_bytes());
                            acc.update(b"|");
                            acc.update(h256.unwrap_or_default());
                            acc.update(b"|");
                            acc.update(h3.unwrap_or_default());
                            acc.update(b"\n");
                            chains = chains.checked_add(1).ok_or_else(|| {
                                StoreError::Other("chain witness count overflow".into())
                            })?;
                        }
                    }
                    let digest: [u8; 32] = acc.finalize().into();
                    Ok((chains, digest))
                })();
                if let Err(err) = conn.rollback() {
                    let _ = conn.close_with_mode(oracle::conn::CloseMode::Drop);
                    return Err(db_err(err));
                }
                match work {
                    Err(StoreError::Db(ref msg)) if attempt < 3 && read_again(msg) => {
                        continue;
                    }
                    Err(e) => return Err(e),
                    Ok((chains, digest)) => {
                        let body = format!("{chains}:{}", hex_encode(&digest));
                        return Ok(match keys.signing() {
                            Some(k) => crate::chain::mac(k, None, body.as_bytes()),
                            None => body,
                        });
                    }
                }
            }
            unreachable!("loop always returns on attempt == 3")
        })
        .await
        .map_err(join_err)?
    }

    /// Counter-sign every history row under the current signing key (`M3.16d`),
    /// returning how many rows were signed.
    ///
    /// Verification and counter-signing share one `SERIALIZABLE` transaction,
    /// so the rows signed are exactly the rows verified. If any chain fails
    /// verification, or `policy` does not accept the rows no held key vouches
    /// for, nothing is counter-signed. Counter-signatures are written to
    /// `fhir_oracle_countersign` without touching historical `row_mac` tags.
    ///
    /// # Errors
    /// If no signing key is configured, if verification reports any break, if
    /// `policy` refuses (the error gives the counts), or on a database error.
    pub async fn resign_history(
        &self,
        audit: &crate::Audit,
        reason: &str,
        policy: crate::chain::ResignPolicy,
    ) -> Result<u64, StoreError> {
        let Some(signing_key) = self.keys.signing().cloned() else {
            return Err(StoreError::Other("re-signing needs a signing key".into()));
        };
        let key_id = signing_key.id().to_string();
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        let actor = audit.actor.clone();
        let reason_str = reason.to_string();

        let total = tokio::task::spawn_blocking(move || -> Result<u64, StoreError> {
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            let cs_table = qualified(&map.schema, "fhir_oracle_countersign");

            for attempt in 0..4u8 {
                conn.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
                    .map_err(db_err)?;
                let work: Result<u64, StoreError> = (|| {
                    let (breaks, counts) = verify_audit_in(&conn, &map, &keys)?;
                    if !breaks.is_empty() {
                        return Err(StoreError::Other(format!(
                            "refusing to re-sign: {} chain break(s) found, first {}/{} version {} [{}]: {}. \
                             Re-signing unverified history would give forged rows the new key's authority.",
                            breaks.len(),
                            breaks[0].rtype,
                            breaks[0].id,
                            breaks[0].version_id,
                            breaks[0].algorithm,
                            breaks[0].detail
                        )));
                    }
                    policy
                        .permit(&counts)
                        .map_err(|e| StoreError::Other(e.to_string()))?;

                    let mut total = 0u64;
                    for rm in map.resources.values() {
                        let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::History)
                        else {
                            continue;
                        };
                        let hist = quote_ident(&t.name);
                        let rows = conn
                            .query(
                                &format!(
                                    "SELECT \"id\", \"version_id\", \"last_updated\", \"op\", \
                                            \"resource\", \"actor\", \"prev_hash\", \"actor_source\", \
                                            \"client\", \"request_id\", \"reason\" \
                                     FROM {s}.{hist} ORDER BY \"id\", \"version_id\""
                                ),
                                &[],
                            )
                            .map_err(db_err)?;
                        for row in rows {
                            let row = row.map_err(db_err)?;
                            let id: String = col(&row, 0, "id")?;
                            let version_id: i64 = col(&row, 1, "version_id")?;
                            let ts = fmt_ora_micros(&col::<oracle::sql_type::Timestamp>(
                                &row,
                                2,
                                "last_updated",
                            )?);
                            let op: String = col(&row, 3, "op")?;
                            let resource: Option<String> = col_opt(&row, 4, "resource")?;
                            let row_actor: String = col(&row, 5, "actor")?;
                            let prev_256: Option<Vec<u8>> = col_opt(&row, 6, "prev_hash")?;
                            let actor_source: Option<String> = col_opt(&row, 7, "actor_source")?;
                            let client: Option<String> = col_opt(&row, 8, "client")?;
                            let request_id: Option<String> = col_opt(&row, 9, "request_id")?;
                            let reason: Option<String> = col_opt(&row, 10, "reason")?;
                            let pre = crate::chain::preimage(
                                &id,
                                version_id,
                                &ts,
                                &op,
                                resource.as_deref(),
                                crate::chain::Envelope {
                                    actor: &row_actor,
                                    actor_source: actor_source.as_deref(),
                                    client: client.as_deref(),
                                    request_id: request_id.as_deref(),
                                    reason: reason.as_deref(),
                                },
                            );
                            let tag = crate::chain::mac(&signing_key, prev_256.as_deref(), &pre);
                            match conn.execute(
                                &format!(
                                    "INSERT INTO {cs_table} \
                                       (\"rtype\", \"id\", \"version_id\", \"row_mac\", \"actor\", \"reason\") \
                                     VALUES (:1, :2, :3, :4, :5, :6)"
                                ),
                                &[&rm.name, &id, &version_id, &tag, &actor, &reason_str],
                            ) {
                                Ok(_) => {}
                                Err(e) if e.db_error().is_some_and(|d| d.code() == 1) => {}
                                Err(e) => return Err(db_err(e)),
                            }
                            total = total.checked_add(1).ok_or_else(|| {
                                StoreError::Other("countersign row count overflow".into())
                            })?;
                        }
                    }
                    Ok(total)
                })();

                match work {
                    Ok(n) => {
                        if let Err(err) = conn.commit() {
                            let _ = conn.rollback();
                            if attempt < 3 && read_again(&err.to_string()) {
                                continue;
                            }
                            return Err(db_err(err));
                        }
                        return Ok(n);
                    }
                    Err(StoreError::Db(ref msg)) if attempt < 3 && read_again(msg) => {
                        let _ = conn.rollback();
                        continue;
                    }
                    Err(e) => {
                        let _ = conn.rollback();
                        return Err(e);
                    }
                }
            }
            unreachable!("loop always returns on attempt == 3")
        })
        .await
        .map_err(join_err)??;

        tracing::warn!(
            key_id = %key_id,
            actor = %audit.actor,
            %reason,
            rows = total,
            "counter-signed history under a new key"
        );
        self.emit_checkpoint("after-resign").await;
        Ok(total)
    }

    /// Compute a checkpoint and log it on the `audit_checkpoint` target
    /// (`M3.16c`).
    ///
    /// Never fatal: a checkpoint that cannot be taken must not stop the server
    /// serving, but must be loud enough to notice.
    ///
    /// It reads and verifies all of history. After an erasure the store logs
    /// the witness alone.
    pub async fn emit_checkpoint(&self, reason: &str) {
        match self.verify_audit().await {
            Ok(breaks) if breaks.is_empty() => match self.chain_witness().await {
                Ok(witness) => tracing::info!(
                    target: "audit_checkpoint",
                    schema = %self.map.schema,
                    fhir_version = %self.map.fhir_version,
                    keyed = self.keys.signing().is_some(),
                    %reason,
                    %witness,
                    "chain checkpoint: verified"
                ),
                Err(e) => tracing::error!(
                    target: "audit_checkpoint",
                    schema = %self.map.schema,
                    error = %e,
                    %reason,
                    "chain checkpoint failed"
                ),
            },
            Ok(breaks) => tracing::error!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                breaks = breaks.len(),
                %reason,
                "chain checkpoint: BREAKS FOUND"
            ),
            Err(e) => tracing::error!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                error = %e,
                %reason,
                "chain checkpoint failed"
            ),
        }
    }
}

/// The breaks found, and how many rows' tags got each verdict.
fn verify_audit_in(
    conn: &oracle::Connection,
    map: &fhir_oracle_map::model::RelMap,
    keys: &crate::chain::KeyRing,
) -> Result<(Vec<crate::ChainBreak>, crate::chain::MacCounts), StoreError> {
    let s = quote_ident(&map.schema);
    let mut breaks = Vec::new();
    let mut counts = crate::chain::MacCounts::default();

    let cs_table = qualified(&map.schema, "fhir_oracle_countersign");
    let mut countersigns: std::collections::HashMap<(String, String, i64), String> =
        std::collections::HashMap::new();
    match conn.query(
        &format!("SELECT \"rtype\",\"id\",\"version_id\",\"row_mac\" FROM {cs_table} ORDER BY \"seq\" ASC"),
        &[],
    ) {
        Ok(rows) => {
            for row in rows {
                let row = row.map_err(db_err)?;
                let rtype: String = col(&row, 0, "rtype")?;
                let id: String = col(&row, 1, "id")?;
                let version_id: i64 = col(&row, 2, "version_id")?;
                let row_mac: String = col(&row, 3, "row_mac")?;
                countersigns.insert((rtype, id, version_id), row_mac);
            }
        }
        // A schema predating the countersign table raises ORA-00942;
        // every other error must propagate rather than hiding tampering.
        Err(e) if e.db_error().is_some_and(|d| d.code() == 942) => {}
        Err(e) => return Err(db_err(e)),
    }

    for rm in map.resources.values() {
        let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::History) else {
            continue;
        };
        let hist = quote_ident(&t.name);
        let rows = conn
            .query(
                &format!(
                    "SELECT \"id\",\"version_id\",\"last_updated\",\"op\",\"resource\",\"actor\",\
                            \"prev_hash\",\"row_hash\",\"prev_hash_sha3\",\"row_hash_sha3\",\"row_mac\",\
                            \"actor_source\",\"client\",\"request_id\",\"reason\" \
                     FROM {s}.{hist} ORDER BY \"id\", \"version_id\""
                ),
                &[],
            )
            .map_err(db_err)?;

        let mut verifier = crate::chain::ChainVerifier::new(keys);

        for row in rows {
            let row = row.map_err(db_err)?;
            let id: String = col(&row, 0, "id")?;
            let version_id: i64 = col(&row, 1, "version_id")?;
            // TIMESTAMP(6) formatted to match `utc_micros`'s own
            // output exactly, or every row fails to verify against
            // itself — see `fhir-mssql`'s analogous comment on
            // `hist_entry`.
            let last_updated = fmt_ora_micros(&col::<oracle::sql_type::Timestamp>(
                &row,
                2,
                "last_updated",
            )?);
            let op: String = col(&row, 3, "op")?;
            let resource: Option<String> = col_opt(&row, 4, "resource")?;
            let actor: String = col(&row, 5, "actor")?;
            let prev_256: Option<Vec<u8>> = col_opt(&row, 6, "prev_hash")?;
            let row_256: Option<Vec<u8>> = col_opt(&row, 7, "row_hash")?;
            let prev_3: Option<Vec<u8>> = col_opt(&row, 8, "prev_hash_sha3")?;
            let row_3: Option<Vec<u8>> = col_opt(&row, 9, "row_hash_sha3")?;
            let row_mac: Option<String> = col_opt(&row, 10, "row_mac")?;
            let actor_source: Option<String> = col_opt(&row, 11, "actor_source")?;
            let client: Option<String> = col_opt(&row, 12, "client")?;
            let request_id: Option<String> = col_opt(&row, 13, "request_id")?;
            let reason: Option<String> = col_opt(&row, 14, "reason")?;

            let countersign = countersigns
                .get(&(rm.name.clone(), id.clone(), version_id))
                .map(String::as_str);
            let verdict = verifier.check_row(
                &crate::chain::AuditRow {
                    rtype: &rm.name,
                    id: &id,
                    version_id,
                    last_updated: &last_updated,
                    op: &op,
                    resource: resource.as_deref(),
                    by: crate::chain::Envelope {
                        actor: &actor,
                        actor_source: actor_source.as_deref(),
                        client: client.as_deref(),
                        request_id: request_id.as_deref(),
                        reason: reason.as_deref(),
                    },
                    prev_sha256: prev_256.as_deref(),
                    row_sha256: row_256.as_deref(),
                    prev_sha3: prev_3.as_deref(),
                    row_sha3: row_3.as_deref(),
                    row_mac: row_mac.as_deref(),
                    countersign,
                },
                &mut breaks,
            );
            counts.record(&verdict);
            log_mac_warning(&rm.name, &id, version_id, verdict);
        }
    }
    Ok((breaks, counts))
}

fn log_mac_warning(rtype: &str, id: &str, version_id: i64, verdict: crate::chain::MacCheck) {
    match verdict {
        crate::chain::MacCheck::Unverifiable { key_id } => tracing::warn!(
            %rtype, %id, version_id, %key_id,
            "row is signed with a key this process does not hold; not checked"
        ),
        crate::chain::MacCheck::Malformed => tracing::warn!(
            %rtype, %id, version_id,
            "row_mac is not <key-id>:<hex>; not checked"
        ),
        crate::chain::MacCheck::Ok
        | crate::chain::MacCheck::Absent
        | crate::chain::MacCheck::Mismatch => {}
    }
}

// ------------------------------------------------------------------- purge

impl OracleStore {
    /// Log the witness over the chain heads without verifying history, and say
    /// that it was not verified (`M3.16c`). For the start of a server, which a full
    /// check of a large database would hold up.
    ///
    /// Never fatal, like [`Self::emit_checkpoint`].
    pub async fn emit_witness(&self, reason: &str) {
        match self.chain_witness().await {
            Ok(witness) => tracing::info!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                fhir_version = %self.map.fhir_version,
                keyed = self.keys.signing().is_some(),
                %reason,
                %witness,
                "chain checkpoint: witness only, history not verified"
            ),
            Err(e) => tracing::error!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                error = %e,
                %reason,
                "chain checkpoint failed"
            ),
        }
    }

    /// GDPR Art. 17: replace a resource's history with a tombstone.
    ///
    /// `existed` is also true for a resource already deleted, whose history was
    /// still there to erase.
    ///
    /// # Errors
    /// If the resource type is unknown or on a database failure.
    pub async fn purge(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<crate::PurgeReport, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        let kind = rtype;
        let rtype = rtype.to_string();
        let id = id.to_string();
        let audit = audit.clone();
        let report = tokio::task::spawn_blocking(move || {
            let rm = map
                .resources
                .get(&rtype)
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            let base = quote_ident(&rm.base_table().name);
            let hist = qualified(
                &map.schema,
                &rm.find_table(fhir_oracle_map::model::TableKind::History)
                    .map(|(_, t)| t.name.clone())
                    .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?,
            );

            let result = (|| -> Result<crate::PurgeReport, StoreError> {
                // H5.4b: no version can be written between here and the commit.
                // The tip is captured before erasing, so the tombstone links to
                // the terminated chain and advances `version_id`.
                let Locked {
                    version_id: tomb_version,
                    last_updated: ts,
                    prev_256: prev_hash,
                    prev_3: prev_sha3,
                    live,
                } = lock_id(&conn, &s, &base, &hist, &id)?;

                // Counted before the delete, the same fix `fhir-mssql` needed
                // live (its `ExecuteResult::total()` double-counted a nested
                // trigger delete) — untested here, but taken as the safer
                // default rather than trusting a post-delete row count this
                // port has never run either way.
                let versions_erased: i64 = count_of(
                    &conn
                        .query_row(
                            &format!(
                                "SELECT COUNT(*) FROM {hist} WHERE \"id\" = :1 AND \"op\" <> 'P'"
                            ),
                            &[&id],
                        )
                        .map_err(db_err)?,
                    "erased version count",
                )?;
                let existed = live.is_some() || versions_erased > 0;
                if !existed {
                    return Ok(crate::PurgeReport {
                        versions_erased: 0,
                        existed: false,
                    });
                }

                // The `M3.17` append-only trigger's escape hatch (`M14.29`):
                // `CLIENT_INFO` is connection-scoped, not transaction-scoped,
                // so on a *pooled* connection it MUST be cleared again before
                // this connection can be trusted for another caller's
                // ordinary `DELETE` — set immediately before the delete it
                // authorises, cleared in every exit path, never assumed to
                // reset itself.
                conn.execute(
                    "BEGIN DBMS_APPLICATION_INFO.SET_CLIENT_INFO(:1); END;",
                    &[&"fhir_oracle_erasure=on"],
                )
                .map_err(db_err)?;

                // M3.18a: earlier tombstones stay.
                conn.execute(
                    &format!("DELETE FROM {hist} WHERE \"id\" = :1 AND \"op\" <> 'P'"),
                    &[&id],
                )
                .map_err(db_err)?;

                conn.execute(
                    "BEGIN DBMS_APPLICATION_INFO.SET_CLIENT_INFO(:1); END;",
                    &[&Option::<&str>::None],
                )
                .map_err(db_err)?;

                // M3.18: whatever was read above, no current row outlives an
                // erasure.
                conn.execute(&format!("DELETE FROM {s}.{base} WHERE \"id\" = :1"), &[&id])
                    .map_err(db_err)?;

                let pre =
                    crate::chain::preimage(&id, tomb_version, &ts, "P", None, (&audit).into());
                let (row_hash, row_sha3) =
                    crate::chain::link(prev_hash.as_deref(), prev_sha3.as_deref(), &pre);
                let row_mac = keys
                    .signing()
                    .map(|k| crate::chain::mac(k, prev_hash.as_deref(), &pre));

                let cols = [
                    "\"id\"",
                    "\"version_id\"",
                    "\"last_updated\"",
                    "\"op\"",
                    "\"actor\"",
                    "\"actor_source\"",
                    "\"client\"",
                    "\"request_id\"",
                    "\"reason\"",
                    "\"prev_hash\"",
                    "\"row_hash\"",
                    "\"prev_hash_sha3\"",
                    "\"row_hash_sha3\"",
                    "\"row_mac\"",
                ]
                .map(String::from)
                .to_vec();
                let vals = vec![
                    Bound::Str(Some(id.clone())),
                    Bound::I64(Some(tomb_version)),
                    Bound::Timestamp(parse_ts(&ts)),
                    Bound::Str(Some("P".to_string())),
                    Bound::Str(Some(audit.actor.clone())),
                    Bound::Str(audit.actor_source.clone()),
                    Bound::Str(audit.client.clone()),
                    Bound::Str(audit.request_id.clone()),
                    Bound::Str(audit.reason.clone()),
                    Bound::Bytes(prev_hash),
                    Bound::Bytes(Some(row_hash)),
                    Bound::Bytes(prev_sha3),
                    Bound::Bytes(Some(row_sha3)),
                    Bound::Str(row_mac),
                ];
                insert_row(&conn, &hist, &cols, &vals)?;

                Ok(crate::PurgeReport {
                    versions_erased: u64::try_from(versions_erased).map_err(|_| {
                        StoreError::Other("negative erased-version count".to_string())
                    })?,
                    existed,
                })
            })();

            match &result {
                Ok(_) => conn.commit().map_err(db_err)?,
                Err(_) => {
                    let _ = conn.rollback();
                }
            }
            // Belt and suspenders: if anything between setting the flag and
            // clearing it failed, the inline clear above was skipped.
            let _ = conn.execute(
                "BEGIN DBMS_APPLICATION_INFO.SET_CLIENT_INFO(:1); END;",
                &[&Option::<&str>::None],
            );
            result
        })
        .await
        .map_err(join_err)??;

        // M3.16c: a witness right after a sanctioned erasure. Not a full
        // checkpoint: verifying all history for one erasure is out of proportion.
        if report.existed {
            // The type and a count only: an id and a free-text reason can
            // identify a person (`A7.11`, `O10.2`).
            tracing::warn!(
                rtype = kind,
                versions = report.versions_erased,
                "erased a resource and its history (GDPR Art. 17)"
            );
            self.emit_witness("after-purge").await;
        }
        Ok(report)
    }
}

// --------------------------------------------------------- access log & search

impl OracleStore {
    /// Record one disclosure: who saw what, and what they were told (`PR12.5`).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn log_access(&self, rec: &crate::AccessRecord) -> Result<(), StoreError> {
        self.log_access_batch(std::slice::from_ref(rec)).await
    }

    /// Record several disclosures, in one transaction: a search records one for
    /// each resource it returns, and either all of them are written or none.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn log_access_batch(&self, recs: &[crate::AccessRecord]) -> Result<(), StoreError> {
        if recs.is_empty() {
            return Ok(());
        }
        let map = self.map.clone();
        let pool = self.pool.clone();
        let recs = recs.to_vec();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let s = quote_ident(&map.schema);
            for rec in &recs {
                if let Err(e) = insert_access(&conn, &s, rec) {
                    // The session is pooled: leave nothing uncommitted on it.
                    let _ = conn.rollback();
                    return Err(e);
                }
            }
            conn.commit().map_err(db_err)
        })
        .await
        .map_err(join_err)?
    }

    /// The disclosures recorded for one resource, newest first: who looked at this
    /// patient (`PR12.5`).
    ///
    /// A search is among them when the caller records one disclosure for each
    /// resource it returns, as `fhir-axum` does (`SV3.12`).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn access_log_for(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::AccessRecord>, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let rtype = rtype.to_string();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let log = qualified(&map.schema, "fhir_oracle_access_log");
            let rows = conn
                .query(
                    &format!(
                        "SELECT \"request_id\",\"actor\",\"actor_source\",\"client\",\"interaction\",\
                                \"rtype\",\"id\",\"version_id\",\"outcome\",\"result_count\",\"reason\" \
                         FROM {log} WHERE \"rtype\" = :1 AND \"id\" = :2 ORDER BY \"seq\" DESC"
                    ),
                    &[&rtype, &id],
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                let r = row.map_err(db_err)?;
                out.push(crate::AccessRecord {
                    audit: crate::Audit {
                        request_id: col_opt(&r, 0, "request_id")?,
                        actor: col(&r, 1, "actor")?,
                        actor_source: col_opt(&r, 2, "actor_source")?,
                        client: col_opt(&r, 3, "client")?,
                        reason: col_opt(&r, 10, "reason")?,
                    },
                    interaction: col(&r, 4, "interaction")?,
                    rtype: col_opt(&r, 5, "rtype")?,
                    id: col_opt(&r, 6, "id")?,
                    version_id: col_opt(&r, 7, "version_id")?,
                    outcome: col(&r, 8, "outcome")?,
                    result_count: col_opt(&r, 9, "result_count")?,
                });
            }
            Ok(out)
        })
        .await
        .map_err(join_err)?
    }

    /// Row count of the access log. Test/dev convenience.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn access_log_len(&self) -> Result<i64, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let log = qualified(&map.schema, "fhir_oracle_access_log");
            let row = conn
                .query_row(&format!("SELECT COUNT(*) FROM {log}"), &[])
                .map_err(db_err)?;
            count_of(&row, "access log count")
        })
        .await
        .map_err(join_err)?
    }
}

// --------------------------------------------------------------------- search

impl OracleStore {
    /// Just the ids.
    ///
    /// # Errors
    /// If the resource type or a search parameter is unsupported, or on a
    /// database failure.
    pub async fn search(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
    ) -> Result<Vec<String>, StoreError> {
        Ok(self
            .search_page(rtype, params, count, offset, &[], false, None)
            .await?
            .ids)
    }

    /// A page plus, optionally, the total.
    ///
    /// # Errors
    /// If the resource type or a search parameter is unsupported, or on a
    /// database failure.
    pub async fn search_full(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::oracle_search::SortKey],
        want_total: bool,
    ) -> Result<crate::SearchOutcome, StoreError> {
        self.search_page(rtype, params, count, offset, sort, want_total, None)
            .await
    }

    /// A page, with an optional keyset cursor.
    ///
    /// # Errors
    /// If the resource type or a search parameter is unsupported, or on a
    /// database failure.
    ///
    /// The cursor is accepted only with no sort, `_id` or `-_id` (`P6.3a`).
    #[allow(clippy::too_many_arguments)]
    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::oracle_search::SortKey],
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<crate::SearchOutcome, StoreError> {
        let map = self.map.clone();
        let pool = self.pool.clone();
        let rtype = rtype.to_string();
        let params = params.to_vec();
        let sort = sort.to_vec();
        let after_id = after_id.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let rm = map
                .resources
                .get(&rtype)
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            let q = crate::oracle_search::build_search_sql(
                &map,
                rm,
                &params,
                count,
                offset,
                &sort,
                after_id.as_deref(),
            )?;
            let conn = pool.get().map_err(db_err)?;
            // M14.41: `NLS_SORT` follows the client's locale and governs
            // `ORDER BY` but not `>`, so a page cursor would disagree with
            // the order it pages through. The decimal separator `TO_NUMBER`
            // reads follows the locale too (`M14.7a`).
            search_session(&conn)?;

            // R4.5a: one snapshot for the count and the page, as in `get`
            // (`M14.19`).
            snapshot(&conn, || {
                let total = if want_total {
                    let binds: Vec<crate::oracle_search::Bind> =
                        q.binds.iter().take(q.count_binds).cloned().collect();
                    let params: Vec<Bound> = binds.into_iter().map(bind_to_bound).collect();
                    let refs: Vec<&dyn ToSql> = params.iter().map(|b| b as &dyn ToSql).collect();
                    let row = conn
                        .query_row(&q.count_sql, &refs)
                        .map_err(|e| StoreError::Other(format!("count: {e}\n{}", q.count_sql)))?;
                    Some(count_of(&row, "search count")?)
                } else {
                    None
                };

                let params: Vec<Bound> = q.binds.iter().cloned().map(bind_to_bound).collect();
                let refs: Vec<&dyn ToSql> = params.iter().map(|b| b as &dyn ToSql).collect();
                let rows = conn
                    .query(&q.sql, &refs)
                    .map_err(|e| StoreError::Other(format!("search: {e}\n{}", q.sql)))?;
                let mut ids = Vec::new();
                for row in rows {
                    let row =
                        row.map_err(|e| StoreError::Other(format!("search: {e}\n{}", q.sql)))?;
                    ids.push(col(&row, 0, "id")?);
                }
                Ok(crate::SearchOutcome { ids, total })
            })
        })
        .await
        .map_err(join_err)?
    }
}

/// Session settings a search depends on.
fn search_session(conn: &Connection) -> Result<(), StoreError> {
    conn.execute(
        "ALTER SESSION SET NLS_SORT = BINARY NLS_COMP = BINARY \
         NLS_NUMERIC_CHARACTERS = '.,'",
        &[],
    )
    .map(drop)
    .map_err(db_err)
}

fn bind_to_bound(b: crate::oracle_search::Bind) -> Bound {
    match b {
        crate::oracle_search::Bind::Str(s) => Bound::Str(Some(s)),
        crate::oracle_search::Bind::Bytes(b) => Bound::Bytes(Some(b)),
        crate::oracle_search::Bind::I64(i) => Bound::I64(Some(i)),
    }
}

// ------------------------------------------------------------------- binding

/// A value ready to bind, independent of borrowed lifetimes — needed because
/// rows are built up in an owned `Vec<Bound>` before the statement that
/// consumes them exists.
///
/// **`Timestamp`/`CalDate` exist because `Str` alone was wrong, found live.**
/// Binding a `TIMESTAMP(6)`/`DATE` column from a plain `NVARCHAR2` string and
/// letting Oracle convert it implicitly failed on the very first `put()`:
/// `ORA-01843: An invalid month was specified` — Oracle's implicit
/// string-to-timestamp conversion uses the session's `NLS_TIMESTAMP_FORMAT`,
/// not ISO 8601, unlike SQL Server's `DATETIME2` (`M14.10` there). Binding
/// real `oracle::sql_type::Timestamp` values instead sidesteps session format
/// settings entirely, the same reasoning `fhir-mssql`'s typed reads rely on.
///
/// Otherwise only three variants, unlike `fhir-mssql`'s four: this store
/// never needs a typed-NULL workaround the way tiberius did (`Bound::Str`
/// bound `NULL` as `ColumnData::String(None)` regardless of the target
/// column's real type, which SQL Server rejected against non-NVARCHAR
/// columns). The `oracle` crate's `impl<T: ToSql + ToSqlNull> ToSql for
/// Option<T>` reports the correct Oracle type for `None` per `T`, so
/// `Bound::Str(None)` already binds as a typed NVARCHAR2 null and
/// `Bound::I64(None)`/`Bound::Bytes(None)` likewise.
enum Bound {
    Str(Option<String>),
    I64(Option<i64>),
    Bytes(Option<Vec<u8>>),
    Timestamp(Option<oracle::sql_type::Timestamp>),
    CalDate(Option<oracle::sql_type::Timestamp>),
}

impl ToSql for Bound {
    fn oratype(&self, conn: &Connection) -> oracle::Result<OracleType> {
        match self {
            Bound::Str(v) => v.oratype(conn),
            Bound::I64(v) => v.oratype(conn),
            Bound::Bytes(v) => v.oratype(conn),
            Bound::Timestamp(v) => v.oratype(conn),
            Bound::CalDate(v) => v.oratype(conn),
        }
    }
    fn to_sql(&self, val: &mut SqlValue) -> oracle::Result<()> {
        match self {
            Bound::Str(v) => v.to_sql(val),
            Bound::I64(v) => v.to_sql(val),
            Bound::Bytes(v) => v.to_sql(val),
            Bound::Timestamp(v) => v.to_sql(val),
            Bound::CalDate(v) => v.to_sql(val),
        }
    }
}

/// Parse this store's own `utc_micros()` output, or the shared
/// `value::datetime_sort`/`date_sort` output — both ISO 8601, differing only
/// in a trailing `Z` and whether a fractional second is present. Both are
/// handled by stripping `Z` and parsing with an optional-fraction format.
///
/// Parse an ISO-8601 dateTime (including `Z` or `±HH:MM` offsets) into an
/// Oracle `TIMESTAMP` in UTC, so offset-bearing instants are searchable
/// instead of silently binding as `NULL`.
fn parse_ts(s: &str) -> Option<oracle::sql_type::Timestamp> {
    let utc = fhir_store::search::normalize_fhir_ts(s, fhir_store::search::UtcFormat::IsoNoZ)?;
    let d: jiff::civil::DateTime = utc.parse().ok()?;
    to_ora_ts(d)
}

fn parse_date(s: &str) -> Option<oracle::sql_type::Timestamp> {
    let d: jiff::civil::Date = s.parse().ok()?;
    to_ora_ts(d.to_datetime(jiff::civil::Time::midnight()))
}

fn to_ora_ts(d: jiff::civil::DateTime) -> Option<oracle::sql_type::Timestamp> {
    // Oracle's calendar goes from 4 to 15 October 1582, and it refuses the days
    // between. They sort with the 15th (M14.45).
    let (gap, after) = (
        jiff::civil::date(1582, 10, 5).at(0, 0, 0, 0),
        jiff::civil::date(1582, 10, 15).at(0, 0, 0, 0),
    );
    let d = if (gap..after).contains(&d) { after } else { d };
    oracle::sql_type::Timestamp::new(
        i32::from(d.year()),
        u32::try_from(d.month()).ok()?,
        u32::try_from(d.day()).ok()?,
        u32::try_from(d.hour()).ok()?,
        u32::try_from(d.minute()).ok()?,
        u32::try_from(d.second()).ok()?,
        u32::try_from(d.subsec_nanosecond()).ok()?,
    )
    .ok()
}

/// `%Y-%m-%d` of an Oracle `DATE`/`TIMESTAMP` value.
fn fmt_ora_date(t: &oracle::sql_type::Timestamp) -> String {
    format!("{:04}-{:02}-{:02}", t.year(), t.month(), t.day())
}

/// `%Y-%m-%dT%H:%M:%S.ffffff` — six fixed fractional digits, matching
/// `utc_micros` byte-for-byte.
fn fmt_ora_micros(t: &oracle::sql_type::Timestamp) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}.{:06}",
        fmt_ora_date(t),
        t.hour(),
        t.minute(),
        t.second(),
        t.nanosecond() / 1_000
    )
}

/// The correctly-typed NULL for an arbitrary data column, chosen the same
/// way `col_sql` chose its physical type.
fn null_for_ty(ty: ColTy) -> Bound {
    match ty {
        ColTy::Bool => Bound::I64(None),
        ColTy::Int | ColTy::BigInt => Bound::I64(None),
        ColTy::Digest => Bound::Bytes(None),
        ColTy::Timestamptz => Bound::Timestamp(None),
        ColTy::Date => Bound::CalDate(None),
        ColTy::Numeric | ColTy::Text | ColTy::TextC | ColTy::TextIdx | ColTy::Jsonb => {
            Bound::Str(None)
        }
    }
}

/// One row of the access log, uncommitted. `s` is the quoted schema name.
fn insert_access(conn: &Connection, s: &str, rec: &crate::AccessRecord) -> Result<(), StoreError> {
    let cols = [
        "\"ts\"",
        "\"request_id\"",
        "\"actor\"",
        "\"actor_source\"",
        "\"client\"",
        "\"interaction\"",
        "\"rtype\"",
        "\"id\"",
        "\"version_id\"",
        "\"outcome\"",
        "\"result_count\"",
        "\"reason\"",
    ]
    .map(String::from)
    .to_vec();
    let vals = vec![
        Bound::Timestamp(parse_ts(&utc_micros(std::time::SystemTime::now()))),
        Bound::Str(rec.audit.request_id.clone()),
        Bound::Str(Some(rec.audit.actor.clone())),
        Bound::Str(rec.audit.actor_source.clone()),
        Bound::Str(rec.audit.client.clone()),
        Bound::Str(Some(rec.interaction.clone())),
        Bound::Str(rec.rtype.clone()),
        Bound::Str(rec.id.clone()),
        Bound::I64(rec.version_id),
        Bound::Str(Some(rec.outcome.clone())),
        Bound::I64(rec.result_count),
        Bound::Str(rec.audit.reason.clone()),
    ];
    insert_row(
        conn,
        &format!("{s}.\"fhir_oracle_access_log\""),
        &cols,
        &vals,
    )
    .map_err(|e| StoreError::Other(format!("log_access: {e}")))
}

/// One `INSERT`, one row — not batched, for the same reason `fhir-mssql`
/// does not batch: a variable-width `INSERT ... VALUES (..),(..)` needs its
/// placeholder count rebuilt per batch size, and there is no live server
/// here to develop that against.
/// `target` is the **fully schema-qualified** table — `"schema"."table"` —
/// never a bare table name. Found live: three call sites (the history-table
/// insert in `put`, `delete`, and `purge`) used to pass an *already*
/// qualified `hist` alongside a separate `schema` argument this function
/// then qualified again, producing `"R5"."R5"."patient_history"` and
/// `ORA-00926: Missing VALUES or SET keyword`. Taking one pre-qualified
/// string removes the chance of qualifying twice — every caller now builds
/// its own target the same way, rather than this function guessing which of
/// two arguments already carries the schema.
fn insert_row(
    conn: &Connection,
    target: &str,
    cols: &[String],
    vals: &[Bound],
) -> Result<(), StoreError> {
    let placeholders: Vec<String> = (1..=vals.len()).map(|i| format!(":{i}")).collect();
    let sql = format!(
        "INSERT INTO {target} ({}) VALUES ({})",
        cols.join(","),
        placeholders.join(",")
    );
    let refs: Vec<&dyn ToSql> = vals.iter().map(|b| b as &dyn ToSql).collect();
    conn.execute(&sql, &refs)
        .map_err(|e| StoreError::Other(format!("insert: {e}\n{sql}")))?;
    Ok(())
}

/// Width of `ColTy::TextIdx` (`VARCHAR2(450 CHAR)`) in `fhir-oracle-map::ddl`.
const NORM_BOUND_CHARS: usize = 450;

fn sqlval_for_col(col: &str, v: &fhir_oracle_map::shred::SqlVal) -> Bound {
    // `_norm` columns are `ColTy::TextIdx` (`VARCHAR2(450 CHAR)`): bound folded
    // text to `NORM_BOUND_CHARS` so >450-char strings do not fail with `ORA-12899`.
    if col.ends_with("_norm")
        && let fhir_oracle_map::shred::SqlVal::Text(s) = v
        && s.chars().count() > NORM_BOUND_CHARS
    {
        let truncated: String = s.chars().take(NORM_BOUND_CHARS).collect();
        return Bound::Str(Some(truncated));
    }
    sqlval(v)
}

fn sqlval(v: &fhir_oracle_map::shred::SqlVal) -> Bound {
    match v {
        fhir_oracle_map::shred::SqlVal::Bool(b) => Bound::I64(Some(i64::from(*b))),
        fhir_oracle_map::shred::SqlVal::Int(i) => Bound::I64(Some(*i)),
        fhir_oracle_map::shred::SqlVal::Num(s) => Bound::Str(Some(s.clone())),
        fhir_oracle_map::shred::SqlVal::Text(s) => Bound::Str(Some(s.clone())),
        fhir_oracle_map::shred::SqlVal::Ts(s) => Bound::Timestamp(parse_ts(s)),
        fhir_oracle_map::shred::SqlVal::Date(s) => Bound::CalDate(parse_date(s)),
        fhir_oracle_map::shred::SqlVal::Jsonb(s) => Bound::Str(Some(s.clone())),
        fhir_oracle_map::shred::SqlVal::Bytes(b) => Bound::Bytes(Some(b.clone())),
    }
}

fn fmt_ords(ords: &[i16]) -> String {
    let mut s = String::from("{");
    for (i, o) in ords.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&o.to_string());
    }
    s.push('}');
    s
}

fn parse_ords(s: &str) -> Result<Vec<i16>, StoreError> {
    let inner = s.trim_start_matches('{').trim_end_matches('}');
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split(',')
        .map(|p| {
            p.parse::<i16>()
                .map_err(|e| StoreError::Other(format!("bad ords {s:?}: {e}")))
        })
        .collect()
}

/// Rebuild a leaf value from its `(v_kind, v_text, v_num, v_bool)` columns.
///
/// `v_kind` is NOT NULL; the three value columns are NULL-able but the kind
/// says which one must be present. A kind whose column is NULL, or an unknown
/// kind, is corrupt stored data (RCA-IN-6) and fails the read. The exception
/// is a string leaf: Oracle stores `''` as NULL, so `v_text` NULL under kind
/// `s` is the empty string.
fn leaf_from_cols(
    kind: &str,
    text: Option<String>,
    num: Option<String>,
    b: Option<bool>,
) -> Result<fhir_oracle_map::value::LeafVal, StoreError> {
    use fhir_oracle_map::value::LeafVal;
    let missing = |col: &str| StoreError::Other(format!("leaf kind {kind:?} without {col}"));
    Ok(match kind {
        // RCA-IN-3: absent only (Oracle's `''` is NULL)
        "s" => LeafVal::Str(text.unwrap_or_default()),
        "n" => LeafVal::Num(num.ok_or_else(|| missing("v_num"))?),
        "b" => LeafVal::Bool(b.ok_or_else(|| missing("v_bool"))?),
        "z" => LeafVal::Null,
        other => return Err(StoreError::Other(format!("unknown leaf kind {other:?}"))),
    })
}

/// `ords` is `RAW(255)` holding the same ASCII text image every other port
/// stores (`M14.13`), not `VARCHAR2` — mirrors `fhir-mssql`'s `VARBINARY`
/// choice and its own `ords_bytes_to_str`.
fn ords_bytes_to_string(row: &Row, idx: usize) -> Result<String, StoreError> {
    let bytes: Vec<u8> = col(row, idx, "ords")?;
    String::from_utf8(bytes).map_err(|e| StoreError::Other(format!("ords not utf8: {e}")))
}

/// Read one column as text, dispatching on the map's own `ColTy` rather than
/// on whatever the driver decides to hand back — unlike `fhir-mssql`'s
/// `cell_text`, which has to reverse-engineer the type from tiberius's raw
/// `ColumnData` because `Row::get::<T,_>` panics on a mismatch. This store
/// already knows `ty` for every column from the map that generated it, so it
/// asks for exactly that Rust type — **assuming** `Row::get` returns a typed
/// `Err` rather than panicking on its own mismatch, which is unverified.
fn cell_text(row: &Row, idx: usize, ty: ColTy) -> Result<Option<String>, StoreError> {
    match ty {
        ColTy::Bool => Ok(row
            .get::<usize, Option<i64>>(idx)
            .map_err(db_err)?
            .map(|v| (v != 0).to_string())),
        ColTy::Int | ColTy::BigInt => Ok(row
            .get::<usize, Option<i64>>(idx)
            .map_err(db_err)?
            .map(|v| v.to_string())),
        ColTy::Digest => Ok(row
            .get::<usize, Option<Vec<u8>>>(idx)
            .map_err(db_err)?
            .map(|b| b.iter().map(|x| format!("{x:02x}")).collect())),
        ColTy::Date => Ok(row
            .get::<usize, Option<oracle::sql_type::Timestamp>>(idx)
            .map_err(db_err)?
            .map(|d| fmt_ora_date(&d))),
        ColTy::Timestamptz => Ok(row
            .get::<usize, Option<oracle::sql_type::Timestamp>>(idx)
            .map_err(db_err)?
            .map(|d| fmt_ora_micros(&d))),
        ColTy::Numeric | ColTy::Text | ColTy::TextC | ColTy::TextIdx | ColTy::Jsonb => {
            row.get::<usize, Option<String>>(idx).map_err(db_err)
        }
    }
}

/// The surrogate primary key for an `Ext` or `Deep` row (`M14.9`), identical
/// byte-for-byte to every other port's — pure Rust, no engine involved.
pub fn surrogate_key(parts: &[&str]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        // The length prefix frames the part. Fallback: `u64::MAX` for a length
        // with no `u64`, which no real part has, so it still never equals a
        // genuine prefix.
        h.update(u64::try_from(p.len()).unwrap_or(u64::MAX).to_le_bytes());
        h.update(p.as_bytes());
    }
    h.finalize().into()
}

fn utc_micros(t: std::time::SystemTime) -> String {
    render_utc_micros(t).unwrap_or_else(|| UTC_MICROS_FALLBACK.to_string())
}

/// Fallback for [`utc_micros`] (RCA-NONE-3): the Unix epoch, rendered.
///
/// Why it is correct: a clock before 1970 has no `Duration` since the epoch
/// and has always rendered as the epoch, so the stored text stays fixed width
/// and comparable. A date outside `i64` days cannot come from a real clock;
/// it renders the same way rather than panicking.
const UTC_MICROS_FALLBACK: &str = "1970-01-01T00:00:00.000000";

/// The fixed-width UTC rendering, or `None` when the instant is before the epoch
/// or outside the range the calendar arithmetic can express.
fn render_utc_micros(t: std::time::SystemTime) -> Option<String> {
    let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    let secs = i64::try_from(d.as_secs()).ok()?;
    let micros = d.subsec_micros();
    let days = secs.checked_div_euclid(86_400)?;
    let sod = secs.checked_rem_euclid(86_400)?;
    let (y, m, dd) = civil_from_days(days)?;
    // RCA-EXC-2: 0 <= sod < 86_400, and the divisors are nonzero constants.
    let (hh, mm, ss) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    Some(format!(
        "{y:04}-{m:02}-{dd:02}T{hh:02}:{mm:02}:{ss:02}.{micros:06}"
    ))
}

/// Howard Hinnant's `civil_from_days`: days since the Unix epoch to y/m/d, or
/// `None` when the arithmetic does not fit.
fn civil_from_days(z: i64) -> Option<(i64, u32, u32)> {
    let z = z.checked_add(719_468)?;
    let era = z.checked_div_euclid(146_097)?;
    let doe = z.checked_rem_euclid(146_097)?;
    // RCA-EXC-2: 0 <= doe < 146_097, so every term below is under 1_000_000.
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = era.checked_mul(400)?.checked_add(yoe)?;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).ok()?;
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).ok()?;
    Some((if m <= 2 { y.checked_add(1)? } else { y }, m, d))
}

fn hist_entry(r: &Row) -> Result<crate::HistEntry, StoreError> {
    let version_id: i64 = col(r, 0, "version_id")?;
    let last_updated = fmt_ora_micros(&col::<oracle::sql_type::Timestamp>(r, 1, "last_updated")?);
    let op: String = col(r, 2, "op")?;
    let raw: Option<String> = col_opt(r, 3, "resource")?;
    let resource = match raw {
        Some(t) => Some(
            serde_json::from_str(&t)
                .map_err(|e| StoreError::Other(format!("history {version_id}: {e}")))?,
        ),
        None => None,
    };
    Ok(crate::HistEntry {
        version_id,
        last_updated,
        op: op_char(&op)?,
        resource,
    })
}

/// Diff the installed map against the current one, by name, across all
/// resources. A column whose *type* changed is neither additive nor
/// destructive: it is an error, because a type change means the shred writes
/// a different value shape and rewriting stored data is a migration somebody
/// must design (`L12`). `DROP TABLE … CASCADE CONSTRAINTS` makes drop order
/// irrelevant on this engine — the clause drops referencing constraints with
/// the table, unlike SQL Server's error 3726 (`M14.36` there).
/// `M14.38` (**F-47** step 5): bring every installed `"path"` column to
/// the map's recorded `path_bound` (`U12a`). Oracle cannot `ALTER … MODIFY`
/// a `CLOB` into a `VARCHAR2`, so the conversion is add-column, copy,
/// drop, rename — each statement implicitly committing (`M14.35`: no
/// transactional DDL). It is therefore a catalog-driven state machine per
/// table: whatever prefix of the sequence already ran, a rerun reads
/// `user_tab_columns` fresh and finishes the rest — the resumability story
/// the annex stated before this code existed.
///
/// The new column is **nullable** (`M14.39`): `''` is NULL on this engine
/// and the empty attach path is a root-level extension's, so the `NOT
/// NULL` the legacy column carried is exactly what made **F-85** fail.
/// The copy pre-checks the data and refuses, naming rows, if any stored
/// path exceeds the bound; widening a bounded column is additive;
/// narrowing one refuses (`U12a`: a recorded bound never shrinks in
/// place).
fn convert_path_columns(
    conn: &oracle::Connection,
    schema: &str,
    bound: u32,
) -> Result<usize, StoreError> {
    if bound == 0 {
        return Ok(0);
    }
    let s = quote_ident(schema);
    #[derive(Default)]
    struct St {
        /// (data_type, nullable, char_length) of `"path"`, if present.
        path: Option<(String, String, u32)>,
        path_new: bool,
    }
    let mut tables: std::collections::BTreeMap<String, St> = std::collections::BTreeMap::new();
    let rows = conn
        .query(
            "SELECT table_name, column_name, data_type, nullable, char_length \
             FROM user_tab_columns WHERE column_name IN ('path', 'path_new')",
            &[],
        )
        .map_err(db_err)?;
    for row in rows {
        let row = row.map_err(db_err)?;
        let t: String = row.get(0).map_err(db_err)?;
        let c: String = row.get(1).map_err(db_err)?;
        let dt: String = row.get(2).map_err(db_err)?;
        let nn: String = row.get(3).map_err(db_err)?;
        let ch: Option<u32> = row.get(4).map_err(db_err)?;
        let e = tables.entry(t).or_default();
        if c == "path" {
            // RCA-IN-3: absent only (`char_length` is NULL for a non-character type)
            e.path = Some((dt, nn, ch.unwrap_or(0)));
        } else {
            e.path_new = true;
        }
    }
    let mut converted = 0usize;
    for (t, st) in tables {
        let tq = format!("{s}.{}", quote_ident(&t));
        match st.path {
            Some((dt, _, _)) if dt == "CLOB" => {
                // Rows longer than the bound predate it (`U12a` shreds
                // refuse anything longer) and rewriting them is a migration
                // somebody must design — refused before any DDL touches
                // this table.
                let row = conn
                    .query_row(
                        &format!(
                            "SELECT COUNT(*), NVL(MAX(LENGTH(\"path\")), 0) \
                             FROM {tq} WHERE LENGTH(\"path\") > :1"
                        ),
                        &[&i64::from(bound)],
                    )
                    .map_err(db_err)?;
                let n: i64 = row.get(0).map_err(db_err)?;
                if n > 0 {
                    let longest: i64 = row.get(1).map_err(db_err)?;
                    return Err(StoreError::Other(format!(
                        "{tq} holds {n} row(s) whose \"path\" exceeds \
                         path_bound {bound} (longest: {longest} characters); \
                         they predate the bound and need a manual migration \
                         (U12a)"
                    )));
                }
                if !st.path_new {
                    conn.execute(
                        &format!("ALTER TABLE {tq} ADD (\"path_new\" VARCHAR2({bound} CHAR))"),
                        &[],
                    )
                    .map_err(db_err)?;
                }
                // Resumable: only rows an interrupted attempt did not
                // reach. An empty path stays NULL — its stored form here
                // (`M14.39`).
                conn.execute(
                    &format!(
                        "UPDATE {tq} SET \"path_new\" = \"path\" \
                         WHERE \"path_new\" IS NULL AND \"path\" IS NOT NULL"
                    ),
                    &[],
                )
                .map_err(db_err)?;
                conn.commit().map_err(db_err)?;
                conn.execute(&format!("ALTER TABLE {tq} DROP COLUMN \"path\""), &[])
                    .map_err(db_err)?;
                conn.execute(
                    &format!("ALTER TABLE {tq} RENAME COLUMN \"path_new\" TO \"path\""),
                    &[],
                )
                .map_err(db_err)?;
                converted += 1;
            }
            Some((_, nn, ch)) => {
                if ch > bound {
                    return Err(StoreError::Other(format!(
                        "narrowing {tq}.\"path\" from VARCHAR2({ch} CHAR) to \
                         VARCHAR2({bound} CHAR) is a manual migration (U12a): \
                         a recorded bound never shrinks in place"
                    )));
                }
                if ch < bound {
                    conn.execute(
                        &format!("ALTER TABLE {tq} MODIFY (\"path\" VARCHAR2({bound} CHAR))"),
                        &[],
                    )
                    .map_err(db_err)?;
                    converted += 1;
                }
                if nn == "N" {
                    // F-85's fix for a bounded-but-NOT-NULL column: the
                    // empty path is NULL here, and NOT NULL forbids it.
                    conn.execute(&format!("ALTER TABLE {tq} MODIFY (\"path\" NULL)"), &[])
                        .map_err(db_err)?;
                    converted += 1;
                }
            }
            None if st.path_new => {
                // An interrupted run that stopped between DROP and RENAME.
                conn.execute(
                    &format!("ALTER TABLE {tq} RENAME COLUMN \"path_new\" TO \"path\""),
                    &[],
                )
                .map_err(db_err)?;
                converted += 1;
            }
            None => {}
        }
    }
    Ok(converted)
}

fn diff_maps(map: &RelMap, old_map: &RelMap) -> Result<(Vec<String>, Vec<String>), StoreError> {
    use std::collections::{HashMap, HashSet};
    let s = &map.schema;
    let esc = quote_ident(s);
    let (mut adds, mut destructive) = (Vec::new(), Vec::new());
    let mut old_tables: HashMap<&str, &fhir_oracle_map::model::Table> = HashMap::new();
    for rm in old_map.resources.values() {
        for t in &rm.tables {
            old_tables.insert(t.name.as_str(), t);
        }
    }
    let mut new_names: HashSet<&str> = HashSet::new();
    for rm in map.resources.values() {
        for t in &rm.tables {
            new_names.insert(t.name.as_str());
            let Some(old_t) = old_tables.get(t.name.as_str()) else {
                adds.push(fhir_oracle_map::ddl::create_table(s, rm, t));
                continue;
            };
            let old_cols: HashMap<&str, ColTy> =
                old_t.cols.iter().map(|c| (c.name.as_str(), c.ty)).collect();
            let new_cols: HashSet<&str> = t.cols.iter().map(|c| c.name.as_str()).collect();
            for c in &t.cols {
                match old_cols.get(c.name.as_str()) {
                    None => adds.push(format!(
                        "ALTER TABLE {esc}.{} ADD ({} {})",
                        quote_ident(&t.name),
                        quote_ident(&c.name),
                        fhir_oracle_map::ddl::col_sql(c.ty)
                    )),
                    Some(old_ty) if *old_ty != c.ty => {
                        return Err(StoreError::Other(format!(
                            "column {}.{} changed type {:?} → {:?}; manual migration required",
                            t.name, c.name, old_ty, c.ty
                        )));
                    }
                    Some(_) => {}
                }
            }
            for name in old_cols.keys() {
                if !new_cols.contains(name) {
                    destructive.push(format!(
                        "ALTER TABLE {esc}.{} DROP COLUMN {}",
                        quote_ident(&t.name),
                        quote_ident(name)
                    ));
                }
            }
        }
    }
    for name in old_tables.keys() {
        if !new_names.contains(name) {
            destructive.push(format!(
                "DROP TABLE {esc}.{} CASCADE CONSTRAINTS",
                quote_ident(name)
            ));
        }
    }
    Ok((adds, destructive))
}

/// Reconstruct one resource under an **explicitly supplied** map.
///
/// `get` resolves the map from this store's artifact, which is what every read
/// wants. The `O10.4c` re-shred cannot: it has to read rows laid out by the map
/// that is still installed (`G2.5`'s stored asset) while the store already
/// carries the new one. Factored out for that caller so the migration reads
/// through the same path the conformance suite exercises on every other read.
///
/// **This function must never end the caller's transaction** (F-93). It used
/// to finish with a hygiene `rollback()` so a pooled connection went back
/// clean — harmless under `get`, whose reads lock nothing, but fatal in the
/// re-shred verify: that call sits inside the per-resource write transaction,
/// so the rollback silently discarded the delete and both re-inserts after
/// the verify had already read them, the following `commit()` committed
/// nothing, and the old row's data "reappeared" for the leftover check to
/// find. Every hosted run of the re-shred tests failed that way from the day
/// they landed. Callers that want a clean connection roll back themselves.
fn recon_with_map(
    conn: &Connection,
    s: &str,
    rm: &fhir_oracle_map::model::ResourceMap,
    id: &str,
) -> Result<Option<serde_json::Value>, StoreError> {
    Ok(read_some(conn, s, rm, &[id])?
        .remove(id)
        .map(|got| got.resource))
}

/// The current resources of one type among `ids`, at most [`READ_AT_ONCE`] of
/// them, by id; an id with none is left out. The caller's transaction must give all
/// these reads one snapshot (R4.5).
fn read_some(
    conn: &Connection,
    s: &str,
    rm: &fhir_oracle_map::model::ResourceMap,
    ids: &[&str],
) -> Result<GotById, StoreError> {
    use fhir_oracle_map::model::TableKind;
    use fhir_oracle_map::reconstruct::{InRow, ReconIn};

    let base = quote_ident(&rm.base_table().name);
    let (marks, params) = in_list(ids);
    let rows = conn
        .query(
            &format!(
                "SELECT \"id\",\"version_id\",\"last_updated\" FROM {s}.{base} \
                 WHERE \"id\" IN ({marks})"
            ),
            &params,
        )
        .map_err(db_err)?;
    let mut versions: Vec<(String, i64, String)> = Vec::new();
    for row in rows {
        let row = row.map_err(db_err)?;
        let at: oracle::sql_type::Timestamp = col(&row, 2, "last_updated")?;
        versions.push((
            col(&row, 0, "id")?,
            col(&row, 1, "version_id")?,
            fmt_ora_micros(&at),
        ));
    }
    if versions.is_empty() {
        return Ok(GotById::new());
    }
    let ids: Vec<&str> = versions.iter().map(|(id, ..)| id.as_str()).collect();
    let (marks, params) = in_list(&ids);
    let mut inputs: ReconInputs = ids
        .iter()
        .map(|id| {
            let empty = ReconIn {
                tables: vec![Vec::new(); rm.tables.len()],
                ..Default::default()
            };
            ((*id).to_string(), empty)
        })
        .collect();

    // In every statement below the last column says whose row it is.
    for (ti, t) in rm.tables.iter().enumerate() {
        let table = quote_ident(&t.name);
        match t.kind {
            TableKind::Base | TableKind::Elem => {
                let names: Vec<(String, ColTy)> =
                    t.cols.iter().map(|c| (c.name.clone(), c.ty)).collect();
                let key = if t.kind == TableKind::Base {
                    "id"
                } else {
                    "rid"
                };
                let mut sel: Vec<String> = Vec::new();
                if t.kind == TableKind::Elem {
                    sel.push("\"ords\"".to_string());
                }
                sel.extend(names.iter().map(|(n, _)| quote_ident(n)));
                let owner = sel.len();
                sel.push(format!("\"{key}\""));
                let rows = conn
                    .query(
                        &format!(
                            "SELECT {} FROM {s}.{table} WHERE \"{key}\" IN ({marks})",
                            sel.join(", ")
                        ),
                        &params,
                    )
                    .map_err(db_err)?;
                for row in rows {
                    let row = row.map_err(db_err)?;
                    let mut ords = Vec::new();
                    let mut off = 0usize;
                    if t.kind == TableKind::Elem {
                        ords = parse_ords(&ords_bytes_to_string(&row, 0)?)?;
                        off = 1;
                    }
                    let mut cols = std::collections::HashMap::new();
                    for (i, (n, ty)) in names.iter().enumerate() {
                        if let Some(v) = cell_text(&row, i + off, *ty)? {
                            cols.insert(n.clone(), v);
                        }
                    }
                    input_of(&mut inputs, &row, owner)?.tables[ti].push(InRow { ords, cols });
                }
            }
            TableKind::Ext => {
                let rows = conn
                    .query(
                        &format!(
                            "SELECT \"path\",\"ords\",\"modifier\",\"ext_ord\",\"url\",\"leaf\",\
                                    \"v_kind\",\"v_text\",\"v_num\",\"v_bool\",\"rid\" FROM {s}.{table} WHERE \"rid\" IN ({marks})"
                        ),
                        &params,
                    )
                    .map_err(db_err)?;
                for row in rows {
                    let row = row.map_err(db_err)?;
                    // RCA-IN-3: absent only. A root-level attach path is `""`, which
                    // Oracle stores as NULL (`M14.39`), so NULL is the empty path.
                    let path: String = col_opt(&row, 0, "path")?.unwrap_or_default();
                    let ords = parse_ords(&ords_bytes_to_string(&row, 1)?)?;
                    let modifier = flag(col(&row, 2, "modifier")?, "modifier")?;
                    let ext_ord = i16::try_from(col::<i64>(&row, 3, "ext_ord")?)
                        .map_err(|_| StoreError::Other("ext_ord out of range".to_string()))?;
                    let url: Option<String> = col_opt(&row, 4, "url")?;
                    let leaf: String = col(&row, 5, "leaf")?;
                    let kind: String = col(&row, 6, "v_kind")?;
                    let text: Option<String> = col_opt(&row, 7, "v_text")?;
                    let num: Option<String> = col_opt(&row, 8, "v_num")?;
                    let b: Option<bool> = col_opt::<i64>(&row, 9, "v_bool")?
                        .map(|v| flag(v, "v_bool"))
                        .transpose()?;
                    let val = leaf_from_cols(&kind, text, num, b)?;
                    input_of(&mut inputs, &row, 10)?
                        .ext
                        .push(fhir_oracle_map::shred::ExtRow {
                            path,
                            ords,
                            modifier,
                            ext_ord,
                            url,
                            leaf,
                            val,
                        });
                }
            }
            TableKind::Deep => {
                let rows = conn
                    .query(
                        &format!(
                            "SELECT \"path\",\"ords\",\"leaf\",\"v_kind\",\"v_text\",\"v_num\",\"v_bool\",\"rid\" \
                             FROM {s}.{table} WHERE \"rid\" IN ({marks})"
                        ),
                        &params,
                    )
                    .map_err(db_err)?;
                for row in rows {
                    let row = row.map_err(db_err)?;
                    // RCA-IN-3: absent only. A root-level attach path is `""`, which
                    // Oracle stores as NULL (`M14.39`), so NULL is the empty path.
                    let path: String = col_opt(&row, 0, "path")?.unwrap_or_default();
                    let ords = parse_ords(&ords_bytes_to_string(&row, 1)?)?;
                    let leaf: String = col(&row, 2, "leaf")?;
                    let kind: String = col(&row, 3, "v_kind")?;
                    let text: Option<String> = col_opt(&row, 4, "v_text")?;
                    let num: Option<String> = col_opt(&row, 5, "v_num")?;
                    let b: Option<bool> = col_opt::<i64>(&row, 6, "v_bool")?
                        .map(|v| flag(v, "v_bool"))
                        .transpose()?;
                    let val = leaf_from_cols(&kind, text, num, b)?;
                    input_of(&mut inputs, &row, 7)?
                        .deep
                        .push(fhir_oracle_map::shred::DeepRow {
                            path,
                            ords,
                            leaf,
                            val,
                        });
                }
            }
            TableKind::Contained => {
                let rows = conn
                    .query(
                        &format!("SELECT \"ord\",\"resource\",\"rid\" FROM {s}.{table} WHERE \"rid\" IN ({marks})"),
                        &params,
                    )
                    .map_err(db_err)?;
                for row in rows {
                    let row = row.map_err(db_err)?;
                    let ord: i16 = i16::try_from(col::<i64>(&row, 0, "ord")?)
                        .map_err(|_| StoreError::Other("contained ord out of range".to_string()))?;
                    let raw: String = col(&row, 1, "resource")?;
                    let v: serde_json::Value = serde_json::from_str(&raw)
                        .map_err(|e| StoreError::Other(format!("contained: {e}")))?;
                    input_of(&mut inputs, &row, 2)?.contained.push((ord, v));
                }
            }
            TableKind::History => {}
        }
    }

    let mut out = GotById::with_capacity(versions.len());
    for (id, version_id, last_updated) in versions {
        let input = inputs.remove(&id).ok_or_else(unread_owner)?;
        let resource = fhir_oracle_map::reconstruct::reconstruct(rm, &input, Some(&id))?;
        let got = crate::Got {
            resource,
            version_id,
            last_updated,
        };
        out.insert(id, got);
    }
    Ok(out)
}

/// Write one shredded resource's rows: the base row, the element tables, and
/// the ext / deep / contained spill.
///
/// Factored out of `put_in_tx` for the `O10.4c` re-shred, which must write
/// through a map that is **not** this store's — the resource is reconstructed
/// under the installed old map and written under the new one. Sharing the code
/// means the migration writes rows the same way every ordinary write does.
#[allow(clippy::too_many_arguments)]
fn write_shredded(
    conn: &Connection,
    s: &str,
    base: &str,
    rm: &fhir_oracle_map::model::ResourceMap,
    id: &str,
    version_id: i64,
    ts: &str,
    out: &fhir_oracle_map::shred::ShredOut,
) -> Result<(), StoreError> {
    // Base row first: every child has a foreign key to it.
    let mut cols = vec![
        "\"id\"".to_string(),
        "\"version_id\"".to_string(),
        "\"last_updated\"".to_string(),
    ];
    let mut vals: Vec<Bound> = vec![
        Bound::Str(Some(id.to_string())),
        Bound::I64(Some(version_id)),
        Bound::Timestamp(parse_ts(ts)),
    ];
    for r in out.rows.iter().filter(|r| r.table == 0) {
        for (name, v) in &r.cols {
            cols.push(quote_ident(name));
            vals.push(sqlval_for_col(name, v));
        }
    }
    insert_row(conn, &format!("{s}.{base}"), &cols, &vals)?;

    // Element tables, one insert per row — see `insert_row`'s note.
    let mut by_table: std::collections::BTreeMap<u32, Vec<&fhir_oracle_map::shred::Row>> =
        std::collections::BTreeMap::new();
    for r in out.rows.iter().filter(|r| r.table != 0) {
        by_table.entry(r.table).or_default().push(r);
    }
    for (ti, rows) in by_table {
        let t = &rm.tables[fhir_oracle_map::model::index(ti)];
        let mut names: Vec<String> = Vec::new();
        for r in &rows {
            for (n, _) in &r.cols {
                if !names.contains(n) {
                    names.push(n.clone());
                }
            }
        }
        let types: Vec<ColTy> = names
            .iter()
            .map(|n| {
                t.cols
                    .iter()
                    .find(|c| &c.name == n)
                    .map_or(ColTy::Text, |c| c.ty)
            })
            .collect();
        let mut cols = vec!["\"rid\"".to_string(), "\"ords\"".to_string()];
        cols.extend(names.iter().map(|n| quote_ident(n)));
        for r in &rows {
            let mut vals: Vec<Bound> = vec![
                Bound::Str(Some(id.to_string())),
                Bound::Bytes(Some(fmt_ords(&r.ords).into_bytes())),
            ];
            for (n, ty) in names.iter().zip(&types) {
                vals.push(
                    r.cols
                        .iter()
                        .find(|(c, _)| c == n)
                        .map_or_else(|| null_for_ty(*ty), |(_, v)| sqlval_for_col(n, v)),
                );
            }
            insert_row(conn, &format!("{s}.{}", quote_ident(&t.name)), &cols, &vals)?;
        }
    }

    // Extensions and spill carry the surrogate primary key (M14.9): their
    // natural keys hold a CLOB, which this engine can neither index nor
    // `=`-compare at all.
    if let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::Ext) {
        for e in &out.ext {
            let (kind, text, num, b) = e.val.cols();
            let ords = fmt_ords(&e.ords);
            let ext_ord = e.ext_ord.to_string();
            let modifier = u8::from(e.modifier).to_string();
            let key = surrogate_key(&[id, &e.path, &ords, &modifier, &ext_ord, &e.leaf]);
            let mut cols = [
                "\"key_hash\"",
                "\"rid\"",
                "\"path\"",
                "\"ords\"",
                "\"modifier\"",
                "\"ext_ord\"",
                "\"url\"",
                "\"leaf\"",
                "\"v_kind\"",
                "\"v_text\"",
                "\"v_num\"",
                "\"v_bool\"",
            ]
            .map(String::from)
            .to_vec();
            let mut vals = vec![
                Bound::Bytes(Some(key.to_vec())),
                Bound::Str(Some(id.to_string())),
                Bound::Str(Some(e.path.clone())),
                Bound::Bytes(Some(ords.into_bytes())),
                Bound::I64(Some(i64::from(e.modifier))),
                Bound::I64(Some(i64::from(e.ext_ord))),
                Bound::Str(e.url.clone()),
                Bound::Str(Some(e.leaf.clone())),
                Bound::Str(Some(kind.to_string())),
                Bound::Str(text.map(str::to_string)),
                Bound::Str(num.map(str::to_string)),
                Bound::I64(b.map(i64::from)),
            ];
            for a in &t.adjunct_cols {
                let src = match a.source.as_str() {
                    "url" => e.url.as_deref(),
                    "v_text" => text,
                    "leaf" => Some(e.leaf.as_str()),
                    _ => None,
                };
                if let Some(idx) = &a.bounded {
                    cols.push(quote_ident(idx));
                    vals.push(Bound::Str(
                        src.map(|v| fhir_oracle_map::fold::bounded(v, NORM_BOUND_CHARS)),
                    ));
                }
                if let Some(dig) = &a.digest {
                    cols.push(quote_ident(dig));
                    vals.push(Bound::Bytes(
                        src.map(|v| fhir_oracle_map::fold::digest(v).to_vec()),
                    ));
                }
            }
            insert_row(conn, &format!("{s}.{}", quote_ident(&t.name)), &cols, &vals)?;
        }
    }

    if let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::Deep) {
        for d in &out.deep {
            let (kind, text, num, b) = d.val.cols();
            let ords = fmt_ords(&d.ords);
            let key = surrogate_key(&[id, &d.path, &ords, &d.leaf]);
            let mut cols = [
                "\"key_hash\"",
                "\"rid\"",
                "\"path\"",
                "\"ords\"",
                "\"leaf\"",
                "\"v_kind\"",
                "\"v_text\"",
                "\"v_num\"",
                "\"v_bool\"",
            ]
            .map(String::from)
            .to_vec();
            let mut vals = vec![
                Bound::Bytes(Some(key.to_vec())),
                Bound::Str(Some(id.to_string())),
                Bound::Str(Some(d.path.clone())),
                Bound::Bytes(Some(ords.into_bytes())),
                Bound::Str(Some(d.leaf.clone())),
                Bound::Str(Some(kind.to_string())),
                Bound::Str(text.map(str::to_string)),
                Bound::Str(num.map(str::to_string)),
                Bound::I64(b.map(i64::from)),
            ];
            for a in &t.adjunct_cols {
                let src = match a.source.as_str() {
                    "v_text" => text,
                    "leaf" => Some(d.leaf.as_str()),
                    _ => None,
                };
                if let Some(idx) = &a.bounded {
                    cols.push(quote_ident(idx));
                    vals.push(Bound::Str(
                        src.map(|v| fhir_oracle_map::fold::bounded(v, NORM_BOUND_CHARS)),
                    ));
                }
                if let Some(dig) = &a.digest {
                    cols.push(quote_ident(dig));
                    vals.push(Bound::Bytes(
                        src.map(|v| fhir_oracle_map::fold::digest(v).to_vec()),
                    ));
                }
            }
            insert_row(conn, &format!("{s}.{}", quote_ident(&t.name)), &cols, &vals)?;
        }
    }

    if let Some((_, t)) = rm.find_table(fhir_oracle_map::model::TableKind::Contained) {
        for (ord, v) in &out.contained {
            let cols = ["\"rid\"", "\"ord\"", "\"resource\""]
                .map(String::from)
                .to_vec();
            let vals = vec![
                Bound::Str(Some(id.to_string())),
                Bound::I64(Some(i64::from(*ord))),
                Bound::Str(Some(v.to_string())),
            ];
            insert_row(conn, &format!("{s}.{}", quote_ident(&t.name)), &cols, &vals)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod utc_micros_tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_epoch_renders_as_itself() {
        assert_eq!(utc_micros(UNIX_EPOCH), "1970-01-01T00:00:00.000000");
    }

    #[test]
    fn a_leap_day_renders_with_fixed_width_micros() {
        let t = UNIX_EPOCH + Duration::new(951_868_799, 123_456_000);
        assert_eq!(utc_micros(t), "2000-02-29T23:59:59.123456");
    }

    #[test]
    fn a_clock_before_the_epoch_renders_as_the_declared_fallback() {
        let t = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(utc_micros(t), UTC_MICROS_FALLBACK);
        assert_eq!(UTC_MICROS_FALLBACK, "1970-01-01T00:00:00.000000");
    }

    #[test]
    fn civil_from_days_is_exact_and_refuses_what_does_not_fit() {
        assert_eq!(civil_from_days(0), Some((1970, 1, 1)));
        assert_eq!(civil_from_days(-1), Some((1969, 12, 31)));
        assert_eq!(civil_from_days(i64::MAX), None);
    }
}

#[cfg(test)]
mod stored_column_tests {
    use super::*;

    /// A code this port never writes is damage, not a guess at the state.
    #[test]
    fn a_state_is_read_only_from_a_known_history_code() {
        use crate::ResourceStatus::{Active, Deleted};
        for (op, want) in [
            ('C', Active(3)),
            ('U', Active(3)),
            ('D', Deleted(3)),
            ('P', Deleted(3)),
        ] {
            assert_eq!(status_after(op, 3).expect("known"), want, "{op}");
        }
        for op in ['?', 'c', 'X'] {
            let err = status_after(op, 3).expect_err("unknown").to_string();
            assert!(err.contains("bad history op"), "{err}");
        }
    }

    #[test]
    fn a_number_or_bool_leaf_without_its_column_is_corrupt_not_empty() {
        assert!(leaf_from_cols("n", Some("1".into()), None, None).is_err());
        assert!(leaf_from_cols("b", None, None, None).is_err());
    }

    #[test]
    fn a_string_leaf_with_null_text_is_the_empty_string() {
        use fhir_oracle_map::value::LeafVal;
        // Oracle stores '' as NULL.
        assert_eq!(
            leaf_from_cols("s", None, None, None).unwrap(),
            LeafVal::Str(String::new())
        );
    }

    #[test]
    fn an_unknown_leaf_kind_is_rejected() {
        assert!(leaf_from_cols("q", None, None, None).is_err());
    }

    #[test]
    fn a_well_formed_leaf_round_trips() {
        use fhir_oracle_map::value::LeafVal;
        assert_eq!(
            leaf_from_cols("n", None, Some("1.50".into()), None).unwrap(),
            LeafVal::Num("1.50".into())
        );
        assert_eq!(
            leaf_from_cols("b", None, None, Some(false)).unwrap(),
            LeafVal::Bool(false)
        );
        assert_eq!(
            leaf_from_cols("z", None, None, None).unwrap(),
            LeafVal::Null
        );
    }

    #[test]
    fn a_bool_column_must_be_zero_or_one() {
        assert!(!flag(0, "x").unwrap());
        assert!(flag(1, "x").unwrap());
        assert!(flag(2, "x").is_err());
    }

    #[test]
    fn an_empty_history_starts_at_version_one_and_other_errors_propagate() {
        let none = oracle::Error::new(oracle::ErrorKind::NoDataFound, "no data found");
        assert_eq!(chain_tip(Err(none)).unwrap(), (1, None, None, None));
        let other = oracle::Error::new(oracle::ErrorKind::InternalError, "boom");
        assert!(chain_tip(Err(other)).is_err());
    }

    #[test]
    fn an_op_code_must_be_exactly_one_character() {
        assert_eq!(op_char("U").unwrap(), 'U');
        assert!(op_char("").is_err());
        assert!(op_char("UP").is_err());
    }
}

#[cfg(test)]
mod failed_read_tests {
    use super::*;

    #[test]
    fn found_treats_only_no_data_as_absence_and_propagates_faults() {
        let no_data = oracle::Error::new(oracle::ErrorKind::NoDataFound, "no data found");
        assert!(found(Err(no_data)).unwrap().is_none());

        let no_meta = oracle::Error::new(oracle::ErrorKind::NoDataFound, "no data found");
        assert!(found_meta(Err(no_meta)).unwrap().is_none());

        let lock_fault = oracle::Error::new(oracle::ErrorKind::InternalError, "lock failed");
        assert!(found(Err(lock_fault)).is_err());

        let meta_fault = oracle::Error::new(oracle::ErrorKind::InternalError, "meta read failed");
        assert!(found_meta(Err(meta_fault)).is_err());
    }

    #[test]
    fn chunked_meta_reassembles_and_propagates_base_or_chunk_errors() {
        assert_eq!(
            read_meta_chunked_with("k", |_| Ok(None), |_| unreachable!()).unwrap(),
            None
        );
        assert_eq!(
            read_meta_chunked_with("k", |_| Ok(Some("plain".into())), |_| unreachable!()).unwrap(),
            Some("plain".into())
        );

        let two_chunks = read_meta_chunked_with(
            "map_asset",
            |k| {
                assert_eq!(k, "map_asset");
                Ok(Some("chunks:2".into()))
            },
            |ck| match ck {
                "map_asset.0" => Ok(Some("alpha-".into())),
                "map_asset.1" => Ok(Some("beta".into())),
                other => panic!("unexpected chunk key {other}"),
            },
        )
        .unwrap();
        assert_eq!(two_chunks, Some("alpha-beta".into()));

        // Base read error propagates rather than looking like "absent".
        let base_err = read_meta_chunked_with(
            "map_asset",
            |_| Err(StoreError::Other("ORA-00904 invalid identifier".into())),
            |_| unreachable!(),
        );
        assert!(base_err.is_err());

        // Chunk read error on the second chunk propagates.
        let chunk_err = read_meta_chunked_with(
            "map_asset",
            |_| Ok(Some("chunks:2".into())),
            |ck| match ck {
                "map_asset.0" => Ok(Some("alpha-".into())),
                "map_asset.1" => Err(StoreError::Other("ORA-03114 disconnected".into())),
                other => panic!("unexpected chunk key {other}"),
            },
        );
        assert!(chunk_err.is_err());

        // Missing chunk or malformed count is an error, not truncated metadata.
        let missing =
            read_meta_chunked_with("map_asset", |_| Ok(Some("chunks:1".into())), |_| Ok(None));
        assert!(missing.is_err());

        let bad_count = read_meta_chunked_with(
            "map_asset",
            |_| Ok(Some("chunks:nope".into())),
            |_| unreachable!(),
        );
        assert!(bad_count.is_err());
    }

    #[test]
    fn drop_schema_propagates_catalog_listing_failures_and_drops_fks_before_tables() {
        let mut executed = Vec::new();
        let fk_err = drop_schema_with(
            "\"R5\"",
            || Err(StoreError::Other("fk catalog query failed".into())),
            || Ok(vec!["patient".into()]),
            |sql| executed.push(sql.to_string()),
        );
        assert!(fk_err.is_err());
        assert!(
            executed.is_empty(),
            "fk listing error must prevent table drops: {executed:?}"
        );

        let mut executed = Vec::new();
        let table_err = drop_schema_with(
            "\"R5\"",
            || Ok(vec![("fk_obs".into(), "observation_ext".into())]),
            || Err(StoreError::Other("table catalog query failed".into())),
            |sql| executed.push(sql.to_string()),
        );
        assert!(table_err.is_err());
        assert_eq!(executed.len(), 1);

        let mut executed = Vec::new();
        drop_schema_with(
            "\"R5\"",
            || Ok(vec![("fk_1".into(), "child".into())]),
            || Ok(vec!["base".into()]),
            |sql| executed.push(sql.to_string()),
        )
        .unwrap();
        assert_eq!(
            executed,
            vec![
                "ALTER TABLE \"R5\".\"child\" DROP CONSTRAINT \"fk_1\"",
                "DROP TABLE \"R5\".\"base\" CASCADE CONSTRAINTS",
            ]
        );
    }

    #[test]
    fn prepare_put_accepts_255_bytes_and_refuses_256_before_pool_get() {
        let mut map = RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|k, _| k == "QuestionnaireResponse");
        map.schema = "R5".to_string();
        let make_qr = |leaf_siblings: usize| {
            let mut item = if leaf_siblings == 0 {
                serde_json::json!({"linkId": "leaf"})
            } else {
                let children: Vec<_> = (1..=leaf_siblings)
                    .map(|n| serde_json::json!({"linkId": format!("c{n}")}))
                    .collect();
                serde_json::json!({"linkId": "parent", "item": children})
            };
            let outer = if leaf_siblings == 0 { 85 } else { 84 };
            for lvl in (1..outer).rev() {
                item = serde_json::json!({"linkId": format!("l{lvl}"), "item": [item]});
            }
            serde_json::json!({
                "resourceType": "QuestionnaireResponse",
                "id": "q",
                "status": "completed",
                "questionnaire": "http://example.test/q",
                "item": [item]
            })
        };
        prepare_put(&map, &make_qr(0)).expect("255 bytes must pass pre-SQL check");
        prepare_put(&map, &make_qr(9)).expect("255-byte leaf -9 must pass pre-SQL check");
        let err = match prepare_put(&map, &make_qr(10)) {
            Ok(_) => panic!("256-byte ordinal path must fail before pool.get()"),
            Err(e) => e,
        };
        match err {
            StoreError::Shred(e) => {
                let msg = e.to_string();
                assert!(msg.contains("QuestionnaireResponse"), "{msg}");
                assert!(msg.contains("256 bytes"), "{msg}");
                assert!(msg.contains("M3.4a"), "{msg}");
            }
            other => panic!("expected StoreError::Shred, got {other:?}"),
        }
    }
}

// ------------------------------------------- transactions, status, type history

/// The most entries one history page holds (`P6.3`).
const MAX_HISTORY_PAGE: i64 = 1000;

/// A `_since` instant in the form versions carry their time in. A fraction finer
/// than a microsecond rounds up, so that nothing from before it is included.
///
/// An instant without an offset is refused: whose noon it means is a guess
/// (`P6.2h`).
fn since_cutoff(v: &str) -> Result<String, StoreError> {
    fhir_store::search::history_since(v, fhir_store::search::UtcFormat::IsoNoZ).ok_or_else(|| {
        StoreError::Unsupported(
            "history since must be an RFC 3339 instant with an offset".to_string(),
        )
    })
}

use fhir_store::search::history_shares as shares;

impl OracleStore {
    /// Run several writes as one transaction, without saying who is responsible.
    ///
    /// # Errors
    /// As [`Self::transact_audited`].
    pub async fn transact(&self, ops: &[crate::TxOp]) -> Result<Vec<crate::TxOutcome>, StoreError> {
        self.transact_audited(ops, &crate::Audit::unattributed())
            .await
    }

    /// Run several writes as one transaction: all of them happen, or none does.
    /// The outcomes are in the order of `ops`, and every version names the same
    /// `audit`.
    ///
    /// Every id is locked before the first write, in one order for all callers, so
    /// that two transactions over the same ids do not wait for each other.
    ///
    /// # Errors
    /// As [`Self::put_audited`] and [`Self::delete_audited`], for the first
    /// write that fails.
    pub async fn transact_audited(
        &self,
        ops: &[crate::TxOp],
        audit: &crate::Audit,
    ) -> Result<Vec<crate::TxOutcome>, StoreError> {
        let ops: Vec<OwnedOp> = ops
            .iter()
            .map(|op| match op {
                crate::TxOp::Put { resource, expected } => {
                    OwnedOp::Put(resource.clone(), *expected)
                }
                crate::TxOp::Delete { rtype, id } => OwnedOp::Delete(rtype.clone(), id.clone()),
            })
            .collect();
        let map = self.map.clone();
        let pool = self.pool.clone();
        let keys = self.keys.clone();
        let audit = audit.clone();
        tokio::task::spawn_blocking(move || transact(&map, &pool, &keys, &ops, &audit))
            .await
            .map_err(join_err)?
    }

    /// Whether a resource is live, deleted or unknown, and at which version.
    ///
    /// Read from the newest history row, so it is one statement and sees one
    /// moment. Deleted is not unknown: a caller that once held the record is owed
    /// the difference (`410` and `404` over HTTP).
    ///
    /// # Errors
    /// If the resource type is unknown, or on a database failure.
    pub async fn status(&self, rtype: &str, id: &str) -> Result<crate::ResourceStatus, StoreError> {
        let (s, hist) = self.hist_target(rtype)?;
        let pool = self.pool.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            let newest = found(conn.query_row(
                &format!(
                    "SELECT \"version_id\", \"op\" FROM {s}.{hist} WHERE \"id\" = :1 \
                     ORDER BY \"version_id\" DESC FETCH FIRST 1 ROWS ONLY"
                ),
                &[&id],
            ))?;
            let Some(row) = newest else {
                return Ok(crate::ResourceStatus::Unknown);
            };
            let version = col(&row, 0, "version_id")?;
            status_after(op_char(&col::<String>(&row, 1, "op")?)?, version)
        })
        .await
        .map_err(join_err)?
    }

    /// The newest versions of one type, or of every type (`rtype` `None`), newest
    /// first: the store half of FHIR's type and system `_history`.
    ///
    /// Returns at most `count` `(rtype, id, entry)` rows, 1 to 1000 (`P6.3`), all
    /// from one snapshot. `since` keeps versions written at or after that instant,
    /// which must have an offset. There is no cursor.
    ///
    /// # Errors
    /// If the type is unknown, the count or the instant is refused, a stored
    /// resource fails to parse, or on a database failure.
    pub async fn history_page(
        &self,
        rtype: Option<&str>,
        count: i64,
        since: Option<&str>,
    ) -> Result<Vec<(String, String, crate::HistEntry)>, StoreError> {
        let targets: Vec<(String, String)> = match rtype {
            Some(t) => vec![(t.to_string(), self.hist_target(t)?.1)],
            None => {
                let types = self.map.resources.keys();
                types
                    .map(|t| Ok((t.clone(), self.hist_target(t)?.1)))
                    .collect::<Result<_, StoreError>>()?
            }
        };
        if !(1..=MAX_HISTORY_PAGE).contains(&count) {
            return Err(StoreError::Unsupported(format!(
                "history count must be between 1 and {MAX_HISTORY_PAGE}"
            )));
        }
        let since = since.map(since_cutoff).transpose()?;
        let s = quote_ident(&self.map.schema);
        let pool = self.pool.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.get().map_err(db_err)?;
            snapshot(&conn, || {
                history_rows(&conn, &s, &targets, count, since.as_deref())
            })
        })
        .await
        .map_err(join_err)?
    }
}

/// A [`crate::TxOp`] that can move to the blocking thread.
enum OwnedOp {
    Put(serde_json::Value, Option<i64>),
    Delete(String, String),
}

fn transact(
    map: &RelMap,
    pool: &OraclePool,
    keys: &crate::chain::KeyRing,
    ops: &[OwnedOp],
    audit: &crate::Audit,
) -> Result<Vec<crate::TxOutcome>, StoreError> {
    enum Write<'a> {
        Put(Box<PreparedPut<'a>>, Option<i64>),
        Delete(String, String, &'a str),
    }
    let mut writes = Vec::with_capacity(ops.len());
    let mut ids = std::collections::BTreeSet::new();
    for op in ops {
        let (write, base, hist, id) = match op {
            OwnedOp::Put(resource, expected) => {
                let write = prepare_put(map, resource)?;
                let names = (write.base.clone(), write.hist.clone(), write.id.clone());
                (
                    Write::Put(Box::new(write), *expected),
                    names.0,
                    names.1,
                    names.2,
                )
            }
            OwnedOp::Delete(rtype, id) => {
                let rm = map
                    .resources
                    .get(rtype)
                    .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
                let base = quote_ident(&rm.base_table().name);
                let hist = rm
                    .find_table(fhir_oracle_map::model::TableKind::History)
                    .map(|(_, t)| qualified(&map.schema, &t.name))
                    .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
                let write = Write::Delete(base.clone(), hist.clone(), id);
                (write, base, hist, id.clone())
            }
        };
        ids.insert((base, hist, id));
        writes.push(write);
    }
    let s = quote_ident(&map.schema);
    let conn = pool.get().map_err(db_err)?;
    let done = (|| {
        for (base, hist, id) in &ids {
            take_turn(&conn, map, &format!("{base}/{id}"))?;
            lock_id(&conn, &s, base, hist, id)?;
        }
        let mut outcomes = Vec::with_capacity(writes.len());
        for write in &writes {
            outcomes.push(match write {
                Write::Put(write, expected) => {
                    crate::TxOutcome::Put(put_in_tx(&conn, keys, &s, write, *expected, audit)?)
                }
                Write::Delete(base, hist, id) => {
                    let gone = delete_in_tx(&conn, keys, &s, base, hist, id, None, audit)?;
                    crate::TxOutcome::Delete(gone.is_some())
                }
            });
        }
        Ok(outcomes)
    })();
    let Err(e) = done else {
        conn.commit().map_err(db_err)?;
        return done;
    };
    let _ = conn.rollback();
    // A single write of a new id takes no turn, so this may still have met one on
    // the primary key: a conflict, if the caller named a version (M14.42).
    if e.to_string().contains("ORA-00001") {
        for write in &writes {
            let Write::Put(write, Some(expected)) = write else {
                continue;
            };
            let winner = lock_id(&conn, &s, &write.base, &write.hist, &write.id);
            let _ = conn.rollback();
            let winner = winner?;
            check_expected(winner.live, winner.version_id - 1, Some(*expected))?;
        }
    }
    Err(e)
}

/// The rows of a history page, inside the caller's snapshot.
fn history_rows(
    conn: &Connection,
    s: &str,
    targets: &[(String, String)],
    count: i64,
    since: Option<&str>,
) -> Result<Vec<(String, String, crate::HistEntry)>, StoreError> {
    let filter = since.map_or("", |_| "WHERE \"last_updated\" >= :1");
    let page = |hist: &str, bodies: &str, limit: i64| {
        format!(
            "SELECT \"version_id\", \"last_updated\"{bodies} FROM {s}.{hist} {filter} \
             ORDER BY \"last_updated\" DESC, \"version_id\" DESC, \"id\" DESC \
             FETCH FIRST {limit} ROWS ONLY"
        )
    };
    let since = since.map(|v| Bound::Timestamp(parse_ts(v)));
    let binds: Vec<&dyn ToSql> = since.iter().map(|b| b as &dyn ToSql).collect();
    // With several tables, their indexes say first how many versions each has on
    // the page: the bodies of the others need not be read.
    let mut wanted = vec![count; targets.len()];
    if targets.len() > 1 {
        let mut newest = Vec::new();
        for (table, (_, hist)) in targets.iter().enumerate() {
            for row in conn.query(&page(hist, "", count), &binds).map_err(db_err)? {
                let row = row.map_err(db_err)?;
                let at: oracle::sql_type::Timestamp = col(&row, 1, "last_updated")?;
                newest.push((fmt_ora_micros(&at), col(&row, 0, "version_id")?, table));
            }
        }
        wanted = shares(newest, targets.len(), count);
    }
    let mut out = Vec::new();
    for ((rtype, hist), limit) in targets.iter().zip(wanted) {
        if limit == 0 {
            continue;
        }
        let sql = page(hist, ", \"op\", \"resource\", \"id\"", limit);
        for row in conn.query(&sql, &binds).map_err(db_err)? {
            let row = row.map_err(db_err)?;
            let id: String = col(&row, 4, "id")?;
            let entry =
                hist_entry(&row).map_err(|e| StoreError::Other(format!("{rtype}/{id}: {e}")))?;
            out.push((rtype.clone(), id, entry));
        }
    }
    out.sort_by(|a, b| {
        (&b.2.last_updated, b.2.version_id).cmp(&(&a.2.last_updated, a.2.version_id))
    });
    Ok(out)
}

// ------------------------------------------------------- conditional writes

impl OracleStore {
    /// Create only if nothing matches the criteria (`If-None-Exist`), without
    /// saying who is responsible.
    ///
    /// # Errors
    /// As [`Self::conditional_create_audited`].
    pub async fn conditional_create(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &serde_json::Value,
    ) -> Result<crate::CondCreate, StoreError> {
        self.conditional_create_audited(rtype, criteria, resource, &crate::Audit::unattributed())
            .await
    }

    /// Create only if nothing matches the criteria (`If-None-Exist`).
    ///
    /// Of several callers with the same criteria, one creates and the others
    /// find what it created (`H5.4b`). A live resource is never replaced: when
    /// nothing matches but the body's id is taken, the answer is
    /// [`StoreError::Conflict`] with `expected: 0` (`H5.4e`).
    ///
    /// # Errors
    /// If the criteria are empty or unsupported (`H5.4d`), as
    /// [`Self::put_audited`] when nothing matches, or on a database failure.
    pub async fn conditional_create_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &serde_json::Value,
        audit: &crate::Audit,
    ) -> Result<crate::CondCreate, StoreError> {
        require_criteria(criteria)?;
        let mut ids = self.search(rtype, criteria, 2, 0).await?;
        if ids.is_empty() {
            require_same_type(rtype, resource)?;
            let none = Arc::new(Criteria::new(&self.map, rtype, criteria, Vec::new())?);
            match self
                .put_if(resource, Some(0), Some(none.clone()), audit)
                .await
            {
                Ok(put) => return Ok(crate::CondCreate::Created(put)),
                Err(e) => ids = none.instead(e)?,
            }
        }
        Ok(match ids.pop() {
            Some(id) if ids.is_empty() => crate::CondCreate::Existing(id),
            _ => crate::CondCreate::Multiple,
        })
    }

    /// Delete the one resource that matches the criteria, without saying who is
    /// responsible.
    ///
    /// # Errors
    /// As [`Self::conditional_delete_audited`].
    pub async fn conditional_delete(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
    ) -> Result<crate::CondDelete, StoreError> {
        self.conditional_delete_audited(rtype, criteria, &crate::Audit::unattributed())
            .await
    }

    /// Delete the one resource that matches the criteria. With several matches
    /// nothing is deleted, nor is a resource that stopped matching before it was
    /// locked (`H5.4b`).
    ///
    /// # Errors
    /// If the criteria are empty or unsupported (`H5.4d`), or on a database
    /// failure.
    pub async fn conditional_delete_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        audit: &crate::Audit,
    ) -> Result<crate::CondDelete, StoreError> {
        require_criteria(criteria)?;
        let mut ids = self.search(rtype, criteria, 2, 0).await?;
        loop {
            let id = match ids.as_slice() {
                [] => return Ok(crate::CondDelete::NoMatch),
                [id] => id.clone(),
                _ => return Ok(crate::CondDelete::Multiple),
            };
            let one = Arc::new(Criteria::new(&self.map, rtype, criteria, ids)?);
            ids = match self
                .delete_if(rtype, &id, None, Some(one.clone()), audit)
                .await
            {
                Ok(_) => return Ok(crate::CondDelete::Deleted),
                Err(e) => one.instead(e)?,
            };
        }
    }
}

#[cfg(test)]
mod since_tests {
    use super::{is_away, read_again, shares, since_cutoff};

    #[test]
    fn only_a_server_that_is_away_is_worth_asking_again() {
        for code in [24457, 24459, 1033, 3113, 12541, 12547] {
            assert!(is_away(Some(code), None), "{code}");
        }
        // A wrong password, a missing table, a full table space or an invalid pool.
        for code in [1017, 942, 1653, 24416] {
            assert!(!is_away(Some(code), None), "{code}");
        }
        assert!(is_away(None, Some(1080)));
        assert!(!is_away(None, None));
    }

    #[test]
    fn only_errors_that_others_caused_are_read_again() {
        for passing in [
            "ORA-08177: can't serialize",
            "ORA-00604: …\nORA-08176: consistent",
        ] {
            assert!(read_again(passing), "{passing}");
        }
        for lasting in [
            "ORA-00942: table or view",
            "ORA-01555: snapshot too old",
            "",
        ] {
            assert!(!read_again(lasting), "{lasting}");
        }
    }

    #[test]
    fn a_since_instant_becomes_the_stored_form() {
        for (since, want) in [
            ("2026-12-25T07:00:00Z", "2026-12-25T07:00:00.000000"),
            ("2026-12-25T07:00:00.5+02:00", "2026-12-25T05:00:00.500000"),
            (
                "2026-12-25t00:30:00.123456-01:00",
                "2026-12-25T01:30:00.123456",
            ),
            // Rounded up: a version from before the instant must not appear.
            ("2026-12-31T23:59:59.9999991Z", "2027-01-01T00:00:00.000000"),
            ("2026-12-25T07:00:00.1234560Z", "2026-12-25T07:00:00.123456"),
        ] {
            assert_eq!(since_cutoff(since).expect(since), want);
        }
        for bad in [
            "",
            "2026",
            "2026-12-25",
            "2026-12-25T07:00Z",
            "2026-12-25T07:00:00",
            "2026-12-25 07:00:00.000000",
            "2026-02-30T07:00:00Z",
            "9999-12-31T23:59:59.9999999Z",
            "yesterday at ten o'clock",
        ] {
            assert!(since_cutoff(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_newest_versions_decide_what_each_table_adds() {
        let at = |t: &str, version, table| (t.to_string(), version, table);
        let newest = vec![at("1", 1, 0), at("3", 1, 0), at("2", 2, 1), at("2", 1, 2)];
        assert_eq!(shares(newest.clone(), 3, 1), [1, 0, 0]);
        assert_eq!(shares(newest.clone(), 3, 2), [1, 1, 0]);
        assert_eq!(shares(newest, 3, 9), [2, 1, 1]);
        assert_eq!(shares(Vec::new(), 2, 5), [0, 0]);
    }
}
