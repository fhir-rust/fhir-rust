//! The SQL Server store.
//!
//! # Driver
//!
//! Built on [`mssql_driver`] (crate `mssql`), a fork of `tiberius` maintained
//! by this project's owner specifically to pick up TLS fixes tiberius 0.12.3
//! — its last release — never did (closes **F-67**, 2026-08-29). The public
//! API is unchanged from `tiberius`'s, so everything below that describes
//! driver behaviour describes both.
//!
//! # What is implemented, and what is not
//!
//! Implemented and verified against a live `azure-sql-edge` container:
//! `connect`, `init`, `upgrade`, `backfill_norm`, `search_ready`, `put`, `get`,
//! `get_all`, `refs_of`, `access_log_for`, `transact_audited`, `history_page`, `delete`, `history`, `vread`, `verify_audit`, `chain_witness`,
//! `resign_history`, `purge`, `log_access`, `search`/`search_full`/`search_page`
//! (query construction lives in [`crate::mssql_search`]), plus the test/dev
//! utilities `with_chain_keys`, `log_access_batch`, `table_count`,
//! `trigger_count`, `exec_raw`.
//!
//! **Not implemented:** `export`. A method absent here is a method this store does not have — there is no
//! stub that panics or returns `Unsupported` standing in for it, because a
//! stub is exactly the kind of thing that gets mistaken for coverage
//! (`C0.9`, and see `tasks.md` **F-27**).
//!
//! # Differences from the MySQL/MariaDB stores this was built alongside
//!
//! - **No connection pool or typed transaction API in the driver.** `mssql`
//!   has neither; [`crate::pool`] supplies a pool, and transactions here are
//!   plain `BEGIN TRANSACTION` / `COMMIT TRANSACTION` / `ROLLBACK TRANSACTION`
//!   statements rather than a typed `Transaction` handle.
//! - **Writers on one resource id are serialised by `sp_getapplock`**
//!   (`H5.4`, `H5.4b`, `M14.26`), which also covers an id with no current row,
//!   so a chain tip read and the row based on it cannot interleave with another
//!   writer's commit. `WITH (UPDLOCK, ROWLOCK)` on the current row additionally
//!   excludes a re-shred.
//! - **`Ext`/`Deep` carry a hash surrogate key** (`M14.12`), for the same
//!   reason as MySQL: their natural key includes `NVARCHAR(MAX)`, which
//!   cannot be part of an index key on this engine.
//! - **Adjunct columns** (`U1`–`U10`) carry the indexes that the
//!   `NVARCHAR(MAX)` source columns cannot (`M14.16`).

use std::sync::Arc;

use fhir_mssql_map::fold::{FOLD_VERSION, fold, stale_fold_marker};
use fhir_mssql_map::model::{ColTy, RelMap};
use mssql_driver::{ColumnData, FromSql, Row};

use crate::StoreError;
use crate::mssql_search::{fit_key, folded_key};
use crate::pool::{self, Pool};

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
            .any(|alternative| fhir_mssql_map::fold::fold(alternative).is_empty())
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
    query: crate::mssql_search::CompiledQuery,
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
        let query = crate::mssql_search::build_search_sql(map, rm, criteria, 2, 0, &[], None)?;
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

fn db_err(e: mssql_driver::error::Error) -> StoreError {
    match e {
        // The connection is gone: the same request can succeed later.
        mssql_driver::error::Error::Io { .. } => StoreError::Pool(e.to_string()),
        _ => StoreError::Db(e.to_string()),
    }
}

/// Column `idx` decoded as `T`. A column that does not decode, or is NULL, is
/// corrupt stored data (RCA-IN-6) and fails the read, never a default. Use
/// [`col_opt`] only where the schema permits NULL.
fn col<'a, T: FromSql<'a>>(row: &'a Row, idx: usize, name: &str) -> Result<T, StoreError> {
    col_opt(row, idx, name)?
        .ok_or_else(|| StoreError::Other(format!("column {name} ({idx}) is NULL")))
}

/// Column `idx` decoded as `Option<T>`: `None` is SQL NULL, which is a value
/// only for NULL-able columns. A column that does not decode is an error.
fn col_opt<'a, T: FromSql<'a>>(
    row: &'a Row,
    idx: usize,
    name: &str,
) -> Result<Option<T>, StoreError> {
    row.try_get::<T, _>(idx)
        .map_err(|e| StoreError::Other(format!("column {name} ({idx}): {e}")))
}

/// A `COUNT(*)` / `EXISTS` scalar. The query always yields a row, so a
/// missing row or NULL means the engine returned nothing, which is not zero
/// (RCA-IN-6).
fn count_of(row: Option<Row>, what: &str) -> Result<i32, StoreError> {
    let r = row.ok_or_else(|| StoreError::Other(format!("{what}: no row returned")))?;
    col(&r, 0, what)
}

/// [`count_of`] as a `usize`; a negative count is corrupt, not zero.
fn count_usize(row: Option<Row>, what: &str) -> Result<usize, StoreError> {
    let n = count_of(row, what)?;
    usize::try_from(n).map_err(|_| StoreError::Other(format!("{what}: negative count {n}")))
}

/// The version after the chain tip's `version_id`. A history table with no
/// row for the id is legitimately empty (version 1); a tip row whose
/// `version_id` is unreadable is an error, and so is overflow.
fn next_version(tip: Option<i64>) -> Result<i64, StoreError> {
    match tip {
        None => Ok(1), // RCA-IN-3: absent only
        Some(v) => v
            .checked_add(1)
            .ok_or_else(|| StoreError::Other(format!("version_id {v} cannot be incremented"))),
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

fn pool_err(e: bb8::RunError<mssql_driver::error::Error>) -> StoreError {
    StoreError::Pool(e.to_string())
}

/// `[schema].[table]`, both bracket-quoted.
///
/// `[` and `]` rather than `"`, because unlike PostgreSQL/MySQL-ANSI-mode a
/// double quote is a string delimiter here unless the session sets
/// `QUOTED_IDENTIFIER ON` — which this driver does not promise, so brackets
/// are the identifier quote that needs no session state to be correct.
fn quote_ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

/// The stored map asset is gzip and the meta table's `[value]` is text, so it
/// travels as hex — the same encoding every other port uses, so an asset can
/// be lifted from one port's meta table into another's.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The table name in a `CREATE TABLE [schema].[name] (…` statement, so
/// [`MsSqlStore::upgrade_in_tx`] can skip a schema-wide table that already
/// exists rather than fail (T-SQL's `CREATE TABLE` has no `IF NOT EXISTS`,
/// `M14.17`).
///
/// `None` means the statement was not that shape, and the caller then applies
/// it rather than skipping — a redundant statement fails loudly, a wrongly
/// skipped one loses a table silently.
fn table_name_of(stmt: &str) -> Option<String> {
    let rest = stmt.strip_prefix("CREATE TABLE [")?;
    let (_, rest) = rest.split_once("].[")?;
    rest.split_once(']').map(|(name, _)| name.to_string())
}

/// The index name in a `CREATE INDEX [name] ON …` statement, for the same
/// reason as [`table_name_of`] — T-SQL has no `IF NOT EXISTS` for `CREATE
/// INDEX` either.
fn index_name_of(stmt: &str) -> Option<String> {
    let rest = stmt.strip_prefix("CREATE INDEX [")?;
    rest.split_once(']').map(|(name, _)| name.to_string())
}

fn index_target_of(stmt: &str) -> Option<(String, String, Vec<String>)> {
    let rest = stmt.strip_prefix("CREATE INDEX [")?;
    let (name, rest) = rest.split_once("] ON [")?;
    let (_, rest) = rest.split_once("].[")?;
    let (table, rest) = rest.split_once("] (")?;
    let cols_part = rest.strip_suffix(')')?;
    let cols = cols_part
        .split(',')
        .filter_map(|c| {
            let trimmed = c.trim();
            trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        })
        .map(str::to_string)
        .collect();
    Some((name.to_string(), table.to_string(), cols))
}

/// The column name in an `ALTER TABLE … ADD [name] …` statement (no `COLUMN`
/// keyword — `M14.32`).
fn added_column_name(stmt: &str) -> Option<String> {
    let rest = stmt.split_once(" ADD [")?.1;
    rest.split_once(']').map(|(name, _)| name.to_string())
}

/// Apply a batch of DDL statements with `simple_query`, naming which one
/// failed. Used only inside [`MsSqlStore::upgrade_in_tx`], where the whole
/// batch runs in one transaction the caller rolls back on `Err` — unlike
/// MySQL, a failure here does not leave a partially-applied schema behind.
async fn apply_stmts(conn: &mut pool::Connection, stmts: &[String]) -> Result<(), StoreError> {
    for stmt in stmts {
        conn.simple_query(stmt.as_str()).await.map_err(|e| {
            StoreError::Other(format!(
                "upgrade: {e} (transaction rolled back; schema unchanged)\nstatement was:\n{stmt}"
            ))
        })?;
    }
    Ok(())
}

/// The table and column of an `ALTER TABLE [s].[t] DROP COLUMN [name]`.
fn dropped_column_of(stmt: &str) -> Option<(&str, &str)> {
    let (head, col) = stmt.split_once("] DROP COLUMN [")?;
    Some((head.rsplit_once(".[")?.1, col.strip_suffix(']')?))
}

/// Drop the indexes that use a column about to be dropped: SQL Server refuses
/// `DROP COLUMN` while one does (error 5074). Run before the additive
/// statements, so that an index the new map redefines can take the name.
async fn drop_dependent_indexes(
    conn: &mut pool::Connection,
    schema: &str,
    destructive: &[String],
) -> Result<(), StoreError> {
    for (table, column) in destructive.iter().filter_map(|s| dropped_column_of(s)) {
        let rows = conn
            .query(
                "SELECT DISTINCT i.name FROM sys.indexes i \
                 JOIN sys.index_columns ic \
                   ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 JOIN sys.columns c \
                   ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 JOIN sys.tables t ON t.object_id = i.object_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id \
                 WHERE s.name = @P1 AND t.name = @P2 AND c.name = @P3 \
                   AND i.is_primary_key = 0 AND i.is_unique_constraint = 0",
                &[&schema, &table, &column],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let drops = rows
            .iter()
            .map(|r| {
                Ok(format!(
                    "DROP INDEX {} ON {}",
                    quote_ident(col::<&str>(r, 0, "index name")?),
                    qualified(schema, table)
                ))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        apply_stmts(conn, &drops).await?;
    }
    Ok(())
}

/// Meta key: the `FOLD_VERSION` the stored folded values were written under
/// (`L12a`).
const FOLD_VERSION_KEY: &str = "fold_version";

/// Meta key: present while an upgrade has recorded its map but not finished
/// filling the folded columns (`L13`).
const BACKFILL_PENDING_KEY: &str = "backfill_pending";

/// Record these meta values in one statement, so all of them are stored or none.
async fn write_meta(
    conn: &mut pool::Connection,
    meta: &str,
    values: &[(&str, &str)],
) -> Result<(), StoreError> {
    let mut rows = Vec::with_capacity(values.len());
    let mut params: Vec<&dyn mssql_driver::ToSql> = Vec::new();
    for (k, v) in values {
        params.push(k);
        let key = params.len();
        params.push(v);
        rows.push(format!("(@P{key}, @P{})", params.len()));
    }
    conn.execute(
        format!(
            "MERGE {meta} AS tgt USING (VALUES {}) AS src(k, v) ON tgt.[key] = src.k \
             WHEN MATCHED THEN UPDATE SET [value] = src.v \
             WHEN NOT MATCHED THEN INSERT ([key], [value]) VALUES (src.k, src.v);",
            rows.join(", ")
        ),
        &params,
    )
    .await
    .map_err(db_err)?;
    Ok(())
}

async fn read_meta(
    conn: &mut pool::Connection,
    meta: &str,
    key: &str,
) -> Result<Option<String>, StoreError> {
    let row = conn
        .query(
            format!("SELECT [value] FROM {meta} WHERE [key] = @P1"),
            &[&key],
        )
        .await
        .map_err(db_err)?
        .into_row()
        .await
        .map_err(db_err)?;
    row.map(|r| Ok(col::<&str>(&r, 0, "value")?.to_string()))
        .transpose()
}

/// Hold the writer lock for one resource id until the transaction ends
/// (`H5.4`, `H5.4b`, `M14.26`).
///
/// A lock on the current row cannot do this alone: an id with no current row
/// has nothing to lock, so a create could commit in the middle of a delete or
/// an erasure. The name is a digest because it is limited to 255 characters,
/// and because lock names are visible to other sessions.
async fn lock_id(
    conn: &mut pool::Connection,
    s: &str,
    base: &str,
    id: &str,
) -> Result<(), StoreError> {
    let name = format!(
        "fhir:{}",
        hex_encode(&fhir_mssql_map::fold::digest(&format!("{s}.{base}/{id}")))
    );
    take_lock(conn, &name).await
}

/// Hold the named lock until the transaction ends.
async fn take_lock(conn: &mut pool::Connection, name: &str) -> Result<(), StoreError> {
    let row = conn
        .query(
            "DECLARE @r INT; \
             EXEC @r = sp_getapplock @Resource = @P1, @LockMode = N'Exclusive', \
                  @LockOwner = N'Transaction', @LockTimeout = -1; \
             SELECT @r",
            &[&name],
        )
        .await
        .map_err(db_err)?
        .into_row()
        .await
        .map_err(db_err)?
        .ok_or_else(|| StoreError::Other("sp_getapplock returned no row".into()))?;
    let granted: i32 = col(&row, 0, "sp_getapplock result")?;
    if granted < 0 {
        return Err(StoreError::Other(format!(
            "the writer lock was not granted (sp_getapplock: {granted})"
        )));
    }
    Ok(())
}

/// Begin the transaction of a write. One that depends on a search first waits
/// for others with the same criteria, then for the id: that order keeps two
/// sessions from waiting for each other. The search reads a snapshot, taken once
/// the locks are held, so it holds no lock a writer could be waiting for.
async fn begin_write(
    conn: &mut pool::Connection,
    s: &str,
    base: &str,
    id: &str,
    criteria: Option<&Criteria>,
) -> Result<(), StoreError> {
    let Some(criteria) = criteria else {
        return conn
            .simple_query("BEGIN TRANSACTION")
            .await
            .map(drop)
            .map_err(db_err);
    };
    conn.simple_query("SET TRANSACTION ISOLATION LEVEL SNAPSHOT; BEGIN TRANSACTION")
        .await
        .map_err(db_err)?;
    let settled = async {
        let digest = hex_encode(&fhir_mssql_map::fold::digest(&criteria.lock));
        take_lock(conn, &format!("fhir:{digest}")).await?;
        lock_id(conn, s, base, id).await?;
        let binds = criteria.query.binds.iter();
        let binds: Vec<Bound> = binds.map(MsSqlStore::search_bound).collect();
        let params: Vec<&dyn mssql_driver::ToSql> = binds
            .iter()
            .map(|b| b as &dyn mssql_driver::ToSql)
            .collect();
        let rows = conn
            .query(&criteria.query.sql, &params)
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let found = rows
            .iter()
            .map(|r| col::<&str>(r, 0, "id").map(str::to_string))
            .collect::<Result<_, _>>()?;
        criteria.settle(found)
    }
    .await;
    if settled.is_err() {
        let _ = conn.simple_query("ROLLBACK TRANSACTION").await;
    }
    // The level belongs to the session, which is pooled. The write itself runs
    // under the same one as any other write.
    let reset = conn
        .simple_query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .await
        .map(drop);
    settled?;
    if let Err(e) = reset {
        let _ = conn.simple_query("ROLLBACK TRANSACTION").await;
        return Err(db_err(e));
    }
    Ok(())
}

/// Begin a transaction whose reads all see the same moment (`R4.5`). End it with
/// [`end_snapshot`], whatever the reads answer.
async fn begin_snapshot(conn: &mut pool::Connection) -> Result<(), StoreError> {
    conn.simple_query("SET TRANSACTION ISOLATION LEVEL SNAPSHOT; BEGIN TRANSACTION")
        .await
        .map(drop)
        .map_err(db_err)
}

/// Roll back what is still open, and put back the isolation level. That belongs to
/// the session, which is pooled: the next borrower must inherit neither.
async fn end_snapshot(conn: &mut pool::Connection) {
    let _ = conn
        .simple_query(
            "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; \
             SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
        )
        .await;
}

/// End the transaction: commit what succeeded, roll back what failed.
async fn finish<T>(
    conn: &mut pool::Connection,
    done: Result<T, StoreError>,
) -> Result<T, StoreError> {
    if done.is_ok() {
        conn.simple_query("COMMIT TRANSACTION")
            .await
            .map_err(db_err)?;
    } else {
        // On a broken connection this fails too, and the first error is the one
        // worth returning.
        let _ = conn.simple_query("ROLLBACK TRANSACTION").await;
    }
    done
}

/// A write that is ready but for its version.
struct PreparedPut<'a> {
    rm: &'a fhir_mssql_map::model::ResourceMap,
    out: fhir_mssql_map::shred::ShredOut,
    id: String,
    canon: String,
    base: String,
    hist: String,
}

/// [`lock_id`], then the current row's version and the chain tip. The row lock is
/// for a re-shred, which locks rows (`O10.4d`).
async fn lock_versions(
    conn: &mut pool::Connection,
    s: &str,
    base: &str,
    hist: &str,
    id: &str,
) -> Result<Locked, StoreError> {
    lock_id(conn, s, base, id).await?;
    let row = conn
        .query(
            format!("SELECT [version_id] FROM {s}.{base} WITH (UPDLOCK, ROWLOCK) WHERE [id] = @P1"),
            &[&id],
        )
        .await
        .map_err(db_err)?
        .into_row()
        .await
        .map_err(db_err)?;
    let live = row.map(|r| col(&r, 0, "version_id")).transpose()?;
    let tip = conn
        .query(
            format!(
                "SELECT TOP (1) [version_id], [row_hash], [row_hash_sha3], [last_updated] \
                 FROM {s}.{hist} WHERE [id] = @P1 ORDER BY [version_id] DESC"
            ),
            &[&id],
        )
        .await
        .map_err(db_err)?
        .into_row()
        .await
        .map_err(db_err)?;
    let now = utc_micros(std::time::SystemTime::now());
    Ok(match tip {
        Some(r) => {
            let previous = fmt_micros(&col::<jiff::civil::DateTime>(&r, 3, "last_updated")?);
            Locked {
                version_id: next_version(Some(col(&r, 0, "version_id")?))?,
                last_updated: not_before(now, Some(&previous)),
                prev_256: col_opt::<&[u8]>(&r, 1, "row_hash")?.map(<[u8]>::to_vec),
                prev_3: col_opt::<&[u8]>(&r, 2, "row_hash_sha3")?.map(<[u8]>::to_vec),
                live,
            }
        }
        None => Locked {
            version_id: next_version(None)?,
            last_updated: now,
            prev_256: None,
            prev_3: None,
            live,
        },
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

/// A pool bound to one relational map.
#[derive(Debug)]
pub struct MsSqlStore {
    pool: Pool,
    map: Arc<RelMap>,
    keys: crate::chain::KeyRing,
}

/// M14.43: SQL Server compares strings as if padded with spaces, keys
/// included, so an id ending in one would name another resource. It is not a
/// FHIR® id and is never stored.
fn names_nothing(id: &str) -> bool {
    id.ends_with(' ')
}

/// The refusal for a write naming such an id. It does not repeat the id.
fn unusable_id() -> StoreError {
    StoreError::Unsupported("a resource id may not end in a space".into())
}

impl MsSqlStore {
    /// Connect using an ADO connection string, e.g.
    /// `server=tcp:127.0.0.1,1433;user=sa;password=…;TrustServerCertificate=true`.
    ///
    /// The schema (FHIR version) named by the map is *not* selected as the
    /// default database context: every statement qualifies its tables, so a
    /// mistyped qualification fails loudly instead of silently hitting
    /// whatever schema happened to be current.
    ///
    /// # Errors
    /// If the DSN is malformed or the server cannot be reached.
    pub async fn connect(dsn: &str, map: Arc<RelMap>) -> Result<Self, StoreError> {
        Self::connect_with_max(dsn, map, pool::DEFAULT_MAX_CONNECTIONS).await
    }

    /// [`connect`](Self::connect), with the most connections the pool opens.
    /// Every operation completes with one.
    ///
    /// # Errors
    /// As [`connect`](Self::connect).
    pub async fn connect_with_max(
        dsn: &str,
        map: Arc<RelMap>,
        max_connections: std::num::NonZeroU32,
    ) -> Result<Self, StoreError> {
        let pool = pool::connect_pool(dsn, max_connections).await?;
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.simple_query("SELECT 1")
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// Apply the generated DDL for this store's map, idempotently.
    ///
    /// The install is not one transaction: each statement commits on its own,
    /// so a failed install can leave a partial schema behind. The error reports
    /// how far it got.
    ///
    /// `checksum` is recorded so a later run can tell "already installed this
    /// exact map" from "installed a different one".
    ///
    /// A second call with the same `checksum` does nothing and returns `0`, and
    /// a schema installed from a different one is refused (`G2.5`). So is one
    /// that is not [`search_ready`](Self::search_ready): run
    /// [`upgrade`](Self::upgrade).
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let meta = qualified(&self.map.schema, "fhir_mssql_meta");

        // `ddl::ddl` already opens with `IF SCHEMA_ID(..) IS NULL CREATE
        // SCHEMA` and an unconditional `CREATE TABLE fhir_mssql_meta` — this
        // function's first version pre-created both by hand and collided with
        // the DDL's own creation on statement 2. A schema that is already
        // installed was answered above (G2.5), so what runs here is a fresh
        // install, or the rest of one that failed part-way.
        let statements = fhir_mssql_map::ddl::ddl(&self.map);
        let mut applied = 0usize;
        for stmt in &statements {
            conn.simple_query(stmt.as_str()).await.map_err(|e| {
                StoreError::Other(format!(
                    "init: statement {} of {} failed: {e}\n{stmt}",
                    applied + 1,
                    statements.len()
                ))
            })?;
            applied += 1;
        }

        // The map asset itself, gzipped and hex-coded, is what makes `upgrade`
        // possible: an upgrade diffs the installed map against the current
        // one, and a checksum alone says only *that* something changed, never
        // *what* — mirrors `fhir-mysql`/`fhir-sqlite` exactly, except the
        // checksum's own key stays `checksum` (this port's established name,
        // predating this change) rather than their `map_checksum`.
        let asset_hex = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        write_meta(
            &mut conn,
            &meta,
            &[
                ("checksum", checksum),
                ("fhir_version", self.map.fhir_version.as_str()),
                ("map_asset", asset_hex.as_str()),
                (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
            ],
        )
        .await?;

        Ok(applied)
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
        let schema = &self.map.schema;
        if self.installed_checksum().await?.is_none() {
            return Err(StoreError::Other(format!(
                "schema {schema} is not installed; run `init`"
            )));
        }
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let meta = qualified(schema, "fhir_mssql_meta");
        if self.stale_marker(&mut conn, &meta).await?.is_some() {
            return Err(StoreError::Other(format!(
                "schema {schema}: the folded search columns were written by an earlier \
                 release and would miss names (L13); run `upgrade`"
            )));
        }
        if read_meta(&mut conn, &meta, BACKFILL_PENDING_KEY)
            .await?
            .is_some()
        {
            return Err(StoreError::Other(format!(
                "schema {schema}: an upgrade stopped before the folded search columns were \
                 filled, so searches would miss resources (L13); run `upgrade` to finish it"
            )));
        }
        Ok(())
    }

    /// What the stored folded values that need refolding contain, or `None`
    /// when they are current. No recorded version means version 1 (`L12a`).
    async fn stale_marker(
        &self,
        conn: &mut pool::Connection,
        meta: &str,
    ) -> Result<Option<&'static str>, StoreError> {
        let schema = &self.map.schema;
        let version = match read_meta(conn, meta, FOLD_VERSION_KEY).await? {
            None => 1,
            Some(v) => v.parse().map_err(|_| {
                StoreError::Other(format!("schema {schema}: fold_version is not a number"))
            })?,
        };
        stale_fold_marker(version).map_err(|e| {
            StoreError::Other(format!("schema {schema}: {e}; use a release that knows it"))
        })
    }

    /// The checksum recorded by the last successful `init`, if any.
    ///
    /// # Errors
    /// On a connection or query failure. A missing meta table is **not** an
    /// error — it means this schema has never been installed — and is folded
    /// into `Ok(None)`.
    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let meta = qualified(&self.map.schema, "fhir_mssql_meta");
        // Ask whether the table is there, rather than reading any failure of
        // the query below as "it is not".
        let present = conn
            .query("SELECT OBJECT_ID(@P1, N'U')", &[&meta.as_str()])
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?
            .ok_or_else(|| StoreError::Other("OBJECT_ID returned no row".into()))?;
        if col_opt::<i32>(&present, 0, "object_id")?.is_none() {
            return Ok(None);
        }
        read_meta(&mut conn, &meta, "checksum").await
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let meta = qualified(&self.map.schema, "fhir_mssql_meta");
        let hex = read_meta(&mut conn, &meta, "map_asset").await?;
        hex.map(|hex| stored_map(&hex)).transpose()
    }

    /// Drop every object in this store's schema. Test/dev convenience, not
    /// part of any FHIR operation.
    ///
    /// # Errors
    /// On a connection failure.
    pub async fn drop_schema(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.simple_query(format!(
            "DECLARE @sql NVARCHAR(MAX) = N'';
             SELECT @sql = @sql + N'ALTER TABLE {s}.[' + OBJECT_NAME(parent_object_id) \
                 + N'] DROP CONSTRAINT [' + name + N'];'
               FROM sys.foreign_keys WHERE schema_id = SCHEMA_ID('{schema}');
             EXEC sp_executesql @sql;
             SET @sql = N'';
             SELECT @sql = @sql + N'DROP TABLE {s}.[' + name + N'];'
               FROM sys.tables WHERE schema_id = SCHEMA_ID('{schema}');
             EXEC sp_executesql @sql;
             IF SCHEMA_ID('{schema}') IS NOT NULL EXEC('DROP SCHEMA {s}');",
            s = quote_ident(&self.map.schema),
            schema = self.map.schema.replace('\'', "''"),
        ))
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Upgrade an installed schema to this store's map: additive changes (new
    /// tables, columns, indexes) apply automatically; destructive ones
    /// require `allow_destructive`. Column type changes always refuse
    /// (`O10.4a`, `L12`).
    ///
    /// Closes this port's share of audit **F-15**.
    ///
    /// **Unlike `fhir-mysql`/`fhir-mariadb`, this is genuinely atomic.**
    /// T-SQL DDL participates in a transaction like any other statement —
    /// unlike MySQL, which commits it implicitly — so the additive and
    /// destructive changes both run inside one `BEGIN TRANSACTION` /
    /// `COMMIT TRANSACTION`, with `ROLLBACK TRANSACTION` on the first
    /// failure. A failed upgrade here cannot leave a schema that is neither
    /// the old one nor the new one — `mysql.rs`'s doc comment describes that
    /// as unpreventable on its engine; on this one it is prevented, not
    /// merely reported. [`Self::backfill_norm`] runs afterward, **outside**
    /// this transaction and in its own bounded batches: it is a bulk write
    /// over data, not schema DDL, and there is no reason to hold schema locks
    /// for however long it takes. Until it has finished
    /// [`search_ready`](Self::search_ready) refuses, and running the upgrade
    /// again finishes it.
    ///
    /// Folded values written under an earlier fold are refolded, also when the
    /// checksum is already the installed one (`L12a`, `L13`).
    ///
    /// # Errors
    /// If the schema is not installed; if it predates `map_asset` being
    /// recorded (installed before this method existed — reinstall with
    /// [`Self::init`] to make later upgrades possible); if a column's type
    /// changed (always refused, no flag overrides it); if destructive changes
    /// are needed and `allow_destructive` is `false`; or on a database
    /// failure, in which case the transaction was rolled back and the schema
    /// is unchanged.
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
    /// **SQL Server's failure story is all-or-nothing** (`M14.39`), and it is
    /// the only server port that can say so. T-SQL's DDL is transactional and
    /// this port already wraps the whole upgrade in one transaction, so the
    /// re-shred goes inside it: the migration either lands whole or not at
    /// all, with no window in which an un-carried resource under-returns the
    /// moved element. PostgreSQL cannot promise that without holding locks
    /// over the store (`fhir-postgresql M14.29`) and MySQL/MariaDB cannot
    /// promise it at all, because they commit DDL implicitly
    /// (`fhir-mysql M14.38`).
    pub async fn upgrade_with(
        &self,
        checksum: &str,
        opts: crate::UpgradeOpts,
    ) -> Result<crate::UpgradeReport, StoreError> {
        let schema_name = self.map.schema.clone();
        let esc = quote_ident(&schema_name);
        let meta = qualified(&schema_name, "fhir_mssql_meta");
        let mut conn = self.pool.get().await.map_err(pool_err)?;

        // Distinguish "never installed" from "installed before the asset was
        // recorded": the remedies differ, `init` versus a reload.
        let meta_exists = conn
            .query(
                "SELECT COUNT(*) FROM sys.tables t JOIN sys.schemas s \
                 ON s.schema_id = t.schema_id WHERE s.name = @P1 AND t.name = @P2",
                &[&schema_name.as_str(), &"fhir_mssql_meta"],
            )
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        let meta_exists = count_of(meta_exists, "sys.tables count")?;
        if meta_exists == 0 {
            return Err(StoreError::Other(format!(
                "schema {schema_name} is not installed"
            )));
        }

        // Refuses a fold version this build does not know, before any change.
        let stale = self.stale_marker(&mut conn, &meta).await?;
        let old_hex = read_meta(&mut conn, &meta, "map_asset").await?;
        let old_hex = old_hex.ok_or_else(|| {
            StoreError::Other(
                "installed schema predates upgrade support (no stored map asset); \
                 reinstall with `init` to make later upgrades possible"
                    .into(),
            )
        })?;
        let old_map = stored_map(&old_hex)?;

        let (adds, destructive) = self.diff_maps(&old_map, &schema_name, &esc)?;
        // O10.4b: a moved column is not a drop. A map change that relocates
        // an element between tables (G2.6a's force-split, F-90) reaches the
        // diff as an ADD plus a DROP, and `allow_destructive` was defined
        // for abandoning data, not relocating it. Refuse a data-bearing
        // move by name, independent of the flag; an empty source proceeds.
        // Checked before the destructive gate: "rerun with
        // --allow-destructive" is the wrong advice for a relocation.
        let moved = old_map.moved_columns(&self.map);
        let mut data_bearing: Vec<String> = Vec::new();
        for (t, col, nt) in &moved {
            let has = conn
                .query(
                    format!(
                        "SELECT CASE WHEN EXISTS (SELECT 1 FROM {esc}.[{t}] \
                         WHERE [{col}] IS NOT NULL) THEN 1 ELSE 0 END"
                    ),
                    &[],
                )
                .await
                .map_err(db_err)?
                .into_row()
                .await
                .map_err(db_err)?;
            let has = count_of(has, "EXISTS probe")?;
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
        if !destructive.is_empty() && !opts.allow_destructive {
            return Err(StoreError::Other(format!(
                "upgrade requires {} destructive change(s); rerun with allow_destructive \
                 (first: {})",
                destructive.len(),
                destructive.first().expect("non-empty")
            )));
        }
        let (n_add, n_drop) = (adds.len(), destructive.len());

        conn.simple_query("BEGIN TRANSACTION")
            .await
            .map_err(db_err)?;
        let result = self
            .upgrade_in_tx(
                &mut conn,
                &schema_name,
                &meta,
                checksum,
                &adds,
                &destructive,
                &old_map,
                &moved,
                stale,
                opts,
            )
            .await;
        let (converted, reshredded, refolded) = match result {
            Ok(n) => {
                conn.simple_query("COMMIT TRANSACTION")
                    .await
                    .map_err(db_err)?;
                n
            }
            Err(e) => {
                // Transactional DDL: a rollback here genuinely undoes
                // everything this call applied, not merely a best effort.
                let _ = conn.simple_query("ROLLBACK TRANSACTION").await;
                return Err(e);
            }
        };
        drop(conn);

        let folded = refolded + self.backfill_norm().await?;
        // Only now: until here a rerun must know there is a backfill to finish.
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.execute(
            format!("DELETE FROM {meta} WHERE [key] = @P1"),
            &[&BACKFILL_PENDING_KEY],
        )
        .await
        .map_err(db_err)?;
        Ok(crate::UpgradeReport {
            reshredded,
            additive: n_add + converted,
            destructive: n_drop,
            folded,
        })
    }

    /// The body of [`Self::upgrade`] that runs inside its transaction:
    /// applies the additive diff, reconciles the schema-wide objects and
    /// audit-envelope columns the per-resource diff cannot see, applies the
    /// destructive diff, refolds stale search values, and records the new
    /// checksum, version, asset and fold version with the backfill pending.
    #[allow(clippy::too_many_arguments)]
    async fn upgrade_in_tx(
        &self,
        conn: &mut pool::Connection,
        schema_name: &str,
        meta: &str,
        checksum: &str,
        adds: &[String],
        destructive: &[String],
        old_map: &RelMap,
        moved: &[(String, String, String)],
        stale: Option<&str>,
        opts: crate::UpgradeOpts,
    ) -> Result<(usize, usize, usize), StoreError> {
        drop_dependent_indexes(conn, schema_name, destructive).await?;
        apply_stmts(conn, adds).await?;

        // Reconciliation: objects the per-resource diff cannot see. Computed
        // against the schema *as the adds left it*, not as it was before: a
        // history table `create_table` just created a moment ago already
        // carries the audit envelope, and building this filter first would
        // emit an `ADD` for every envelope column it was about to gain and
        // fail with "Column names in each table must be unique" — the same
        // ordering mistake `fhir-mysql` made first. SQL Server's catalog
        // views reflect uncommitted DDL from earlier in the same transaction,
        // so querying them now sees what `apply_stmts` just built.
        let have_tables = self.installed_tables(conn, schema_name).await?;
        let have_ix = self.installed_indexes(conn, schema_name).await?;
        // The two schema-wide tables carry no `IF NOT EXISTS` — T-SQL's
        // `CREATE TABLE` has none (`M14.17`) — and the indexes have no
        // `IF NOT EXISTS` either, so both are filtered against what already
        // exists rather than applied wholesale.
        let mut reconcile: Vec<String> = fhir_mssql_map::ddl::schema_wide_objects(schema_name)
            .into_iter()
            .filter(|stmt| match table_name_of(stmt) {
                Some(name) => !have_tables.contains(&name),
                None => match index_name_of(stmt) {
                    Some(name) => !have_ix.contains(&name),
                    None => true,
                },
            })
            .collect();
        for rm in self.map.resources.values() {
            if let Some((_, hist)) = rm.find_table(fhir_mssql_map::model::TableKind::History) {
                let have_cols = self
                    .installed_columns(conn, schema_name, &hist.name)
                    .await?;
                reconcile.extend(
                    fhir_mssql_map::ddl::history_audit_columns(schema_name, &hist.name)
                        .into_iter()
                        .filter(|stmt| match added_column_name(stmt) {
                            Some(c) => !have_cols.contains(&c),
                            None => true,
                        }),
                );
                // `CREATE OR ALTER`, so genuinely idempotent (`M14.19`) — no
                // filter needed, unlike the two above.
                reconcile.extend(fhir_mssql_map::ddl::append_only_triggers(
                    schema_name,
                    &hist.name,
                ));
            }
            for stmt in fhir_mssql_map::ddl::search_indexes(schema_name, rm) {
                let Some((ix_name, tname, cols)) = index_target_of(&stmt) else {
                    continue;
                };
                if have_ix.contains(&ix_name) {
                    continue;
                }
                let have_cols = self.installed_columns(conn, schema_name, &tname).await?;
                if cols.iter().all(|c| have_cols.contains(c)) {
                    reconcile.push(stmt);
                }
            }
            reconcile.extend(
                fhir_mssql_map::ddl::superseded_indexes(rm)
                    .into_iter()
                    .filter(|(_, index)| have_ix.contains(index))
                    .map(|(table, index)| {
                        format!(
                            "DROP INDEX {} ON {}",
                            quote_ident(&index),
                            qualified(schema_name, &table)
                        )
                    }),
            );
        }
        apply_stmts(conn, &reconcile).await?;

        // O10.4c: carry data across relocated columns by re-shredding each
        // affected resource. After the additive DDL (the new tables must
        // exist) and before the destructive DDL (the old columns must still be
        // readable) — and inside the caller's single transaction, which is
        // what lets this port promise all-or-nothing (M14.39) where
        // PostgreSQL and MySQL cannot.
        let mut reshredded = 0usize;
        if opts.reshred_moved && !moved.is_empty() {
            let s_q = quote_ident(schema_name);
            let mut rtypes: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for (t, _, _) in moved {
                for (name, orm) in &old_map.resources {
                    if orm.tables.iter().any(|tt| &tt.name == t) {
                        rtypes.insert(name.as_str());
                    }
                }
            }
            for rtype in rtypes {
                let old_rm = &old_map.resources[rtype];
                let Some(new_rm) = self.map.resources.get(rtype) else {
                    return Err(StoreError::Other(format!(
                        "{rtype} has moved columns but the new map does not carry the \
                         resource; re-shred cannot target it"
                    )));
                };
                let base_raw = old_rm.base_table().name.clone();
                if base_raw != new_rm.base_table().name {
                    return Err(StoreError::Other(format!(
                        "{rtype}: base table renamed {base_raw} → {}; re-shred does not \
                         support that",
                        new_rm.base_table().name
                    )));
                }
                let base_q = quote_ident(&base_raw);
                let ids: Vec<String> = conn
                    .query(
                        format!("SELECT [id] FROM {s_q}.{base_q} ORDER BY [id]"),
                        &[],
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?
                    .iter()
                    .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
                    .collect();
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
                            "SELECT COUNT(*) FROM {s_q}.{} WHERE {} = @P1 AND {} IS NOT NULL",
                            quote_ident(t),
                            quote_ident(key),
                            quote_ident(c)
                        )
                    })
                    .collect();
                for id in ids {
                    let row = conn
                        .query(
                            format!(
                                "SELECT [version_id], CONVERT(varchar(27), [last_updated], 126) \
                                 FROM {s_q}.{base_q} WITH (UPDLOCK, HOLDLOCK) WHERE [id] = @P1"
                            ),
                            &[&id.as_str()],
                        )
                        .await
                        .map_err(db_err)?
                        .into_row()
                        .await
                        .map_err(db_err)?;
                    let Some(row) = row else { continue };
                    let version_id: i64 = col(&row, 0, "version_id")?;
                    let ts: String = col::<&str>(&row, 1, "last_updated")?.to_string();
                    // O10.4e: nothing in a moved source, nothing to carry. This resource may
                    // already be in the new shape, and rewriting it from the old shape would
                    // drop what was relocated.
                    let mut holds = false;
                    for sql in &sources {
                        let row = conn
                            .query(sql, &[&id.as_str()])
                            .await
                            .map_err(db_err)?
                            .into_row()
                            .await
                            .map_err(db_err)?
                            .ok_or_else(|| StoreError::Other("COUNT(*) returned no row".into()))?;
                        if col::<i32>(&row, 0, "count")? > 0 {
                            holds = true;
                            break;
                        }
                    }
                    if !holds {
                        continue;
                    }
                    // Read only now that the row is locked (O10.4d).
                    let input = read_resource_rows(conn, &s_q, old_rm, &id).await?;
                    let value =
                        fhir_mssql_map::reconstruct::reconstruct(old_rm, &input, Some(&id))?;
                    conn.execute(
                        format!("DELETE FROM {s_q}.{base_q} WHERE [id] = @P1"),
                        &[&id.as_str()],
                    )
                    .await
                    .map_err(db_err)?;
                    let out = fhir_mssql_map::shred::shred_stored(new_rm, &value)?;
                    write_shredded(conn, &s_q, &base_q, new_rm, &id, version_id, &ts, &out).await?;
                    let back_in = read_resource_rows(conn, &s_q, new_rm, &id).await?;
                    let back =
                        fhir_mssql_map::reconstruct::reconstruct(new_rm, &back_in, Some(&id))?;
                    if fhir_mssql_map::canon::canonicalize(&back)
                        != fhir_mssql_map::canon::canonicalize(&value)
                    {
                        return Err(StoreError::Other(format!(
                            "re-shred verification failed for {rtype}/{id}: the new-shape \
                             reconstruction is not byte-identical; the transaction is rolled \
                             back and no column has been dropped"
                        )));
                    }
                    reshredded += 1;
                }
            }
            // Every moved source must now be empty, checked before the drops
            // and inside the same transaction, so a miss rolls the whole
            // upgrade back rather than dropping a column that still held data.
            for (t, col, nt) in moved {
                let has = conn
                    .query(
                        format!(
                            "SELECT COUNT(*) FROM {s_q}.{} WHERE {} IS NOT NULL",
                            quote_ident(t),
                            quote_ident(col)
                        ),
                        &[],
                    )
                    .await
                    .map_err(db_err)?
                    .into_row()
                    .await
                    .map_err(db_err)?;
                let has = count_of(has, "COUNT probe")?;
                if has != 0 {
                    return Err(StoreError::Other(format!(
                        "re-shred left data behind in {t}.{col} (destined for {nt}); \
                         the transaction is rolled back"
                    )));
                }
            }
        }

        apply_stmts(conn, destructive).await?;

        // M14.37 (F-47 step 4): inside the transaction, so a refusal undoes
        // the adds too — never a half-upgraded schema with an unconverted
        // path.
        let converted = self.convert_path_columns(conn, schema_name).await?;

        let new_hex = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        let refolded = match stale {
            Some(marker) => self.refold_stale(conn, schema_name, marker).await?,
            None => 0,
        };
        write_meta(
            conn,
            meta,
            &[
                ("checksum", checksum),
                ("fhir_version", self.map.fhir_version.as_str()),
                ("map_asset", new_hex.as_str()),
                (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
                (BACKFILL_PENDING_KEY, "1"),
            ],
        )
        .await?;
        Ok((converted, reshredded, refolded))
    }

    /// Refold in place every stored folded value containing `marker`
    /// (`L13`): the `_norm` columns and the folded bounded adjuncts, including
    /// those without a paired string target. Returns how many distinct values
    /// changed.
    async fn refold_stale(
        &self,
        conn: &mut pool::Connection,
        schema_name: &str,
        marker: &str,
    ) -> Result<usize, StoreError> {
        let rows = conn
            .query(
                "SELECT t.name, c.name FROM sys.columns c \
                 JOIN sys.tables t ON t.object_id = c.object_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE s.name = @P1",
                &[&schema_name],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let mut have = std::collections::HashSet::new();
        for r in &rows {
            have.insert((
                col::<&str>(r, 0, "table name")?,
                col::<&str>(r, 1, "column name")?,
            ));
        }
        let mut total = 0usize;
        for t in self.map.resources.values().flat_map(|rm| &rm.tables) {
            let norms = t.norm_cols.iter().map(|(_, folded)| folded);
            let bounded = t.adjunct_cols.iter().filter_map(|a| a.bounded.as_ref());
            for name in norms.chain(bounded) {
                if !have.contains(&(t.name.as_str(), name.as_str())) {
                    continue;
                }
                let (tq, c) = (qualified(schema_name, &t.name), quote_ident(name));
                // Lengths too: `=` and `DISTINCT` ignore trailing spaces, so
                // the values one pass leaves are found by the next.
                let update = format!(
                    "UPDATE {tq} SET {c} = @P1 \
                     WHERE {c} = @P2 AND DATALENGTH({c}) = DATALENGTH(@P2)"
                );
                loop {
                    let rows = conn
                        .query(
                            format!(
                                "SELECT DISTINCT TOP (1000) {c} FROM {tq} \
                                 WHERE CHARINDEX(@P1, {c}) > 0"
                            ),
                            &[&marker],
                        )
                        .await
                        .map_err(db_err)?
                        .into_first_result()
                        .await
                        .map_err(db_err)?;
                    if rows.is_empty() {
                        break;
                    }
                    for r in &rows {
                        let old: &str = col(r, 0, "folded value")?;
                        let new = fold(old);
                        if new.contains(marker) {
                            return Err(StoreError::Other(format!(
                                "refolding [{}].[{name}] left a stale value; the transaction \
                                 is rolled back",
                                t.name
                            )));
                        }
                        conn.execute(update.as_str(), &[&new.as_str(), &old])
                            .await
                            .map_err(db_err)?;
                    }
                    total += rows.len();
                }
            }
        }
        Ok(total)
    }

    /// `M14.37` (**F-47** step 4): bring every installed `[path]` column to
    /// the map's recorded `path_bound` (`U12a`). Catalog-driven rather than
    /// asset-driven — the catalog is what an existing deployment actually
    /// has — so a second pass finds nothing left to convert, and a fresh
    /// post-U12a install (already bounded by `create_table`) converts
    /// nothing on its first upgrade either.
    ///
    /// Narrowing from `NVARCHAR(MAX)` pre-checks the data and refuses,
    /// naming the rows, if any stored path exceeds the bound — such rows
    /// predate the bound (`U12a` arrived with F-47) and rewriting them is a
    /// migration somebody must design. Widening a bounded column is
    /// additive and needs no check. Narrowing a *bounded* column is refused
    /// outright: `U12a` says a recorded bound never shrinks in place.
    async fn convert_path_columns(
        &self,
        conn: &mut pool::Connection,
        schema_name: &str,
    ) -> Result<usize, StoreError> {
        let bound = self.map.path_bound();
        if bound == 0 {
            return Ok(0);
        }
        let rows = conn
            .query(
                "SELECT t.name, c.max_length FROM sys.columns c \
                 JOIN sys.tables t ON t.object_id = c.object_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id \
                 WHERE s.name = @P1 AND c.name = 'path'",
                &[&schema_name],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let mut todo: Vec<String> = Vec::new();
        for r in &rows {
            let table: &str = col(r, 0, "table name")?;
            // sys.columns.max_length is bytes: -1 for MAX, two per
            // character for NVARCHAR(n). NOT NULL, so a NULL is corrupt.
            let max_length: i16 = col(r, 1, "max_length")?;
            let installed = if max_length < 0 {
                None
            } else {
                Some(u32::from(max_length.unsigned_abs()) / 2)
            };
            match installed {
                Some(n) if n == bound => {}
                Some(n) if n > bound => {
                    return Err(StoreError::Other(format!(
                        "narrowing [{table}].[path] from NVARCHAR({n}) to \
                         NVARCHAR({bound}) is a manual migration (U12a): a \
                         recorded bound never shrinks in place"
                    )));
                }
                _ => todo.push(table.to_string()),
            }
        }
        let converted = todo.len();
        for table in &todo {
            let tq = qualified(schema_name, table);
            let over = conn
                .query(
                    format!(
                        "SELECT COUNT(*), MAX(CAST(LEN([path]) AS INT)) \
                         FROM {tq} WHERE LEN([path]) > @P1"
                    ),
                    &[&i64::from(bound)],
                )
                .await
                .map_err(db_err)?
                .into_row()
                .await
                .map_err(db_err)?;
            if let Some(r) = over {
                let n: i32 = col(&r, 0, "COUNT(*)")?;
                if n > 0 {
                    // MAX is NULL only when no row matched; here n > 0.
                    let longest: i32 = col(&r, 1, "MAX(LEN(path))")?;
                    return Err(StoreError::Other(format!(
                        "{tq} holds {n} row(s) whose [path] exceeds \
                         path_bound {bound} (longest: {longest} characters); \
                         they predate the bound and need a manual migration \
                         (U12a)"
                    )));
                }
            }
            let stmt = format!(
                "ALTER TABLE {tq} ALTER COLUMN [path] NVARCHAR({bound}) \
                 NOT NULL"
            );
            apply_stmts(conn, std::slice::from_ref(&stmt)).await?;
        }
        Ok(converted)
    }

    /// Table names already present in this schema, so the schema-wide
    /// `CREATE TABLE` statements (`fhir_mssql_access_log`,
    /// `fhir_mssql_countersign`) — which carry no `IF NOT EXISTS`, because
    /// T-SQL's `CREATE TABLE` has none — can be skipped rather than fail with
    /// "There is already an object named …".
    async fn installed_tables(
        &self,
        conn: &mut pool::Connection,
        schema: &str,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let rows = conn
            .query(
                "SELECT t.name FROM sys.tables t JOIN sys.schemas s \
                 ON s.schema_id = t.schema_id WHERE s.name = @P1",
                &[&schema],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
            .collect())
    }

    /// Index names already present in this schema, so the non-idempotent
    /// `CREATE INDEX` statements (T-SQL has no `IF NOT EXISTS` for it either)
    /// can be skipped rather than fail.
    async fn installed_indexes(
        &self,
        conn: &mut pool::Connection,
        schema: &str,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let rows = conn
            .query(
                "SELECT i.name FROM sys.indexes i \
                 JOIN sys.tables t ON t.object_id = i.object_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id \
                 WHERE s.name = @P1 AND i.name IS NOT NULL",
                &[&schema],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
            .collect())
    }

    /// The columns a table actually has, for the audit-envelope diff.
    async fn installed_columns(
        &self,
        conn: &mut pool::Connection,
        schema: &str,
        table: &str,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let rows = conn
            .query(
                "SELECT c.name FROM sys.columns c \
                 JOIN sys.tables t ON t.object_id = c.object_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id \
                 WHERE s.name = @P1 AND t.name = @P2",
                &[&schema, &table],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
            .collect())
    }

    /// Diff the installed map against this store's, by name, across all
    /// resources. A column whose *type* changed is neither additive nor
    /// destructive: it is an error, because a type change means the shred
    /// writes a different value shape and rewriting stored data is a
    /// migration somebody must design (`L12`).
    fn diff_maps(
        &self,
        old_map: &RelMap,
        raw: &str,
        esc: &str,
    ) -> Result<(Vec<String>, Vec<String>), StoreError> {
        use std::collections::{BTreeMap, HashMap, HashSet};
        let (mut adds, mut destructive) = (Vec::new(), Vec::new());
        // Ordered, so the statements below come out the same way every run.
        let mut old_tables: BTreeMap<&str, &fhir_mssql_map::model::Table> = BTreeMap::new();
        for rm in old_map.resources.values() {
            for t in &rm.tables {
                old_tables.insert(t.name.as_str(), t);
            }
        }
        let mut new_names: HashSet<&str> = HashSet::new();
        for rm in self.map.resources.values() {
            for t in &rm.tables {
                new_names.insert(t.name.as_str());
                let Some(old_t) = old_tables.get(t.name.as_str()) else {
                    adds.push(fhir_mssql_map::ddl::create_table(raw, rm, t));
                    continue;
                };
                let old_cols: HashMap<&str, ColTy> =
                    old_t.cols.iter().map(|c| (c.name.as_str(), c.ty)).collect();
                let new_cols: HashSet<&str> = t.cols.iter().map(|c| c.name.as_str()).collect();
                for c in &t.cols {
                    match old_cols.get(c.name.as_str()) {
                        // No `COLUMN` keyword: T-SQL's `ADD` syntax rejects
                        // it outright (`M14.32`).
                        None => adds.push(format!(
                            "ALTER TABLE {esc}.[{}] ADD [{}] {}",
                            t.name,
                            c.name,
                            fhir_mssql_map::ddl::col_sql(c.ty)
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
                            "ALTER TABLE {esc}.[{}] DROP COLUMN [{name}]",
                            t.name
                        ));
                    }
                }
            }
        }
        // Every non-`Base` table carries `FOREIGN KEY (rid) REFERENCES
        // base(id)` (`create_table`); SQL Server refuses `DROP TABLE` on a
        // table something else still references, `ON DELETE CASCADE`
        // notwithstanding — that clause governs `DELETE`, not `DROP TABLE`.
        // Dropped children must therefore come out before their base table.
        // Found live: `destructive_changes_succeed_with_the_flag` failed with
        // "Could not drop object 'basic' because it is referenced by a
        // FOREIGN KEY constraint" (error 3726) until this ordering was added.
        let mut drop_children = Vec::new();
        let mut drop_bases = Vec::new();
        for (name, t) in &old_tables {
            if new_names.contains(name) {
                continue;
            }
            let stmt = format!("DROP TABLE {esc}.[{name}]");
            if t.kind == fhir_mssql_map::model::TableKind::Base {
                drop_bases.push(stmt);
            } else {
                drop_children.push(stmt);
            }
        }
        destructive.extend(drop_children);
        destructive.extend(drop_bases);
        let old_ix: HashSet<String> = old_map
            .resources
            .values()
            .flat_map(|rm| fhir_mssql_map::ddl::search_indexes(raw, rm))
            .collect();
        for rm in self.map.resources.values() {
            for stmt in fhir_mssql_map::ddl::search_indexes(raw, rm) {
                if !old_ix.contains(&stmt) {
                    adds.push(stmt);
                }
            }
        }
        Ok((adds, destructive))
    }

    /// Populate folded search columns (`P6.6`) for rows written before the
    /// column existed, returning how many distinct values were folded.
    ///
    /// An upgrade that added the column would otherwise leave it NULL on
    /// every existing row, and every non-`:exact` string search compares that
    /// column — so those resources would silently stop matching their own
    /// values. **Silent under-return is the one failure mode a clinical
    /// search must not have**, which is why this runs as part of
    /// [`Self::upgrade`] rather than as a step an operator can forget (`L13`,
    /// `L14`).
    ///
    /// Folds distinct *values* rather than rows — a surname repeats across
    /// patients — in bounded batches, and is **resumable**: each pass looks
    /// only at rows still NULL, so an interrupted run resumes where it
    /// stopped. `TOP`, not `LIMIT` (`M14.22`'s paging rule applies here too).
    ///
    /// Runs outside any transaction `upgrade` may have opened: this is a bulk
    /// data write, not schema DDL, and each batch commits independently so an
    /// interruption loses at most one batch's progress rather than all of it.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn backfill_norm(&self) -> Result<usize, StoreError> {
        const BATCH: i64 = 1000;
        let s = quote_ident(&self.map.schema);
        struct BackfillCol<'a> {
            table: &'a str,
            src: &'a str,
            norm: Option<&'a str>,
            bounded: Option<&'a str>,
            digest: Option<&'a str>,
        }
        let mut work: Vec<BackfillCol<'_>> = Vec::new();
        for rm in self.map.resources.values() {
            for t in &rm.tables {
                for (src, dst) in &t.norm_cols {
                    let adjunct = t.adjunct_cols.iter().find(|a| a.source == *src);
                    work.push(BackfillCol {
                        table: &t.name,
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
                        table: &t.name,
                        src: &a.source,
                        norm: None,
                        bounded: a.bounded.as_deref(),
                        digest: a.digest.as_deref(),
                    });
                }
            }
        }
        if work.is_empty() {
            return Ok(0);
        }
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let mut total = 0usize;
        for BackfillCol {
            table: tn,
            src,
            norm,
            bounded,
            digest,
        } in work
        {
            let table = quote_ident(tn);
            let src_c = quote_ident(src);
            let has_folded = norm.is_some() || bounded.is_some();
            // A new search target can add `_norm`, `_idx`, and/or `_h` at once
            // (or `_idx`/`_h` alone for URI, token, reference, or filter
            // columns). Write all missing keys for the source column together
            // so retries are safe and existing rows remain searchable (O10.4a,
            // U1a, U4a).
            let mut sets = Vec::new();
            let mut missings = Vec::new();
            if let Some(dst) = norm {
                let c = quote_ident(dst);
                sets.push(format!("{c} = @P1"));
                missings.push(format!("{c} IS NULL"));
            }
            if let Some(idx) = bounded {
                let c = quote_ident(idx);
                sets.push(format!("{c} = @P1"));
                missings.push(format!("{c} IS NULL"));
            }
            if let Some(h) = digest {
                let c = quote_ident(h);
                let param = if has_folded { "@P3" } else { "@P1" };
                sets.push(format!("{c} = {param}"));
                missings.push(format!("{c} IS NULL"));
            }
            let set = sets.join(", ");
            let missing = missings.join(" OR ");
            // SQL Server pads values for both DISTINCT and equality.
            // Trailing spaces change the digest, so compare lengths too.
            let sql = format!(
                "UPDATE {s}.{table} SET {set} WHERE {src_c} = @P2 \
                 AND DATALENGTH({src_c}) = DATALENGTH(@P2) AND ({missing})"
            );
            loop {
                let rows = conn
                    .query(
                        format!(
                            "SELECT DISTINCT TOP ({BATCH}) {src_c}, DATALENGTH({src_c}) \
                             FROM {s}.{table} WHERE ({missing}) AND {src_c} IS NOT NULL"
                        ),
                        &[],
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                if rows.is_empty() {
                    break;
                }
                let n = rows.len();
                for row in &rows {
                    let v: &str = col(row, 0, "search source")?;
                    match (has_folded, digest.is_some()) {
                        (true, true) => {
                            let (folded, _) = folded_key(v);
                            let h = fhir_mssql_map::fold::digest(v);
                            conn.execute(sql.as_str(), &[&folded.as_str(), &v, &h.as_slice()])
                                .await
                        }
                        (true, false) => {
                            let (folded, _) = folded_key(v);
                            conn.execute(sql.as_str(), &[&folded.as_str(), &v]).await
                        }
                        (false, true) => {
                            let h = fhir_mssql_map::fold::digest(v);
                            conn.execute(sql.as_str(), &[&h.as_slice(), &v]).await
                        }
                        (false, false) => continue,
                    }
                    .map_err(db_err)?;
                }
                total = total
                    .checked_add(n)
                    .ok_or_else(|| StoreError::Other("backfill count overflowed".to_string()))?;
                // A count that does not fit an `i64` is certainly not below BATCH.
                if i64::try_from(n).is_ok_and(|n| n < BATCH) {
                    break;
                }
            }
        }
        Ok(total)
    }

    /// Write a resource, creating it or replacing its current version.
    ///
    /// # Errors
    /// If the resource has no `resourceType`/`id`, if shredding rejects it, or
    /// on a database failure.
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
        criteria: Option<&Criteria>,
        audit: &crate::Audit,
    ) -> Result<crate::PutOutcome, StoreError> {
        let write = self.prepare_put(resource)?;
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        begin_write(&mut conn, &s, &write.base, &write.id, criteria).await?;
        let done = self
            .put_in_tx(&mut conn, &s, &write, expected_version, audit)
            .await;
        finish(&mut conn, done).await
    }

    /// Everything a write needs that does not depend on the database.
    fn prepare_put(&self, resource: &serde_json::Value) -> Result<PreparedPut<'_>, StoreError> {
        let rtype = resource
            .get("resourceType")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| StoreError::Other("resource has no resourceType".into()))?
            .to_string();
        let rm = self
            .map
            .resources
            .get(&rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let out = fhir_mssql_map::shred::shred_in_map(&self.map, rm, resource)?;
        let id = out
            .id
            .clone()
            .ok_or_else(|| StoreError::Other("resource has no id".into()))?;
        if names_nothing(&id) {
            return Err(unusable_id());
        }

        // Computed here, not by the database (`M14.19`/`M14.20`-equivalent): no
        // two engines render JSON alike, so a chain written by one could never
        // be verified by another unless the pre-image is engine-independent.
        let canon = fhir_mssql_map::canon::canonicalize(resource);
        let base = quote_ident(&rm.base_table().name);
        let hist = quote_ident(
            &rm.find_table(fhir_mssql_map::model::TableKind::History)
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

    async fn put_in_tx(
        &self,
        conn: &mut pool::Connection,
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
        // H5.4: serialise writers for this resource id before reading the
        // chain tip, held until commit.
        let Locked {
            version_id,
            last_updated,
            prev_256,
            prev_3,
            live,
        } = lock_versions(conn, s, base, hist, id).await?;
        let ts = last_updated.as_str();
        check_expected(live, version_id - 1, expected)?;

        let existed = live.is_some();
        if existed {
            conn.execute(format!("DELETE FROM {s}.{base} WHERE [id] = @P1"), &[id])
                .await
                .map_err(db_err)?;
        }

        write_shredded(conn, s, base, rm, id, version_id, ts, out).await?;

        let op = if existed { "U" } else { "C" };
        let pre = crate::chain::preimage(id, version_id, ts, op, Some(canon), audit.into());
        let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
        let row_mac = self
            .keys
            .signing()
            .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

        let cols = [
            "[id]",
            "[version_id]",
            "[last_updated]",
            "[op]",
            "[resource]",
            "[actor]",
            "[actor_source]",
            "[client]",
            "[request_id]",
            "[reason]",
            "[prev_hash]",
            "[row_hash]",
            "[prev_hash_sha3]",
            "[row_hash_sha3]",
            "[row_mac]",
        ]
        .map(String::from)
        .to_vec();
        let vals = vec![
            Bound::Str(Some(id.to_string())),
            Bound::I64(Some(version_id)),
            Bound::Str(Some(ts.to_string())),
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
        insert_row(conn, s, hist, &cols, &vals).await?;

        Ok(crate::PutOutcome {
            id: id.to_string(),
            version_id,
            last_updated: ts.to_string(),
            created: !existed,
        })
    }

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
        let mut wanted = Wanted::new();
        for (rtype, id) in items {
            let rm = self
                .map
                .resources
                .get(rtype)
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            if !names_nothing(id) {
                let (_, ids) = wanted
                    .entry(rtype.as_str())
                    .or_insert_with(|| (rm, std::collections::BTreeSet::new()));
                ids.insert(id.as_str());
            }
        }
        if wanted.is_empty() {
            return Ok(items.iter().map(|_| None).collect());
        }
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get().await.map_err(pool_err)?;

        // R4.5. A read touches the base table and every child table as
        // separate statements, and this engine's *default* isolation is
        // `READ COMMITTED`: unlike PostgreSQL/MySQL's `REPEATABLE READ`
        // default, a bare `BEGIN TRANSACTION` does **not** give those
        // statements one snapshot, even with `READ_COMMITTED_SNAPSHOT` on —
        // that setting still only gives each *statement* its own snapshot,
        // not the whole transaction one. Both were tried live and only the
        // second actually stopped the torn read `tests/concurrency.rs`'s
        // `reads_never_tear_under_concurrent_writes` reproduces:
        // `SET TRANSACTION ISOLATION LEVEL SNAPSHOT` before `BEGIN
        // TRANSACTION`, which requires `ALLOW_SNAPSHOT_ISOLATION` at the
        // database level (`scripts/db.sh`'s `post_ready`) — and requires a
        // database this port can alter at all, which is why the DSN now
        // names one (`database=fhir_mssql`) rather than landing in `master`,
        // where the option cannot be set.
        begin_snapshot(&mut conn).await?;
        // Whatever the reads answer, the transaction ends and the isolation level,
        // which belongs to the session, is put back: the connection is pooled, and
        // the next borrower must inherit neither.
        let found = read_wanted(&mut conn, &s, wanted).await;
        end_snapshot(&mut conn).await;
        let found = found?;
        // Copied, not moved: one resource may be asked for twice.
        Ok(items
            .iter()
            .map(|(rtype, id)| {
                let got = found.get(rtype.as_str())?.get(id)?;
                Some(crate::Got {
                    resource: got.resource.clone(),
                    version_id: got.version_id,
                    last_updated: got.last_updated.clone(),
                })
            })
            .collect())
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
        use fhir_mssql_map::model::TargetKind;
        let rm = self
            .map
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
        let ids: Vec<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| !names_nothing(id))
            .collect();
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let mut out = std::collections::BTreeSet::new();
        for (table_idx, c_type, c_id, types, filters) in references {
            let key = if table_idx == 0 { "id" } else { "rid" };
            let tmeta = &rm.tables[fhir_mssql_map::model::index(table_idx)];
            let table = quote_ident(&tmeta.name);
            let (c_type, c_id) = (quote_ident(c_type), quote_ident(c_id));
            let digests: Vec<Option<(Vec<u8>, String)>> = filters
                .iter()
                .map(|f| {
                    tmeta
                        .adjunct_cols
                        .iter()
                        .find(|a| a.source == f.col)
                        .and_then(|a| a.digest.as_ref())
                        .map(|h| {
                            (
                                fhir_mssql_map::fold::digest(&f.value).to_vec(),
                                quote_ident(h),
                            )
                        })
                })
                .collect();
            for some in ids.chunks(READ_AT_ONCE) {
                let (marks, mut params) = in_list(some);
                let mut filter_clause = String::new();
                for (f, dig) in filters.iter().zip(&digests) {
                    let fc = quote_ident(&f.col);
                    if let Some((h, hc)) = dig {
                        params.push(h as &dyn mssql_driver::ToSql);
                        let hp = params.len();
                        params.push(&f.value as &dyn mssql_driver::ToSql);
                        let vp = params.len();
                        filter_clause.push_str(&format!(
                            " AND ({hc} = @P{hp} AND {fc} = @P{vp} AND DATALENGTH({fc}) = DATALENGTH(@P{vp}))"
                        ));
                    } else {
                        params.push(&f.value as &dyn mssql_driver::ToSql);
                        let vp = params.len();
                        filter_clause.push_str(&format!(
                            " AND ({fc} = @P{vp} AND DATALENGTH({fc}) = DATALENGTH(@P{vp}))"
                        ));
                    }
                }
                let rows = conn
                    .query(
                        format!(
                            "SELECT DISTINCT {c_type}, {c_id} FROM {s}.{table} \
                             WHERE [{key}] IN ({marks}) \
                               AND {c_type} IS NOT NULL AND {c_id} IS NOT NULL{filter_clause}"
                        ),
                        &params,
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in &rows {
                    let rt = col::<&str>(r, 0, "reference type")?.to_string();
                    if types.is_empty() || types.contains(&rt) {
                        out.insert((rt, col::<&str>(r, 1, "reference id")?.to_string()));
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }
}

/// How many resources one statement reads at most (`P6.7`). The server takes at
/// most 2,100 parameters.
const READ_AT_ONCE: usize = 900;

/// The ids asked for of each type.
type Wanted<'a> = std::collections::BTreeMap<
    &'a str,
    (
        &'a fhir_mssql_map::model::ResourceMap,
        std::collections::BTreeSet<&'a str>,
    ),
>;

type ReconInputs = std::collections::HashMap<String, fhir_mssql_map::reconstruct::ReconIn>;

/// The current resources of one type, by id.
type GotById = std::collections::HashMap<String, crate::Got>;

/// The markers and the parameters of an `IN` list.
fn in_list<'a>(ids: &'a [&'a str]) -> (String, Vec<&'a dyn mssql_driver::ToSql>) {
    let marks: Vec<String> = (1..=ids.len()).map(|n| format!("@P{n}")).collect();
    let params = ids
        .iter()
        .map(|id| id as &dyn mssql_driver::ToSql)
        .collect();
    (marks.join(","), params)
}

/// The current resources among those `wanted`, by type and id; one that is not
/// there is left out. The caller's transaction must give all these reads one
/// snapshot (R4.5).
async fn read_wanted<'a>(
    conn: &mut pool::Connection,
    s: &str,
    wanted: Wanted<'a>,
) -> Result<std::collections::HashMap<&'a str, GotById>, StoreError> {
    let mut found = std::collections::HashMap::new();
    for (rtype, (rm, ids)) in wanted {
        let ids: Vec<&str> = ids.into_iter().collect();
        let mut of_type = GotById::new();
        for some in ids.chunks(READ_AT_ONCE) {
            read_some(conn, s, rm, some, &mut of_type).await?;
        }
        found.insert(rtype, of_type);
    }
    Ok(found)
}

/// Add the current resources among `ids`, at most [`READ_AT_ONCE`] of them, to
/// `found`.
async fn read_some(
    conn: &mut pool::Connection,
    s: &str,
    rm: &fhir_mssql_map::model::ResourceMap,
    ids: &[&str],
    found: &mut GotById,
) -> Result<(), StoreError> {
    let base = quote_ident(&rm.base_table().name);
    let (marks, params) = in_list(ids);
    let rows = conn
        .query(
            format!(
                "SELECT [id], [version_id], [last_updated] FROM {s}.{base} WHERE [id] IN ({marks})"
            ),
            &params,
        )
        .await
        .map_err(db_err)?
        .into_first_result()
        .await
        .map_err(db_err)?;
    let mut versions = Vec::with_capacity(rows.len());
    for r in &rows {
        let id = col::<&str>(r, 0, "id")?.to_string();
        let at = fmt_micros(&col::<jiff::civil::DateTime>(r, 2, "last_updated")?);
        versions.push((id, col::<i64>(r, 1, "version_id")?, at));
    }
    if versions.is_empty() {
        return Ok(());
    }
    let present: Vec<&str> = versions.iter().map(|(id, ..)| id.as_str()).collect();
    let mut inputs = read_inputs(conn, s, rm, &present).await?;
    for (id, version_id, last_updated) in versions {
        let input = inputs.remove(&id).ok_or_else(unread_owner)?;
        let resource = fhir_mssql_map::reconstruct::reconstruct(rm, &input, Some(&id))?;
        let got = crate::Got {
            resource,
            version_id,
            last_updated,
        };
        found.insert(id, got);
    }
    Ok(())
}

/// The input of the resource that `row` belongs to, named in its column `owner`.
fn input_of<'a>(
    inputs: &'a mut ReconInputs,
    row: &Row,
    owner: usize,
) -> Result<&'a mut fhir_mssql_map::reconstruct::ReconIn, StoreError> {
    let id: &str = col(row, owner, "owner")?;
    inputs.get_mut(id).ok_or_else(unread_owner)
}

fn unread_owner() -> StoreError {
    StoreError::Other("a stored row belongs to a resource that was not asked for".into())
}

/// The rows of one resource, as [`read_inputs`].
async fn read_resource_rows(
    conn: &mut pool::Connection,
    s: &str,
    rm: &fhir_mssql_map::model::ResourceMap,
    id: &str,
) -> Result<fhir_mssql_map::reconstruct::ReconIn, StoreError> {
    let mut inputs = read_inputs(conn, s, rm, &[id]).await?;
    inputs.remove(id).ok_or_else(unread_owner)
}

/// The rows of the resources `ids`, at most [`READ_AT_ONCE`] of them, with one
/// statement for each table. Every id gets an entry.
async fn read_inputs(
    conn: &mut pool::Connection,
    s: &str,
    rm: &fhir_mssql_map::model::ResourceMap,
    ids: &[&str],
) -> Result<ReconInputs, StoreError> {
    use fhir_mssql_map::model::TableKind;
    use fhir_mssql_map::reconstruct::{InRow, ReconIn};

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
    let (marks, params) = in_list(ids);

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
                    sel.push("[ords]".to_string());
                }
                sel.extend(names.iter().map(|(n, _)| quote_ident(n)));
                let owner = sel.len();
                sel.push(format!("[{key}]"));
                let rows = conn
                    .query(
                        format!(
                            "SELECT {} FROM {s}.{table} WHERE [{key}] IN ({marks})",
                            sel.join(", ")
                        ),
                        &params,
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for row in rows {
                    let mut ords = Vec::new();
                    let mut off = 0usize;
                    if t.kind == TableKind::Elem {
                        let img = ords_bytes_to_str(&row, 0)?;
                        ords = parse_ords(img)?;
                        off = 1;
                    }
                    let mut cols = std::collections::HashMap::new();
                    for (i, (n, ty)) in names.iter().enumerate() {
                        if let Some(v) = cell_text(&row, i + off, *ty, n)? {
                            cols.insert(n.clone(), v);
                        }
                    }
                    input_of(&mut inputs, &row, owner)?.tables[ti].push(InRow { ords, cols });
                }
            }
            TableKind::Ext => {
                let rows = conn
                    .query(
                        format!(
                            "SELECT [path],[ords],[modifier],[ext_ord],[url],[leaf],\
                                        [v_kind],[v_text],[v_num],[v_bool],[rid] \
                                 FROM {s}.{table} WHERE [rid] IN ({marks})"
                        ),
                        &params,
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    let ords_img = ords_bytes_to_str(&r, 1)?;
                    input_of(&mut inputs, &r, 10)?
                        .ext
                        .push(fhir_mssql_map::shred::ExtRow {
                            path: col::<&str>(&r, 0, "path")?.to_string(),
                            ords: parse_ords(ords_img)?,
                            modifier: col(&r, 2, "modifier")?,
                            ext_ord: col(&r, 3, "ext_ord")?,
                            url: col_opt::<&str>(&r, 4, "url")?.map(str::to_string),
                            leaf: col::<&str>(&r, 5, "leaf")?.to_string(),
                            val: leaf_from_cols(
                                col(&r, 6, "v_kind")?,
                                col_opt::<&str>(&r, 7, "v_text")?.map(str::to_string),
                                col_opt::<&str>(&r, 8, "v_num")?.map(str::to_string),
                                col_opt(&r, 9, "v_bool")?,
                            )?,
                        });
                }
            }
            TableKind::Deep => {
                let rows = conn
                    .query(
                        format!(
                            "SELECT [path],[ords],[leaf],[v_kind],[v_text],[v_num],[v_bool],[rid] \
                                 FROM {s}.{table} WHERE [rid] IN ({marks})"
                        ),
                        &params,
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    let ords_img = ords_bytes_to_str(&r, 1)?;
                    input_of(&mut inputs, &r, 7)?
                        .deep
                        .push(fhir_mssql_map::shred::DeepRow {
                            path: col::<&str>(&r, 0, "path")?.to_string(),
                            ords: parse_ords(ords_img)?,
                            leaf: col::<&str>(&r, 2, "leaf")?.to_string(),
                            val: leaf_from_cols(
                                col(&r, 3, "v_kind")?,
                                col_opt::<&str>(&r, 4, "v_text")?.map(str::to_string),
                                col_opt::<&str>(&r, 5, "v_num")?.map(str::to_string),
                                col_opt(&r, 6, "v_bool")?,
                            )?,
                        });
                }
            }
            TableKind::Contained => {
                let rows = conn
                    .query(
                        format!("SELECT [ord],[resource],[rid] FROM {s}.{table} WHERE [rid] IN ({marks})"),
                        &params,
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    let raw: &str = col(&r, 1, "resource")?;
                    let v = serde_json::from_str(raw)
                        .map_err(|e| StoreError::Other(format!("contained: {e}")))?;
                    input_of(&mut inputs, &r, 2)?
                        .contained
                        .push((col(&r, 0, "ord")?, v));
                }
            }
            TableKind::History => {}
        }
    }

    Ok(inputs)
}

impl MsSqlStore {
    /// `(schema, history table)` for a resource type, both already quoted.
    fn hist_target(&self, rtype: &str) -> Result<(String, String), StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let hist = rm
            .find_table(fhir_mssql_map::model::TableKind::History)
            .map(|(_, t)| quote_ident(&t.name))
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
        Ok((quote_ident(&self.map.schema), hist))
    }

    /// Every stored version of a resource, newest first.
    ///
    /// A deletion appears with `op == 'D'` and no resource, which is how a
    /// reader tells "deleted" from "never existed": the base row is gone in
    /// both cases, so history is the only witness.
    ///
    /// # Errors
    /// If the resource type is unknown, a stored resource fails to parse, or
    /// on a database failure.
    pub async fn history(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::HistEntry>, StoreError> {
        if names_nothing(id) {
            return Ok(Vec::new());
        }
        let (s, hist) = self.hist_target(rtype)?;
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let rows = conn
            .query(
                format!(
                    "SELECT [version_id],[last_updated],[op],[resource] FROM {s}.{hist} \
                     WHERE [id] = @P1 ORDER BY [version_id] DESC"
                ),
                &[&id],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(hist_entry(r)?);
        }
        Ok(out)
    }

    /// One specific version, as it was stored.
    ///
    /// Returns a `HistEntry`, not a bare resource: a deleted version has no
    /// content, and a caller must be able to tell "version 3 was a deletion"
    /// (410) from "version 3 does not exist" (404).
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
        if names_nothing(id) {
            return Ok(None);
        }
        let (s, hist) = self.hist_target(rtype)?;
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let row = conn
            .query(
                format!(
                    "SELECT [version_id],[last_updated],[op],[resource] FROM {s}.{hist} \
                     WHERE [id] = @P1 AND [version_id] = @P2"
                ),
                &[&id, &version_id],
            )
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        row.as_ref().map(hist_entry).transpose()
    }

    /// Delete a resource, leaving a tombstone in history.
    ///
    /// Returns the tombstone's version, or `None` if there was nothing to
    /// delete. The base row goes, cascading to its children; history does
    /// not, because it has no foreign key to the base table — a deletion
    /// that erased its own evidence would defeat the audit trail.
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
        criteria: Option<&Criteria>,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, StoreError> {
        if names_nothing(id) {
            check_expected(None, 0, expected)?;
            return Ok(None);
        }
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = quote_ident(&rm.base_table().name);
        let (s, hist) = self.hist_target(rtype)?;

        let mut conn = self.pool.get().await.map_err(pool_err)?;
        begin_write(&mut conn, &s, &base, id, criteria).await?;

        let done = self
            .delete_in_tx(&mut conn, &s, &base, &hist, id, expected, audit)
            .await;
        finish(&mut conn, done).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn delete_in_tx(
        &self,
        conn: &mut pool::Connection,
        s: &str,
        base: &str,
        hist: &str,
        id: &str,
        expected: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, StoreError> {
        let Locked {
            version_id,
            last_updated,
            prev_256,
            prev_3,
            live,
        } = lock_versions(conn, s, base, hist, id).await?;
        let ts = last_updated.as_str();
        check_expected(live, version_id - 1, expected)?;
        if live.is_none() {
            return Ok(None);
        }

        conn.execute(format!("DELETE FROM {s}.{base} WHERE [id] = @P1"), &[&id])
            .await
            .map_err(db_err)?;

        // No resource in the pre-image: there is nothing to commit to, but a
        // tombstone still extends the chain.
        let pre = crate::chain::preimage(id, version_id, ts, "D", None, audit.into());
        let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
        let row_mac = self
            .keys
            .signing()
            .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

        let cols = [
            "[id]",
            "[version_id]",
            "[last_updated]",
            "[op]",
            "[actor]",
            "[actor_source]",
            "[client]",
            "[request_id]",
            "[reason]",
            "[prev_hash]",
            "[row_hash]",
            "[prev_hash_sha3]",
            "[row_hash_sha3]",
            "[row_mac]",
        ]
        .map(String::from)
        .to_vec();
        let vals = vec![
            Bound::Str(Some(id.to_string())),
            Bound::I64(Some(version_id)),
            Bound::Str(Some(ts.to_string())),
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
        insert_row(conn, s, hist, &cols, &vals).await?;

        Ok(Some(version_id))
    }

    /// Recompute every history chain and report what does not match.
    ///
    /// An empty result is the claim "nothing in history has been altered
    /// since it was written". Rows predating the chain columns have no
    /// stored hash and are skipped rather than reported: calling them breaks
    /// would train an operator to ignore the report.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn verify_audit(&self) -> Result<Vec<crate::ChainBreak>, StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let (breaks, _) = Self::verify_audit_in(&mut conn, &self.map, &self.keys).await?;
        Ok(breaks)
    }

    /// The breaks found, and how many rows' tags got each verdict.
    async fn verify_audit_in(
        conn: &mut pool::Connection,
        map: &fhir_mssql_map::model::RelMap,
        keys: &crate::chain::KeyRing,
    ) -> Result<(Vec<crate::ChainBreak>, crate::chain::MacCounts), StoreError> {
        use fhir_mssql_map::model::TableKind;
        let s = quote_ident(&map.schema);
        let mut breaks = Vec::new();
        let mut counts = crate::chain::MacCounts::default();

        // Counter-signatures up front: one small table for the whole schema,
        // and querying it per history row would make a linear walk
        // quadratic.
        let mut countersigns: std::collections::HashMap<(String, String, i64), String> =
            std::collections::HashMap::new();
        let cs_table = qualified(&map.schema, "fhir_mssql_countersign");
        let cs = conn
            .query(
                format!(
                    "SELECT [rtype],[id],[version_id],[row_mac] FROM {cs_table} ORDER BY [seq] ASC"
                ),
                &[],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        for r in &cs {
            let rtype: &str = col(r, 0, "rtype")?;
            let id: &str = col(r, 1, "id")?;
            let version_id: i64 = col(r, 2, "version_id")?;
            let row_mac: &str = col(r, 3, "row_mac")?;
            countersigns.insert(
                (rtype.to_string(), id.to_string(), version_id),
                row_mac.to_string(),
            );
        }

        for rm in map.resources.values() {
            let Some((_, t)) = rm.find_table(TableKind::History) else {
                continue;
            };
            let hist = quote_ident(&t.name);
            let rows = conn
                .query(
                    format!(
                        "SELECT [id],[version_id],[last_updated],[op],[resource],[actor],\
                                [prev_hash],[row_hash],[prev_hash_sha3],[row_hash_sha3],[row_mac],\
                                [actor_source],[client],[request_id],[reason] \
                         FROM {s}.{hist} ORDER BY [id], [version_id]"
                    ),
                    &[],
                )
                .await
                .map_err(db_err)?
                .into_first_result()
                .await
                .map_err(db_err)?;

            let mut verifier = crate::chain::ChainVerifier::new(keys);
            for r in &rows {
                let id: &str = col(r, 0, "id")?;
                let version_id: i64 = col(r, 1, "version_id")?;
                // `DATETIME2(6)`, not `NVARCHAR` — see `hist_entry`. The
                // reformatted string MUST reproduce exactly what `put`/
                // `delete` wrote into the chain pre-image (`utc_micros`'s
                // `%Y-%m-%dT%H:%M:%S.ffffff`), or every row's chain fails to
                // verify against itself.
                let last_updated = fmt_micros(&col::<jiff::civil::DateTime>(r, 2, "last_updated")?);
                let op: &str = col(r, 3, "op")?;
                let resource: Option<&str> = col_opt(r, 4, "resource")?;
                let actor: &str = col(r, 5, "actor")?;
                let stored_prev_256: Option<&[u8]> = col_opt(r, 6, "prev_hash")?;
                let stored_row_256: Option<&[u8]> = col_opt(r, 7, "row_hash")?;
                let stored_prev_3: Option<&[u8]> = col_opt(r, 8, "prev_hash_sha3")?;
                let stored_row_3: Option<&[u8]> = col_opt(r, 9, "row_hash_sha3")?;
                let row_mac: Option<&str> = col_opt(r, 10, "row_mac")?;
                let actor_source: Option<&str> = col_opt(r, 11, "actor_source")?;
                let client: Option<&str> = col_opt(r, 12, "client")?;
                let request_id: Option<&str> = col_opt(r, 13, "request_id")?;
                let reason: Option<&str> = col_opt(r, 14, "reason")?;

                let countersign = countersigns
                    .get(&(rm.name.clone(), id.to_string(), version_id))
                    .map(String::as_str);
                let verdict = verifier.check_row(
                    &crate::chain::AuditRow {
                        rtype: &rm.name,
                        id,
                        version_id,
                        last_updated: &last_updated,
                        op,
                        resource,
                        by: crate::chain::Envelope {
                            actor,
                            actor_source,
                            client,
                            request_id,
                            reason,
                        },
                        prev_sha256: stored_prev_256,
                        row_sha256: stored_row_256,
                        prev_sha3: stored_prev_3,
                        row_sha3: stored_row_3,
                        row_mac,
                        countersign,
                    },
                    &mut breaks,
                );
                counts.record(&verdict);
                log_mac_warning(&rm.name, id, version_id, verdict);
            }
        }
        Ok((breaks, counts))
    }

    /// Single cryptographic summary of every resource chain tip (`M3.16c`).
    ///
    /// Reads inside a `SNAPSHOT` transaction, hashes `(resource type, id,
    /// latest version, row_hash, row_hash_sha3)` sorted by resource type then
    /// `id`, and resets connection isolation before returning the pooled
    /// connection.
    ///
    /// # Errors
    /// On a database failure or count overflow.
    pub async fn chain_witness(&self) -> Result<String, StoreError> {
        use fhir_mssql_map::model::TableKind;
        use sha2::{Digest as _, Sha256};

        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        begin_snapshot(&mut conn).await?;

        let work: Result<(u64, [u8; 32]), StoreError> = async {
            let mut acc = Sha256::new();
            let mut chains = 0u64;
            for rm in self.map.resources.values() {
                let Some((_, t)) = rm.find_table(TableKind::History) else {
                    continue;
                };
                let hist = quote_ident(&t.name);
                let rows = conn
                    .query(
                        format!(
                            "SELECT h.[id], h.[version_id], h.[row_hash], h.[row_hash_sha3] \
                             FROM {s}.{hist} h \
                             WHERE h.[version_id] = ( \
                                 SELECT MAX(h2.[version_id]) FROM {s}.{hist} h2 WHERE h2.[id] = h.[id] \
                             ) \
                             ORDER BY h.[id] ASC"
                        ),
                        &[],
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in &rows {
                    let id: &str = col(r, 0, "id")?;
                    let version: i64 = col(r, 1, "version_id")?;
                    let h256: Option<&[u8]> = col_opt(r, 2, "row_hash")?;
                    let h3: Option<&[u8]> = col_opt(r, 3, "row_hash_sha3")?;
                    acc.update(rm.name.as_bytes());
                    acc.update(b"|");
                    acc.update(id.as_bytes());
                    acc.update(b"|");
                    acc.update(version.to_string().as_bytes());
                    acc.update(b"|");
                    acc.update(h256.unwrap_or(&[]));
                    acc.update(b"|");
                    acc.update(h3.unwrap_or(&[]));
                    acc.update(b"\n");
                    chains = chains
                        .checked_add(1)
                        .ok_or_else(|| StoreError::Other("chain witness count overflow".into()))?;
                }
            }
            let digest: [u8; 32] = acc.finalize().into();
            Ok((chains, digest))
        }
        .await;

        end_snapshot(&mut conn).await;

        let (chains, digest) = work?;
        let body = format!("{chains}:{}", hex_encode(&digest));
        Ok(match self.keys.signing() {
            Some(k) => crate::chain::mac(k, None, body.as_bytes()),
            None => body,
        })
    }

    /// Counter-sign every history row under the current signing key (`M3.16d`),
    /// returning how many rows were signed.
    ///
    /// Verification and counter-signing share one `SNAPSHOT` transaction, so
    /// the rows signed are exactly the rows verified. If any chain fails
    /// verification, or `policy` does not accept the rows no held key vouches
    /// for, nothing is counter-signed. Counter-signatures are written to
    /// `fhir_mssql_countersign` without touching historical `row_mac` tags.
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
        use fhir_mssql_map::model::TableKind;

        let Some(signing_key) = self.keys.signing().cloned() else {
            return Err(StoreError::Other("re-signing needs a signing key".into()));
        };

        let s = quote_ident(&self.map.schema);
        let cs_table = qualified(&self.map.schema, "fhir_mssql_countersign");
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        begin_snapshot(&mut conn).await?;

        let work: Result<u64, StoreError> = async {
            let (breaks, counts) =
                Self::verify_audit_in(&mut conn, &self.map, &self.keys).await?;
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
            for rm in self.map.resources.values() {
                let Some((_, t)) = rm.find_table(TableKind::History) else {
                    continue;
                };
                let hist = quote_ident(&t.name);
                let rows = conn
                    .query(
                        format!(
                            "SELECT [id], [version_id], [last_updated], [op], [resource], \
                                    [actor], [prev_hash], [actor_source], [client], \
                                    [request_id], [reason] \
                             FROM {s}.{hist} ORDER BY [id], [version_id]"
                        ),
                        &[],
                    )
                    .await
                    .map_err(db_err)?
                    .into_first_result()
                    .await
                    .map_err(db_err)?;
                for r in &rows {
                    let id: &str = col(r, 0, "id")?;
                    let version_id: i64 = col(r, 1, "version_id")?;
                    let ts = fmt_micros(&col::<jiff::civil::DateTime>(r, 2, "last_updated")?);
                    let op: &str = col(r, 3, "op")?;
                    let resource: Option<&str> = col_opt(r, 4, "resource")?;
                    let row_actor: &str = col(r, 5, "actor")?;
                    let prev_256: Option<&[u8]> = col_opt(r, 6, "prev_hash")?;
                    let by = crate::chain::Envelope {
                        actor: row_actor,
                        actor_source: col_opt(r, 7, "actor_source")?,
                        client: col_opt(r, 8, "client")?,
                        request_id: col_opt(r, 9, "request_id")?,
                        reason: col_opt(r, 10, "reason")?,
                    };
                    let pre = crate::chain::preimage(id, version_id, &ts, op, resource, by);
                    let tag = crate::chain::mac(&signing_key, prev_256, &pre);
                    let binds = [
                        Bound::Str(Some(rm.name.clone())),
                        Bound::Str(Some(id.to_string())),
                        Bound::I64(Some(version_id)),
                        Bound::Str(Some(tag)),
                        Bound::Str(Some(audit.actor.clone())),
                        Bound::Str(Some(reason.to_string())),
                    ];
                    let params: Vec<&dyn mssql_driver::ToSql> =
                        binds.iter().map(|b| b as &dyn mssql_driver::ToSql).collect();
                    conn.execute(
                        format!(
                            "INSERT INTO {cs_table} \
                               ([rtype], [id], [version_id], [row_mac], [actor], [reason]) \
                             SELECT @P1, @P2, @P3, @P4, @P5, @P6 \
                             WHERE NOT EXISTS ( \
                                 SELECT 1 FROM {cs_table} \
                                 WHERE [rtype] = @P1 AND [id] = @P2 \
                                   AND [version_id] = @P3 AND [row_mac] = @P4 \
                             )"
                        ),
                        &params,
                    )
                    .await
                    .map_err(db_err)?;
                    total = total.checked_add(1).ok_or_else(|| {
                        StoreError::Other("countersign row count overflow".into())
                    })?;
                }
            }
            Ok(total)
        }
        .await;

        let done = finish(&mut conn, work).await;
        end_snapshot(&mut conn).await;
        let total = done?;

        tracing::warn!(
            key_id = signing_key.id(),
            actor = %audit.actor,
            %reason,
            rows = total,
            "counter-signed history under a new key"
        );
        // The checkpoint takes its own connection: holding this one would
        // starve a pool that is at its limit.
        drop(conn);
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
        if names_nothing(id) {
            return Err(unusable_id());
        }
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = quote_ident(&rm.base_table().name);
        let (s, hist) = self.hist_target(rtype)?;
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.simple_query("BEGIN TRANSACTION")
            .await
            .map_err(db_err)?;

        let result = async {
            // H5.4b: no version can be written between here and the commit.
            // The chain tip is read before erasing, so the tombstone links to
            // the terminated chain and advances `version_id` monotonically.
            let Locked {
                version_id: tomb_version,
                last_updated: ts,
                prev_256: prev_hash,
                prev_3: prev_sha3,
                live,
            } = lock_versions(&mut conn, &s, &base, &hist, id).await?;

            // Counted before the delete, from `COUNT(*)`, rather than trusted
            // from `execute().total()` after it. The `M3.17` trigger below is
            // `INSTEAD OF DELETE` and issues its own nested `DELETE` inside
            // itself; running this live showed `total()` reporting **6** for
            // 3 actual history rows — SQL Server counts the outer statement's
            // rowcount and the trigger's own nested statement separately, and
            // `ExecuteResult::total()` sums every `DONE` token in the batch.
            // A row count is exactly the kind of number `W16.10` requires be
            // trustworthy, so it is not taken from a value that this store's
            // own trigger design makes ambiguous.
            let erased_row = conn
                .query(
                    format!("SELECT COUNT(*) FROM {s}.{hist} WHERE [id] = @P1 AND [op] <> 'P'"),
                    &[&id],
                )
                .await
                .map_err(db_err)?
                .into_row()
                .await
                .map_err(db_err)?;
            let versions_erased = u64::try_from(count_of(erased_row, "erased version count")?)
                .map_err(|_| StoreError::Other("erased version count is negative".into()))?;
            let existed = live.is_some() || versions_erased > 0;
            if !existed {
                return Ok::<_, StoreError>(crate::PurgeReport {
                    versions_erased: 0,
                    existed: false,
                });
            }

            // The `M3.17` append-only trigger's escape hatch (`ddl.rs`,
            // `append_only_triggers`): `SESSION_CONTEXT` is connection-scoped,
            // not transaction-scoped, so on a *pooled* connection it MUST be
            // cleared again before this connection can be trusted for another
            // caller's ordinary `DELETE` — set immediately before the delete
            // it authorises, cleared in every exit path below, never assumed
            // to reset itself.
            conn.simple_query(
                "EXEC sp_set_session_context @key = N'fhir_mssql_erasure', @value = N'on'",
            )
            .await
            .map_err(db_err)?;

            // M3.18a: earlier tombstones stay.
            conn.execute(
                format!("DELETE FROM {s}.{hist} WHERE [id] = @P1 AND [op] <> 'P'"),
                &[&id],
            )
            .await
            .map_err(db_err)?;

            conn.simple_query(
                "EXEC sp_set_session_context @key = N'fhir_mssql_erasure', @value = NULL",
            )
            .await
            .map_err(db_err)?;

            // M3.18: whatever was read above, no current row outlives an erasure.
            conn.execute(format!("DELETE FROM {s}.{base} WHERE [id] = @P1"), &[&id])
                .await
                .map_err(db_err)?;

            let pre = crate::chain::preimage(id, tomb_version, &ts, "P", None, audit.into());
            let (row_hash, row_sha3) =
                crate::chain::link(prev_hash.as_deref(), prev_sha3.as_deref(), &pre);
            let row_mac = self
                .keys
                .signing()
                .map(|k| crate::chain::mac(k, prev_hash.as_deref(), &pre));

            let cols = [
                "[id]",
                "[version_id]",
                "[last_updated]",
                "[op]",
                "[actor]",
                "[actor_source]",
                "[client]",
                "[request_id]",
                "[reason]",
                "[prev_hash]",
                "[row_hash]",
                "[prev_hash_sha3]",
                "[row_hash_sha3]",
                "[row_mac]",
            ]
            .map(String::from)
            .to_vec();
            let vals = vec![
                Bound::Str(Some(id.to_string())),
                Bound::I64(Some(tomb_version)),
                Bound::Str(Some(ts)),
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
            insert_row(&mut conn, &s, &hist, &cols, &vals).await?;

            Ok::<_, StoreError>(crate::PurgeReport {
                versions_erased,
                existed,
            })
        }
        .await;

        let outcome = match result {
            Ok(report) => {
                conn.simple_query("COMMIT TRANSACTION")
                    .await
                    .map_err(db_err)?;
                Ok(report)
            }
            Err(e) => {
                let _ = conn.simple_query("ROLLBACK TRANSACTION").await;
                Err(e)
            }
        };

        // Belt and suspenders on the inline clear above: if any statement
        // between setting the flag and clearing it failed, the inline clear
        // was skipped and this connection would go back to the pool armed to
        // let an unrelated caller's ordinary `DELETE` through. Best-effort —
        // if the connection is unusable there is nothing left to protect.
        let _ = conn
            .simple_query("EXEC sp_set_session_context @key = N'fhir_mssql_erasure', @value = NULL")
            .await;

        // The witness takes its own connection: holding this one would starve a
        // pool that is at its limit.
        drop(conn);
        let report = outcome?;
        // M3.16c: a witness right after a sanctioned erasure. Not a full
        // checkpoint: verifying all history for one erasure is out of proportion.
        if report.existed {
            // The type and a count only: an id and a free-text reason can
            // identify a person (`A7.11`, `O10.2`).
            tracing::warn!(
                rtype,
                versions = report.versions_erased,
                "erased a resource and its history (GDPR Art. 17)"
            );
            self.emit_witness("after-purge").await;
        }
        Ok(report)
    }

    /// Record one disclosure: who saw what, and what they were told (`PR12.5`).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn log_access(&self, rec: &crate::AccessRecord) -> Result<(), StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let s = quote_ident(&self.map.schema);
        insert_access(&mut conn, &s, rec).await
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let s = quote_ident(&self.map.schema);
        conn.simple_query("BEGIN TRANSACTION")
            .await
            .map_err(db_err)?;
        let mut done = Ok(());
        for rec in recs {
            done = insert_access(&mut conn, &s, rec).await;
            if done.is_err() {
                break;
            }
        }
        finish(&mut conn, done).await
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let log = qualified(&self.map.schema, "fhir_mssql_access_log");
        let rows = conn
            .query(
                format!(
                    "SELECT [request_id], [actor], [actor_source], [client], [interaction], \
                            [rtype], [id], [version_id], [outcome], [result_count], [reason] \
                     FROM {log} WHERE [rtype] = @P1 AND [id] = @P2 ORDER BY [seq] DESC"
                ),
                &[&rtype, &id],
            )
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        let text = |r: &Row, idx: usize, name: &str| {
            col_opt::<&str>(r, idx, name).map(|v| v.map(str::to_string))
        };
        rows.iter()
            .map(|r| {
                Ok(crate::AccessRecord {
                    audit: crate::Audit {
                        request_id: text(r, 0, "request_id")?,
                        actor: col::<&str>(r, 1, "actor")?.to_string(),
                        actor_source: text(r, 2, "actor_source")?,
                        client: text(r, 3, "client")?,
                        reason: text(r, 10, "reason")?,
                    },
                    interaction: col::<&str>(r, 4, "interaction")?.to_string(),
                    rtype: text(r, 5, "rtype")?,
                    id: text(r, 6, "id")?,
                    version_id: col_opt(r, 7, "version_id")?,
                    outcome: col::<&str>(r, 8, "outcome")?.to_string(),
                    result_count: col_opt(r, 9, "result_count")?,
                })
            })
            .collect()
    }

    /// Row count of the access log. Test/dev convenience.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn access_log_len(&self) -> Result<i64, StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let log = qualified(&self.map.schema, "fhir_mssql_access_log");
        let row = conn
            .query(format!("SELECT COUNT(*) FROM {log}"), &[])
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        Ok(count_of(row, "access log count")?.into())
    }

    /// How many tables this store's schema currently has. Test/dev
    /// convenience, for asserting `init` actually built something rather
    /// than merely returning a statement count.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn table_count(&self) -> Result<usize, StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let row = conn
            .query(
                "SELECT COUNT(*) FROM sys.tables t JOIN sys.schemas s \
                 ON s.schema_id = t.schema_id WHERE s.name = @P1",
                &[&self.map.schema.as_str()],
            )
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        count_usize(row, "sys count")
    }

    /// How many triggers this store's schema currently has — the enforcement
    /// behind `M3.17`, counted separately from `table_count` because a schema
    /// with its tables but not its triggers looks healthy while guaranteeing
    /// nothing.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn trigger_count(&self) -> Result<usize, StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let row = conn
            .query(
                "SELECT COUNT(*) FROM sys.triggers tr \
                 JOIN sys.tables t ON t.object_id = tr.parent_id \
                 JOIN sys.schemas s ON s.schema_id = t.schema_id \
                 WHERE s.name = @P1",
                &[&self.map.schema.as_str()],
            )
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        count_usize(row, "sys count")
    }

    /// Run arbitrary SQL against this store's pool. Test/dev convenience —
    /// tampering with history to prove `verify_audit` catches it, or probing
    /// the append-only trigger directly, needs a way in that is not one of
    /// this store's own guarded methods.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn exec_raw(&self, sql: &str) -> Result<(), StoreError> {
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.simple_query(sql).await.map_err(db_err)?;
        Ok(())
    }
}

// --------------------------------------------------------------------- search

impl MsSqlStore {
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
        sort: &[crate::mssql_search::SortKey],
        want_total: bool,
    ) -> Result<crate::SearchOutcome, StoreError> {
        self.search_page(rtype, params, count, offset, sort, want_total, None)
            .await
    }

    /// A page, with an optional keyset cursor.
    ///
    /// `after_id` narrows only the page query, never the count: a `_total`
    /// that shrank as a caller paged would make paging impossible to drive.
    ///
    /// Values are bound, never interpolated — the invariant this store's
    /// binding tests protect. Every `@Pn` in the compiled text corresponds
    /// positionally to `q.binds`, so the two are always converted and passed
    /// together.
    ///
    /// # Errors
    /// If the resource type or a search parameter is unsupported, or on a
    /// database failure.
    ///
    /// The cursor is accepted only with no sort, `_id` or `-_id` (`P6.3a`).
    fn search_bound(b: &crate::mssql_search::Bind) -> Bound {
        match b {
            crate::mssql_search::Bind::Str(s) => Bound::Str(Some(s.clone())),
            crate::mssql_search::Bind::Bytes(bytes) => Bound::Bytes(Some(bytes.clone())),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::mssql_search::SortKey],
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<crate::SearchOutcome, StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let q = crate::mssql_search::build_search_sql(
            &self.map, rm, params, count, offset, sort, after_id,
        )?;
        let mut conn = self.pool.get().await.map_err(pool_err)?;

        // R4.5a: one snapshot for the count and the page, as in `get`.
        begin_snapshot(&mut conn).await?;
        // Wrapped, so that a failure still reaches the rollback and the reset:
        // the connection is pooled.
        let result: Result<crate::SearchOutcome, StoreError> = async {
            let total = if want_total {
                let binds: Vec<Bound> = q
                    .binds
                    .iter()
                    .take(q.count_binds)
                    .map(Self::search_bound)
                    .collect();
                let params: Vec<&dyn mssql_driver::ToSql> = binds
                    .iter()
                    .map(|b| b as &dyn mssql_driver::ToSql)
                    .collect();
                let row = conn
                    .query(&q.count_sql, &params)
                    .await
                    .map_err(|e| StoreError::Other(format!("count: {e}\n{}", q.count_sql)))?
                    .into_row()
                    .await
                    .map_err(|e| StoreError::Other(format!("count: {e}\n{}", q.count_sql)))?;
                row.and_then(|r| r.get::<i32, _>(0)).map(i64::from)
            } else {
                None
            };

            let binds: Vec<Bound> = q.binds.iter().map(Self::search_bound).collect();
            let params: Vec<&dyn mssql_driver::ToSql> = binds
                .iter()
                .map(|b| b as &dyn mssql_driver::ToSql)
                .collect();
            let rows = conn
                .query(&q.sql, &params)
                .await
                .map_err(|e| StoreError::Other(format!("search: {e}\n{}", q.sql)))?
                .into_first_result()
                .await
                .map_err(|e| StoreError::Other(format!("search: {e}\n{}", q.sql)))?;
            let ids: Vec<String> = rows
                .iter()
                .map(|r| col::<&str>(r, 0, "id").map(str::to_string))
                .collect::<Result<_, _>>()?;
            Ok(crate::SearchOutcome { ids, total })
        }
        .await;
        end_snapshot(&mut conn).await;
        result
    }
}

/// Verify one row's keyed tag, recording a finding only when the tag is
/// present and wrong.
///
/// - **Absent** — written unkeyed. Not a finding.
/// - **Unverifiable** — signed under a key this process does not hold. A
///   warning, never a break: "I cannot check this" and "this was altered"
///   are different claims, and conflating them makes the report useless.
/// - **Mismatch** — a finding, and it stays one even if a counter-signature
///   vouches for the row, or re-signing would be a way to bless forged
///   history.
///
/// Found missing entirely by running the concurrency-suite tamper test live:
/// `verify_audit` reported the `sha256`/`sha3-256` breaks from a tampered
/// `actor` column but never the `hmac-sha256` one, because nothing here ever
/// read `[row_mac]` back — the column was written on every insert and never
/// checked.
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

/// `%Y-%m-%dT%H:%M:%S.ffffff` — fixed six fractional digits, matching what
/// `utc_micros` writes into the audit-chain pre-image.
fn fmt_micros(d: &jiff::civil::DateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}",
        d.year(),
        d.month(),
        d.day(),
        d.hour(),
        d.minute(),
        d.second(),
        d.subsec_nanosecond() / 1_000
    )
}

fn hist_entry(r: &Row) -> Result<crate::HistEntry, StoreError> {
    let version_id: i64 = col(r, 0, "version_id")?;
    // `[last_updated]` is `DATETIME2(6)`, not `NVARCHAR` — the same class of
    // bug `cell_text` exists to avoid, caught here by running this against a
    // live server: the very first `history()` call panicked with `Row::get`
    // trying to interpret a `DateTime2` as a `String`.
    let last_updated = fmt_micros(&col::<jiff::civil::DateTime>(r, 1, "last_updated")?);
    let op: &str = col(r, 2, "op")?;
    let raw: Option<&str> = col_opt(r, 3, "resource")?;
    let resource = match raw {
        Some(t) => Some(
            serde_json::from_str(t)
                .map_err(|e| StoreError::Other(format!("history {version_id}: {e}")))?,
        ),
        None => None,
    };
    Ok(crate::HistEntry {
        version_id,
        last_updated,
        op: op_char(op)?,
        resource,
    })
}

/// A value ready to bind, independent of `mssql`'s borrowed `ToSql`
/// lifetime — needed because rows are built up in owned `Vec<Bound>` before
/// the statement that consumes them exists.
enum Bound {
    Str(Option<String>),
    I64(Option<i64>),
    Bool(Option<bool>),
    Bytes(Option<Vec<u8>>),
}

impl Bound {
    fn as_column_data(&self) -> ColumnData<'_> {
        match self {
            // A NULL still carries its target SQL type: SQL Server rejects an
            // NVARCHAR-typed NULL parameter bound against a VARBINARY column
            // with "Implicit conversion ... is not allowed" even though the
            // value itself is NULL. Found by running `put()` against a live
            // server on the very first insert — every history row's first
            // version has no previous hash, so `prev_hash` is always NULL on
            // a create, and a single untyped `Bound::Null` failed every one.
            Bound::Str(s) => ColumnData::String(s.as_deref().map(Into::into)),
            Bound::I64(i) => ColumnData::I64(*i),
            Bound::Bool(b) => ColumnData::Bit(*b),
            Bound::Bytes(b) => ColumnData::Binary(b.as_deref().map(Into::into)),
        }
    }
}

/// The correctly-typed NULL for an arbitrary data column, chosen the same way
/// `col_sql` chose its physical type. Needed because an element table's
/// columns are heterogeneous and this function does not know which one it is
/// filling in until the caller tells it.
fn null_for_ty(ty: ColTy) -> Bound {
    match ty {
        ColTy::Bool => Bound::Bool(None),
        ColTy::Int | ColTy::BigInt => Bound::I64(None),
        ColTy::Digest => Bound::Bytes(None),
        ColTy::Numeric
        | ColTy::Text
        | ColTy::TextC
        | ColTy::TextIdx
        | ColTy::Date
        | ColTy::Timestamptz
        | ColTy::Jsonb => Bound::Str(None),
    }
}

impl mssql_driver::ToSql for Bound {
    fn to_sql(&self) -> ColumnData<'_> {
        self.as_column_data()
    }
}

/// One row of the access log, on the caller's connection. `s` is the quoted
/// schema name.
async fn insert_access(
    conn: &mut pool::Connection,
    s: &str,
    rec: &crate::AccessRecord,
) -> Result<(), StoreError> {
    let cols = [
        "[ts]",
        "[request_id]",
        "[actor]",
        "[actor_source]",
        "[client]",
        "[interaction]",
        "[rtype]",
        "[id]",
        "[version_id]",
        "[outcome]",
        "[result_count]",
        "[reason]",
    ]
    .map(String::from)
    .to_vec();
    let vals = vec![
        Bound::Str(Some(utc_micros(std::time::SystemTime::now()))),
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
    insert_row(conn, s, "[fhir_mssql_access_log]", &cols, &vals)
        .await
        .map_err(|e| StoreError::Other(format!("log_access: {e}")))
}

/// One `INSERT`, one row.
///
/// Not batched into a multi-row `INSERT … VALUES (..), (..), ..` the way the
/// MySQL store batches: `mssql` builds each parameter list against a fixed
/// `@P1..@PN` count per call rather than a query builder, so a variable-width
/// batch needs the SQL string rebuilt per batch size anyway, and one row at a
/// time is the version proven against a live server in the time available.
/// Batching is a performance improvement, not a correctness one — tracked as
/// a gap, not silently assumed.
async fn insert_row(
    conn: &mut pool::Connection,
    schema: &str,
    table: &str,
    cols: &[String],
    vals: &[Bound],
) -> Result<(), StoreError> {
    let marks: Vec<String> = (1..=vals.len()).map(|i| format!("@P{i}")).collect();
    let sql = format!(
        "INSERT INTO {schema}.{table} ({}) VALUES ({})",
        cols.join(", "),
        marks.join(", ")
    );
    let params: Vec<&dyn mssql_driver::ToSql> =
        vals.iter().map(|v| v as &dyn mssql_driver::ToSql).collect();
    conn.execute(sql, &params)
        .await
        .map_err(|e| StoreError::Other(format!("inserting into {table}: {e}")))?;
    Ok(())
}

/// Bind a shredded value against the physical type `col_sql` declared for it.
///
/// `Bool` and `Bytes` are the two variants that are not simply text: `Bool`
/// binds `BIT` natively rather than the `"true"`/`"false"` text image
/// `cell_text` reads back, and `Bytes` is `U4a`'s binary digest, never hex.
/// Everything else — including `Date`/`Ts`, whose columns are physically
/// `DATE`/`DATETIME2(6)` — binds as `NVARCHAR` text and relies on SQL
/// Server's implicit conversion, which is unambiguous for the ISO-8601
/// `T`-separated images `value.rs` produces.
fn sqlval_for_col(ty: ColTy, v: &fhir_mssql_map::shred::SqlVal) -> Bound {
    // The derived folded columns are `NVARCHAR(450)`, and a longer value would
    // fail the whole write (error 2628).
    if matches!(ty, ColTy::TextC | ColTy::TextIdx)
        && let fhir_mssql_map::shred::SqlVal::Text(s) = v
    {
        return Bound::Str(Some(fit_key(s).to_string()));
    }
    sqlval(v)
}

fn sqlval(v: &fhir_mssql_map::shred::SqlVal) -> Bound {
    use fhir_mssql_map::shred::SqlVal;
    match v {
        SqlVal::Bool(b) => Bound::Bool(Some(*b)),
        SqlVal::Int(i) => Bound::I64(Some(*i)),
        // `DATETIME2(6)` rejects trailing `Z` and `±HH:MM` timezone offsets
        // (`Msg 241`); normalize to UTC `YYYY-MM-DDTHH:MM:SS.ffffff`.
        SqlVal::Ts(s) => Bound::Str(Some(
            fhir_store::search::normalize_fhir_ts(s, fhir_store::search::UtcFormat::IsoNoZ)
                .unwrap_or_else(|| s.clone()),
        )),
        SqlVal::Num(s) | SqlVal::Text(s) | SqlVal::Date(s) | SqlVal::Jsonb(s) => {
            Bound::Str(Some(s.clone()))
        }
        SqlVal::Bytes(b) => Bound::Bytes(Some(b.clone())),
    }
}

/// `[a,b,c]`-joined ordinal path, the same text image every port writes
/// (`X15.5`).
fn fmt_ords(ords: &[i16]) -> String {
    ords.iter()
        .map(i16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn parse_ords(s: &str) -> Result<Vec<i16>, StoreError> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|p| {
            p.parse()
                .map_err(|_| StoreError::Other(format!("malformed ords image: {s:?}")))
        })
        .collect()
}

/// Rebuild a leaf value from its `(v_kind, v_text, v_num, v_bool)` columns.
///
/// `v_kind` is NOT NULL; the three value columns are NULL-able but the kind
/// says which one must be present. A kind whose column is NULL, or an unknown
/// kind, is corrupt stored data (RCA-IN-6) and fails the read.
fn leaf_from_cols(
    kind: &str,
    text: Option<String>,
    num: Option<String>,
    b: Option<bool>,
) -> Result<fhir_mssql_map::value::LeafVal, StoreError> {
    use fhir_mssql_map::value::LeafVal;
    let missing = |col: &str| StoreError::Other(format!("leaf kind {kind:?} without {col}"));
    Ok(match kind {
        "s" => LeafVal::Str(text.ok_or_else(|| missing("v_text"))?),
        "n" => LeafVal::Num(num.ok_or_else(|| missing("v_num"))?),
        "b" => LeafVal::Bool(b.ok_or_else(|| missing("v_bool"))?),
        "z" => LeafVal::Null,
        other => return Err(StoreError::Other(format!("unknown leaf kind {other:?}"))),
    })
}

/// `[ords]` on `Ext`/`Deep` is `VARBINARY(255)` (`M14.9`): the same ASCII
/// text image every port writes (`"1,2,3"`), stored as raw bytes rather than
/// as `NVARCHAR` because it sits in the surrogate key alongside genuinely
/// unbounded columns and this engine cannot key an `NVARCHAR(MAX)`.
///
/// Reading it back as `&str` directly panics (`Row::get` on a `Binary`
/// column asking for a `String`); this decodes the raw bytes instead. Not
/// `cell_text`'s hex-render path, which is for an opaque digest — this is
/// text that merely happens to be stored as bytes, and hex-encoding it would
/// silently corrupt every `ords` path on read.
fn ords_bytes_to_str(row: &Row, idx: usize) -> Result<&str, StoreError> {
    let bytes: &[u8] = col(row, idx, "ords")?;
    std::str::from_utf8(bytes)
        .map_err(|_| StoreError::Other(format!("column {idx}: ords image is not valid UTF-8")))
}

/// Render one stored column as the **text image** the shared reconstruction
/// engine expects, given its declared type.
///
/// The shared engine parses every column out of a string; the driver is
/// typed. `NUMBER`/`VARCHAR2`-analogues bind as `NVARCHAR`, so almost
/// everything here is already a string — this exists mainly for `BIT`
/// (`Bool`), where the JSON image (`"true"`/`"false"`) differs from the SQL
/// one.
fn cell_text(row: &Row, idx: usize, ty: ColTy, name: &str) -> Result<Option<String>, StoreError> {
    // `Row::get::<T,_>` panics on a type mismatch — its `try_get` returns
    // `Err`, and `get` is `try_get(..).unwrap()`. This store selects `[ords]`
    // (a `String` column) alongside genuine `DATE`/`DATETIME2` sort columns
    // in the same row, so blindly asking every cell for `&str` panicked on
    // the first date-bearing resource (`DateTime2(None) as a String`). Raw
    // access via `cells()` sidesteps `FromSql` entirely and cannot panic on a
    // type it was not told to expect — the same reasoning as the MySQL
    // store's `as_ref` instead of a typed `get`.
    let bad = || {
        StoreError::Other(format!(
            "column {name}: cannot render as a {ty:?} text image"
        ))
    };
    let data = row
        .cells()
        .nth(idx)
        .map(|(_, d)| d)
        .ok_or_else(|| StoreError::Other(format!("column {name}: index {idx} out of range")))?;
    Ok(match data {
        ColumnData::String(None)
        | ColumnData::I32(None)
        | ColumnData::I64(None)
        | ColumnData::Bit(None)
        | ColumnData::Binary(None)
        | ColumnData::Date(None)
        | ColumnData::DateTime2(None) => None,
        ColumnData::String(Some(s)) => Some(s.to_string()),
        ColumnData::Bit(Some(b)) => Some(if *b { "true" } else { "false" }.to_string()),
        ColumnData::I32(Some(i)) => Some(i.to_string()),
        ColumnData::I64(Some(i)) => Some(i.to_string()),
        ColumnData::Binary(Some(b)) => {
            Some(b.iter().map(|x| format!("{x:02x}")).collect::<String>())
        }
        // Derived sort columns (`_sort`): reconstruction ignores them, but
        // they are selected alongside everything else and still have to
        // render rather than panic. `jiff`'s `Display` for `civil::Date` is
        // already ISO-8601, matching what `value.rs` wrote.
        ColumnData::Date(Some(_)) => row.get::<jiff::civil::Date, _>(idx).map(|d| d.to_string()),
        ColumnData::DateTime2(Some(_)) => row
            .get::<jiff::civil::DateTime, _>(idx)
            .map(|d| fmt_micros(&d)),
        _ => return Err(bad()),
    })
}

/// Deterministic surrogate primary key for `Ext`/`Deep` rows (`M14.12`),
/// matching the MySQL/MariaDB ports' scheme byte-for-byte so the same fixture
/// data produces the same key on every engine that needs one.
#[must_use]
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

/// Write one shredded resource's rows: the base row, the element tables, and
/// the ext / deep / contained spill.
///
/// Factored out of `put_in_tx` for the `O10.4c` re-shred, which must write
/// through a map that is **not** this store's — the resource is reconstructed
/// under the installed old map and written under the new one. Sharing the code
/// means the migration writes rows the same way every ordinary write does,
/// rather than through a second implementation that would have to be trusted
/// separately.
#[allow(clippy::too_many_arguments)]
async fn write_shredded(
    conn: &mut pool::Connection,
    s: &str,
    base: &str,
    rm: &fhir_mssql_map::model::ResourceMap,
    id: &str,
    version_id: i64,
    ts: &str,
    out: &fhir_mssql_map::shred::ShredOut,
) -> Result<(), StoreError> {
    // Base row first: every child has a foreign key to it.
    let mut cols = vec![
        "[id]".to_string(),
        "[version_id]".to_string(),
        "[last_updated]".to_string(),
    ];
    let mut vals: Vec<Bound> = vec![
        Bound::Str(Some(id.to_string())),
        Bound::I64(Some(version_id)),
        Bound::Str(Some(ts.to_string())),
    ];
    let ty_of = |t: &fhir_mssql_map::model::Table, name: &str| {
        t.cols
            .iter()
            .find(|c| c.name == name)
            .map_or(ColTy::Text, |c| c.ty)
    };
    for r in out.rows.iter().filter(|r| r.table == 0) {
        for (name, v) in &r.cols {
            cols.push(quote_ident(name));
            vals.push(sqlval_for_col(ty_of(rm.base_table(), name), v));
        }
    }
    insert_row(conn, s, base, &cols, &vals).await?;

    // Element tables, grouped so each is one insert per row (see the note
    // on `insert_row` about why this is not batched).
    let mut by_table: std::collections::BTreeMap<u32, Vec<&fhir_mssql_map::shred::Row>> =
        std::collections::BTreeMap::new();
    for r in out.rows.iter().filter(|r| r.table != 0) {
        by_table.entry(r.table).or_default().push(r);
    }
    for (ti, rows) in by_table {
        let t = &rm.tables[fhir_mssql_map::model::index(ti)];
        let mut names: Vec<String> = Vec::new();
        for r in &rows {
            for (n, _) in &r.cols {
                if !names.contains(n) {
                    names.push(n.clone());
                }
            }
        }
        // The type each name binds as, so a column absent from a given
        // row (a legitimately null leaf) can still get a NULL of the
        // right SQL type rather than a generic one SQL Server refuses
        // against a non-NVARCHAR column.
        let types: Vec<ColTy> = names.iter().map(|n| ty_of(t, n)).collect();
        let mut cols = vec!["[rid]".to_string(), "[ords]".to_string()];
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
                        .map_or_else(|| null_for_ty(*ty), |(_, v)| sqlval_for_col(*ty, v)),
                );
            }
            insert_row(conn, s, &quote_ident(&t.name), &cols, &vals).await?;
        }
    }

    // Extensions and spill carry the surrogate primary key (M14.12): their
    // natural keys hold unbounded text, which cannot be part of a key on
    // this engine.
    if let Some((_, t)) = rm.find_table(fhir_mssql_map::model::TableKind::Ext) {
        for e in &out.ext {
            let (kind, text, num, b) = e.val.cols();
            let ords = fmt_ords(&e.ords);
            let ext_ord = e.ext_ord.to_string();
            let modifier = u8::from(e.modifier).to_string();
            let key = surrogate_key(&[id, &e.path, &ords, &modifier, &ext_ord, &e.leaf]);
            let mut cols = [
                "[key_hash]",
                "[rid]",
                "[path]",
                "[ords]",
                "[modifier]",
                "[ext_ord]",
                "[url]",
                "[leaf]",
                "[v_kind]",
                "[v_text]",
                "[v_num]",
                "[v_bool]",
            ]
            .map(String::from)
            .to_vec();
            let mut vals = vec![
                Bound::Bytes(Some(key.to_vec())),
                Bound::Str(Some(id.to_string())),
                Bound::Str(Some(e.path.clone())),
                Bound::Bytes(Some(ords.into_bytes())),
                Bound::Bool(Some(e.modifier)),
                Bound::I64(Some(i64::from(e.ext_ord))),
                Bound::Str(e.url.clone()),
                Bound::Str(Some(e.leaf.clone())),
                Bound::Str(Some(kind.to_string())),
                Bound::Str(text.map(str::to_string)),
                Bound::Str(num.map(str::to_string)),
                Bound::Bool(b),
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
                    vals.push(Bound::Str(src.map(|v| folded_key(v).0)));
                }
                if let Some(dig) = &a.digest {
                    cols.push(quote_ident(dig));
                    vals.push(Bound::Bytes(
                        src.map(|v| fhir_mssql_map::fold::digest(v).to_vec()),
                    ));
                }
            }
            insert_row(conn, s, &quote_ident(&t.name), &cols, &vals).await?;
        }
    }

    if let Some((_, t)) = rm.find_table(fhir_mssql_map::model::TableKind::Deep) {
        for d in &out.deep {
            let (kind, text, num, b) = d.val.cols();
            let ords = fmt_ords(&d.ords);
            let key = surrogate_key(&[id, &d.path, &ords, &d.leaf]);
            let mut cols = [
                "[key_hash]",
                "[rid]",
                "[path]",
                "[ords]",
                "[leaf]",
                "[v_kind]",
                "[v_text]",
                "[v_num]",
                "[v_bool]",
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
                Bound::Bool(b),
            ];
            for a in &t.adjunct_cols {
                let src = match a.source.as_str() {
                    "v_text" => text,
                    "leaf" => Some(d.leaf.as_str()),
                    _ => None,
                };
                if let Some(idx) = &a.bounded {
                    cols.push(quote_ident(idx));
                    vals.push(Bound::Str(src.map(|v| folded_key(v).0)));
                }
                if let Some(dig) = &a.digest {
                    cols.push(quote_ident(dig));
                    vals.push(Bound::Bytes(
                        src.map(|v| fhir_mssql_map::fold::digest(v).to_vec()),
                    ));
                }
            }
            insert_row(conn, s, &quote_ident(&t.name), &cols, &vals).await?;
        }
    }

    if let Some((_, t)) = rm.find_table(fhir_mssql_map::model::TableKind::Contained) {
        for (ord, v) in &out.contained {
            let cols = ["[rid]", "[ord]", "[resource]"].map(String::from).to_vec();
            let vals = vec![
                Bound::Str(Some(id.to_string())),
                Bound::I64(Some(i64::from(*ord))),
                Bound::Str(Some(v.to_string())),
            ];
            insert_row(conn, s, &quote_ident(&t.name), &cols, &vals).await?;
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
    fn a_leaf_whose_kind_column_is_null_is_corrupt_not_empty() {
        assert!(leaf_from_cols("s", None, None, None).is_err());
        assert!(leaf_from_cols("n", Some("1".into()), None, None).is_err());
        assert!(leaf_from_cols("b", None, None, None).is_err());
    }

    #[test]
    fn an_unknown_leaf_kind_is_rejected() {
        assert!(leaf_from_cols("q", None, None, None).is_err());
    }

    #[test]
    fn a_well_formed_leaf_round_trips() {
        use fhir_mssql_map::value::LeafVal;
        assert_eq!(
            leaf_from_cols("s", Some("".into()), None, None).unwrap(),
            LeafVal::Str(String::new())
        );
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
    fn a_missing_count_row_is_an_error_not_zero() {
        assert!(count_of(None, "x").is_err());
        assert!(count_usize(None, "x").is_err());
    }

    #[test]
    fn an_empty_history_starts_at_version_one_and_a_tip_increments() {
        assert_eq!(next_version(None).unwrap(), 1);
        assert_eq!(next_version(Some(4)).unwrap(), 5);
        assert!(next_version(Some(i64::MAX)).is_err());
    }

    #[test]
    fn an_op_code_must_be_exactly_one_character() {
        assert_eq!(op_char("U").unwrap(), 'U');
        assert!(op_char("").is_err());
        assert!(op_char("UP").is_err());
    }

    #[tokio::test]
    async fn debug_and_dsn_errors_do_not_show_the_password() {
        let config = mssql_driver::Config::from_ado_string(
            "server=tcp:127.0.0.1,1;user=sa;password=Hunter2-secret;TrustServerCertificate=true",
        )
        .expect("ado");
        let store = MsSqlStore {
            pool: bb8::Pool::builder().build_unchecked(pool::ConnectionManager::new(config)),
            map: Arc::new(RelMap::bundled("r5").expect("bundled r5")),
            keys: crate::chain::KeyRing::default(),
        };
        let shown = format!("{store:?}");
        assert!(!shown.contains("Hunter2"), "{shown}");

        for dsn in [
            "server=tcp:127.0.0.1,notaport;user=sa;password=Hunter2-secret",
            "server=tcp:127.0.0.1,1;user=sa;password='Hunter2-secret",
            "server=tcp:127.0.0.1,1;user=sa;password=Hunter2;-secret",
            "server=tcp:127.0.0.1,1;user=sa;password=Hunter2-secret;encrypt=Hunter2",
        ] {
            let err = pool::connect_pool(dsn, pool::DEFAULT_MAX_CONNECTIONS)
                .await
                .expect_err("malformed")
                .to_string();
            assert!(!err.contains("Hunter2"), "{err}");
        }
    }

    #[tokio::test]
    async fn put_refuses_over_255_byte_ordinal_path_before_sql() {
        let mut map = RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|k, _| k == "QuestionnaireResponse");
        let pool = bb8::Pool::builder()
            .build_unchecked(pool::ConnectionManager::new(mssql_driver::Config::new()));
        let store = MsSqlStore {
            pool,
            map: Arc::new(map),
            keys: crate::chain::KeyRing::default(),
        };
        let children: Vec<_> = (1..=10)
            .map(|n| serde_json::json!({"linkId": format!("c{n}")}))
            .collect();
        let mut item = serde_json::json!({"linkId": "parent", "item": children});
        for lvl in (1..84).rev() {
            item = serde_json::json!({"linkId": format!("l{lvl}"), "item": [item]});
        }
        let doc = serde_json::json!({
            "resourceType": "QuestionnaireResponse",
            "id": "q",
            "status": "completed",
            "questionnaire": "http://example.test/q",
            "item": [item]
        });
        let err = store
            .put(&doc, &crate::Audit::default())
            .await
            .expect_err("256-byte ordinal path must fail before SQL");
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

impl MsSqlStore {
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
        enum Write<'a> {
            Put(Box<PreparedPut<'a>>, Option<i64>),
            Delete {
                base: String,
                hist: String,
                id: &'a str,
            },
        }
        let mut writes = Vec::with_capacity(ops.len());
        let mut ids = std::collections::BTreeSet::new();
        for op in ops {
            writes.push(match op {
                crate::TxOp::Put { resource, expected } => {
                    let write = self.prepare_put(resource)?;
                    ids.insert((write.base.clone(), write.id.clone()));
                    Write::Put(Box::new(write), *expected)
                }
                crate::TxOp::Delete { rtype, id } => {
                    let (_, hist) = self.hist_target(rtype)?;
                    let base = quote_ident(&self.map.resources[rtype].base_table().name);
                    if !names_nothing(id) {
                        ids.insert((base.clone(), id.clone()));
                    }
                    Write::Delete { base, hist, id }
                }
            });
        }
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        conn.simple_query("BEGIN TRANSACTION")
            .await
            .map_err(db_err)?;
        let done = async {
            for (base, id) in &ids {
                lock_id(&mut conn, &s, base, id).await?;
            }
            let mut outcomes = Vec::with_capacity(writes.len());
            for write in &writes {
                outcomes.push(match write {
                    Write::Put(write, expected) => crate::TxOutcome::Put(
                        self.put_in_tx(&mut conn, &s, write, *expected, audit)
                            .await?,
                    ),
                    Write::Delete { id, .. } if names_nothing(id) => {
                        crate::TxOutcome::Delete(false)
                    }
                    Write::Delete { base, hist, id } => {
                        let gone = self
                            .delete_in_tx(&mut conn, &s, base, hist, id, None, audit)
                            .await?;
                        crate::TxOutcome::Delete(gone.is_some())
                    }
                });
            }
            Ok(outcomes)
        }
        .await;
        finish(&mut conn, done).await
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
        if names_nothing(id) {
            return Ok(crate::ResourceStatus::Unknown);
        }
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        let newest = conn
            .query(
                format!(
                    "SELECT TOP (1) [version_id], [op] FROM {s}.{hist} \
                     WHERE [id] = @P1 ORDER BY [version_id] DESC"
                ),
                &[&id],
            )
            .await
            .map_err(db_err)?
            .into_row()
            .await
            .map_err(db_err)?;
        let Some(row) = newest else {
            return Ok(crate::ResourceStatus::Unknown);
        };
        let version = col(&row, 0, "version_id")?;
        status_after(op_char(col(&row, 1, "op")?)?, version)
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
        let targets: Vec<(&str, String)> = match rtype {
            Some(t) => vec![(t, self.hist_target(t)?.1)],
            None => {
                let types = self.map.resources.keys();
                types
                    .map(|t| Ok((t.as_str(), self.hist_target(t)?.1)))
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
        let mut conn = self.pool.get().await.map_err(pool_err)?;
        begin_snapshot(&mut conn).await?;
        let page = history_rows(&mut conn, &s, &targets, count, since.as_deref()).await;
        end_snapshot(&mut conn).await;
        page
    }
}

/// The rows of a history page, inside the caller's snapshot.
async fn history_rows(
    conn: &mut pool::Connection,
    s: &str,
    targets: &[(&str, String)],
    count: i64,
    since: Option<&str>,
) -> Result<Vec<(String, String, crate::HistEntry)>, StoreError> {
    let filter = since.map_or("", |_| "WHERE [last_updated] >= CAST(@P1 AS DATETIME2(6))");
    let page = |hist: &str, bodies: &str, limit: i64| {
        format!(
            "SELECT TOP ({limit}) [version_id], [last_updated]{bodies} FROM {s}.{hist} {filter} \
             ORDER BY [last_updated] DESC, [version_id] DESC, [id] DESC"
        )
    };
    let since: Vec<&dyn mssql_driver::ToSql> = since
        .iter()
        .map(|v| v as &dyn mssql_driver::ToSql)
        .collect();
    // With several tables, their indexes say first how many versions each has on
    // the page: the bodies of the others need not be read.
    let mut wanted = vec![count; targets.len()];
    if targets.len() > 1 {
        let mut newest = Vec::new();
        for (table, (_, hist)) in targets.iter().enumerate() {
            let rows = conn
                .query(page(hist, "", count), &since)
                .await
                .map_err(db_err)?
                .into_first_result()
                .await
                .map_err(db_err)?;
            for r in &rows {
                let at = fmt_micros(&col::<jiff::civil::DateTime>(r, 1, "last_updated")?);
                newest.push((at, col(r, 0, "version_id")?, table));
            }
        }
        wanted = shares(newest, targets.len(), count);
    }
    let mut out = Vec::new();
    for ((rtype, hist), limit) in targets.iter().zip(wanted) {
        if limit == 0 {
            continue;
        }
        let rows = conn
            .query(page(hist, ", [op], [resource], [id]", limit), &since)
            .await
            .map_err(db_err)?
            .into_first_result()
            .await
            .map_err(db_err)?;
        for r in &rows {
            let id: &str = col(r, 4, "id")?;
            let entry =
                hist_entry(r).map_err(|e| StoreError::Other(format!("{rtype}/{id}: {e}")))?;
            out.push(((*rtype).to_string(), id.to_string(), entry));
        }
    }
    out.sort_by(|a, b| {
        (&b.2.last_updated, b.2.version_id).cmp(&(&a.2.last_updated, a.2.version_id))
    });
    Ok(out)
}

// ------------------------------------------------------- conditional writes

impl MsSqlStore {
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
            let none = Criteria::new(&self.map, rtype, criteria, Vec::new())?;
            match self.put_if(resource, Some(0), Some(&none), audit).await {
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
            let one = Criteria::new(&self.map, rtype, criteria, ids)?;
            ids = match self.delete_if(rtype, &id, None, Some(&one), audit).await {
                Ok(_) => return Ok(crate::CondDelete::Deleted),
                Err(e) => one.instead(e)?,
            };
        }
    }
}

#[cfg(test)]
mod since_tests {
    use super::{shares, since_cutoff};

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
