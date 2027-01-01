//! The SQLite store (spec section 14, T64).
//!
//! Built alongside the inherited PostgreSQL store rather than replacing it in
//! one edit. A crate-wide driver swap does not compile until every one of the
//! ~57 call sites is converted, which means no test can run in between; this way
//! each capability is verifiable against a real database as it lands, and the
//! PostgreSQL module is deleted when this one reaches parity.
//!
//! # Differences from the PostgreSQL store that shape this module
//!
//! - **A schema is an attached database** (M14.15). `"{schema}"."{table}"`
//!   survives as a qualified name; `ATTACH` replaces `CREATE SCHEMA`.
//! - **Installation is one transaction** (M14.16). SQLite's DDL is
//!   transactional, so the staged-schema-then-rename dance PostgreSQL needs —
//!   it exists only because single-transaction DDL exhausts PostgreSQL's lock
//!   budget — is not carried over. Install either completes or leaves nothing.
//! - **One writer at a time** (M14.18/M14.19). `BEGIN IMMEDIATE` takes the
//!   write lock up front, which is what `pg_advisory_xact_lock` and
//!   `SELECT … FOR UPDATE` were buying. WAL lets readers continue meanwhile.
//! - **The driver is synchronous.** `rusqlite` blocks, so every call is wrapped
//!   in `spawn_blocking` to keep the async contract the server layer expects.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fhir_sqlite_map::fold::{FOLD_VERSION, fold, stale_fold_marker};
use fhir_sqlite_map::model::{ColTy, RelMap, TableKind};
use rusqlite::{Connection, OptionalExtension as _};

use crate::{StoreError, UpgradeReport};

/// Spec P6.3: `_count` is at most 1000; a history page holds no more entries.
const MAX_HISTORY_PAGE: i64 = 1000;

/// Meta key: which fold wrote the `_norm` values (`L12`). Absent means 1.
const FOLD_VERSION_KEY: &str = "fold_version";

/// Meta key: an upgrade has not finished its backfill (`L13`). Absent means none.
const BACKFILL_PENDING_KEY: &str = "backfill_pending";

/// The most values one statement binds. `SQLITE_MAX_VARIABLE_NUMBER` is 32,766
/// on current builds and 999 on older ones.
const MAX_PARAMS: usize = 900;

/// Render one stored cell as the **text image** the shared reconstruction
/// engine expects, given the column's declared type.
///
/// This exists because SQLite is dynamically typed and the shared engine is
/// not. `reconstruct::prim_json` parses a column out of a `String`, and for a
/// boolean it accepts exactly `"true"`, `"t"`, `"false"`, or `"f"` — the text
/// image PostgreSQL yields. SQLite binds `Bool`, `Int`, and `BigInt` all to
/// `INTEGER` (M14.10), so those columns come back as `ValueRef::Integer` and a
/// bare `r.get::<_, Option<String>>(i)` fails to convert.
///
/// It previously failed *into an `if let Ok(Some(v))`*, which discarded the
/// error and simply left the column out of the row — so every boolean and
/// every integer element vanished from every reconstructed resource, silently.
/// `Patient.active` did not survive a round trip. That is an R4.2 violation,
/// and the silence is an R4.3 one: data the engine cannot render must be an
/// error naming the column, never a quiet omission (audit F-20).
///
/// `Ok(None)` means SQL NULL, which is a legitimately absent element. Every
/// other unrenderable cell is an error.
fn cell_text(
    v: rusqlite::types::ValueRef<'_>,
    ty: ColTy,
    idx: usize,
    name: &str,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::types::ValueRef as V;
    let bad = |v: V<'_>| rusqlite::Error::InvalidColumnType(idx, name.to_string(), v.data_type());
    Ok(match (ty, v) {
        (_, V::Null) => None,

        // The one type whose SQL image differs from its JSON image.
        (ColTy::Bool, V::Integer(i)) => Some(if i == 0 { "false" } else { "true" }.to_string()),
        // Tolerated so a database written by another port's text image, or
        // repaired by hand, still reads. Anything else is a real error.
        (ColTy::Bool, V::Text(t)) => match std::str::from_utf8(t).map_err(|_| bad(v))? {
            s @ ("true" | "t" | "false" | "f") => Some(s.to_string()),
            "1" => Some("true".to_string()),
            "0" => Some("false".to_string()),
            _ => return Err(bad(v)),
        },

        (_, V::Integer(i)) => Some(i.to_string()),
        (_, V::Real(f)) => Some(f.to_string()),
        (_, V::Text(t)) => Some(std::str::from_utf8(t).map_err(|_| bad(v))?.to_string()),
        (_, V::Blob(_)) => return Err(bad(v)),
    })
}

/// The stored image of an `ords` path: `{1,2}`, `{}`, `{-1,3}`.
///
/// Deliberately the same text PostgreSQL wrote for its `smallint[]` column, so
/// a database can still be compared value-for-value against one. The database
/// never orders, subscripts, or unnests this — it only stores it and enforces
/// uniqueness — which is what makes a plain TEXT column sufficient (spec M14.7).
pub(crate) fn fmt_ords(ords: &[i16]) -> String {
    let inner: Vec<String> = ords.iter().map(|o| o.to_string()).collect();
    format!("{{{}}}", inner.join(","))
}

/// Inverse of [`fmt_ords`]. Lenient about surrounding braces and whitespace so
/// a value written by either engine round-trips.
pub(crate) fn parse_ords(s: &str) -> Result<Vec<i16>, StoreError> {
    let trimmed = s.trim();
    let t = trimmed.trim_start_matches('{').trim_end_matches('}');
    if t.is_empty() {
        return Ok(Vec::new());
    }
    t.split(',')
        .map(|x| {
            x.trim()
                .parse::<i16>()
                .map_err(|_| StoreError::Other(format!("bad ords image {s:?}")))
        })
        .collect()
}

/// The newest history row of one id: what the next version links to.
struct ChainTip {
    version_id: i64,
    last_updated: String,
    sha256: Option<Vec<u8>>,
    sha3: Option<Vec<u8>>,
}

/// A handle to one SQLite database file and the map describing its schema.
///
/// Not a pool. SQLite admits a single writer, so a pool of writers would only
/// convert lock contention into `SQLITE_BUSY`; a connection per store, guarded
/// by the engine's own locking, is the honest shape. Read concurrency comes from
/// WAL, not from more connections.
pub struct SqliteStore {
    path: PathBuf,
    map: Arc<RelMap>,
    conn: Arc<tokio::sync::Mutex<Connection>>,
    /// Keys for signing and verifying history rows.
    ///
    /// Held on the store rather than passed per call, matching the PostgreSQL
    /// original. The reason is not symmetry: a signing key that travels as an
    /// argument is one a caller can forget, and a write that silently goes
    /// unsigned is indistinguishable later from one that was never keyed.
    /// Empty by default, which is unkeyed — a weaker mode, and one the store
    /// says out loud rather than implying by omission.
    keys: crate::chain::KeyRing,
}

/// How many SQLite instructions run between two looks at whether a read is still
/// awaited: well under a millisecond's worth.
const ABANDONED_CHECK_STEPS: std::ffi::c_int = 10_000;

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
            .any(|alternative| fold(alternative).is_empty())
    };
    if criteria.is_empty() || criteria.iter().any(|(_, value)| vague(value)) {
        return Err(StoreError::Unsupported(
            "a conditional operation needs criteria, each with a value".into(),
        ));
    }
    Ok(())
}

impl SqliteStore {
    /// Open (creating if absent) the database at `path`.
    ///
    /// The pragmas are not tuning; each one is load-bearing:
    /// - `foreign_keys=ON` — SQLite ignores foreign keys unless asked, and the
    ///   child tables' `ON DELETE CASCADE` is how a resource's rows are removed
    ///   when it is rewritten. Without this, a rewrite silently orphans rows and
    ///   reconstruction later reports them as an ordinal gap.
    /// - `journal_mode=WAL` — readers do not block the writer, which is what
    ///   makes snapshot reads possible at all (M14.19).
    /// - `busy_timeout` — with one writer, a concurrent writer must wait rather
    ///   than fail immediately.
    /// - `synchronous=FULL` — this stores health records with a hash chain; a
    ///   torn write is not an acceptable trade for speed.
    /// - `secure_delete=ON` — deleted content is overwritten, so that an erasure
    ///   does not leave it readable in the file (M3.18, M14.36).
    pub async fn open(path: impl AsRef<Path>, map: Arc<RelMap>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        let p = path.clone();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection, StoreError> {
            if let Some(dir) = p.parent()
                && !dir.as_os_str().is_empty()
            {
                std::fs::create_dir_all(dir).map_err(|e| StoreError::Other(e.to_string()))?;
            }
            let c = Connection::open(&p).store()?;
            configure_connection(c)
        })
        .await
        .map_err(join_err)??;

        Ok(Self {
            path,
            map,
            conn: Arc::new(tokio::sync::Mutex::new(conn)),
            keys: crate::chain::KeyRing::default(),
        })
    }

    /// Attach a key ring for signing and verifying history.
    #[must_use]
    pub fn with_chain_keys(mut self, keys: crate::chain::KeyRing) -> Self {
        self.keys = keys;
        self
    }

    /// The id of the signing key, if this store is keyed.
    #[must_use]
    pub fn chain_key_id(&self) -> Option<String> {
        self.keys.signing().map(|k| k.id().to_string())
    }

    /// Where this store's main database lives.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The schema (FHIR version) name this store's map describes.
    #[must_use]
    pub fn schema(&self) -> &str {
        &self.map.schema
    }

    /// The file backing the attached database for `schema`.
    ///
    /// One file per FHIR version, attached under the version name, so `r3`,
    /// `r4`, and `r5` can be served from one process without their thousands of
    /// identically-named tables colliding (M14.15).
    fn attached_path(&self, schema: &str) -> PathBuf {
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "fhir".to_string());
        self.path.with_file_name(format!("{stem}-{schema}.sqlite"))
    }

    /// Attach this store's schema database, creating the file if needed.
    ///
    /// Idempotent: attaching an already-attached name is not an error worth
    /// surfacing, because `init` and every subsequent call want the same state.
    async fn attach(&self) -> Result<(), StoreError> {
        let schema = self.map.schema.clone();
        let file = self.attached_path(&schema);
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let c = conn.blocking_lock();
            let already: i64 = c
                .query_row(
                    "SELECT count(*) FROM pragma_database_list WHERE name = ?1",
                    [&schema],
                    |r| r.get(0),
                )
                .store()?;
            if already > 0 {
                return Ok(());
            }
            // The name is a schema identifier from the map, not user input, but
            // it is quoted anyway: an unquoted identifier here would be one
            // rename away from a syntax error, and quoting costs nothing.
            c.execute(
                &format!("ATTACH DATABASE ?1 AS \"{}\"", escape_ident(&schema)),
                [file.to_string_lossy().as_ref()],
            )
            .store()?;
            // Detach on failure, or the next call would find the schema
            // attached and use it without WAL.
            if let Err(err) = configure_attached(&c, &schema) {
                c.execute_batch(&format!("DETACH DATABASE \"{}\"", escape_ident(&schema)))
                    .store()?;
                return Err(err);
            }
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// Install the schema, in a single transaction.
    ///
    /// `checksum` is recorded in the meta table so a later run can tell whether
    /// the installed schema was generated from the same map.
    ///
    /// The **map asset itself** is recorded alongside it, gzipped and hex-coded
    /// (`M14.30`). That is what makes [`upgrade`](Self::upgrade) possible: an
    /// upgrade diffs the installed map against the current one, and without a
    /// copy of what was installed there is nothing to diff against — only the
    /// checksum, which says *that* something changed and never *what*.
    ///
    /// Idempotent (`G2.5`): when the schema is already installed from the same
    /// `checksum` this does nothing and returns `0`; when it was installed from
    /// a different one, or when its folded columns are out of date
    /// ([`search_ready`](Self::search_ready)), it refuses, and `upgrade` is the
    /// way forward. Until
    /// 0.6.12 a second call failed on the first `CREATE TABLE` whatever the
    /// checksum (**F-166**).
    /// Because SQLite's DDL is transactional, a failure part-way leaves the
    /// database exactly as it was, which is the guarantee PostgreSQL needed a
    /// staging schema to fake (M14.16).
    pub async fn init(&self, checksum: &str) -> Result<usize, StoreError> {
        // G2.5: installing the same artifact again does nothing, and a schema
        // installed from another artifact is refused before any statement runs.
        if let Some(installed) = self.installed_checksum().await? {
            if installed == checksum {
                // L13: the same map does not make the folded columns current.
                self.search_ready().await?;
                return Ok(0);
            }
            return Err(StoreError::Other(format!(
                "schema {} was installed from a different map (checksum {installed}); refusing",
                self.map.schema
            )));
        }
        self.attach().await?;
        let statements = fhir_sqlite_map::ddl::ddl(&self.map);
        let schema = self.map.schema.clone();
        let checksum = checksum.to_string();
        let asset_hex = map_asset_hex(&self.map)?;
        let version = self.map.fhir_version.as_str().to_string();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<usize, StoreError> {
            let mut c = conn.blocking_lock();
            let tx = c
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .store()?;
            let n = statements.len();
            for s in &statements {
                tx.execute_batch(s).map_err(|e| {
                    // Naming the statement matters: with several thousand of
                    // them, "syntax error" alone is not actionable.
                    StoreError::Other(format!("installing schema: {e}\nstatement was:\n{s}"))
                })?;
            }
            let meta = format!(
                "INSERT INTO \"{}\".\"fhir_sqlite_meta\" (\"key\", \"value\") VALUES (?1, ?2)",
                escape_ident(&schema)
            );
            for (k, v) in [
                ("map_checksum", &checksum),
                ("fhir_version", &version),
                ("map_asset", &asset_hex),
                (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
            ] {
                tx.execute(&meta, rusqlite::params![k, v]).store()?;
            }
            tx.commit().store()?;
            Ok(n)
        })
        .await
        .map_err(join_err)?
    }

    /// Is this schema installed, and does it match `checksum`?
    ///
    /// `Ok(None)` means "not installed", which callers must distinguish from
    /// "installed but stale" — the two need different remedies.
    ///
    /// Asking does not create anything: when the schema's file is not there,
    /// the answer is `Ok(None)` and no file is left behind. A caller that
    /// looks for several versions, as a server does at start, would otherwise
    /// leave an empty database file for each one it did not find.
    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreError> {
        if !self.attached_path(&self.map.schema).exists() {
            return Ok(None);
        }
        self.attach().await?;
        let schema = self.map.schema.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Option<String>, StoreError> {
            let c = conn.blocking_lock();
            let meta = format!("{schema}.fhir_sqlite_meta");
            let exists: i64 = c
                .query_row(
                    &format!(
                        "SELECT count(*) FROM \"{}\".sqlite_master WHERE type='table' AND name='fhir_sqlite_meta'",
                        escape_ident(&schema)
                    ),
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| StoreError::Other(format!("checking {meta}: {e}")))?;
            if exists == 0 {
                return Ok(None);
            }
            let v = c
                .query_row(
                    &format!(
                        "SELECT \"value\" FROM \"{}\".\"fhir_sqlite_meta\" WHERE \"key\" = 'map_checksum'",
                        escape_ident(&schema)
                    ),
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .store()?;
            Ok(v)
        })
        .await
        .map_err(join_err)?
    }

    /// Whether string searches can be trusted (`L13`): the folded columns were
    /// written by the fold this build searches with, and no backfill is left
    /// unfinished. Otherwise rows would silently not be found.
    ///
    /// A server calls this before it serves a schema. [`init`](Self::init) does
    /// when the schema is already installed; [`upgrade`](Self::upgrade) does
    /// not, because it is the remedy.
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
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let guard = conn.blocking_lock();
            let c = guard.unchecked_transaction().store()?;
            let s = escape_ident(&schema);
            if stale_marker_in(&c, &s)?.is_some() {
                return Err(StoreError::Other(format!(
                    "schema {schema}: the folded search columns were written by an earlier \
                     release and would miss names (L13); run `upgrade`"
                )));
            }
            if meta_value(&c, &s, BACKFILL_PENDING_KEY)?.is_some() {
                return Err(StoreError::Other(format!(
                    "schema {schema}: an upgrade stopped before the folded search columns were \
                     filled, so searches would miss rows (L13); run `upgrade` to finish it"
                )));
            }
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// The map the installed schema was generated from (`M14.30`), or `None`
    /// when the schema is not installed or records none.
    ///
    /// [`init`](Self::init) and [`upgrade`](Self::upgrade) write it. A caller
    /// compares it with the map it is about to serve.
    pub async fn installed_map(&self) -> Result<Option<RelMap>, StoreError> {
        if self.installed_checksum().await?.is_none() {
            return Ok(None);
        }
        let schema = escape_ident(&self.map.schema);
        let conn = self.conn.clone();
        let hex = tokio::task::spawn_blocking(move || -> Result<Option<String>, StoreError> {
            conn.blocking_lock()
                .query_row(
                    &format!(
                        "SELECT \"value\" FROM \"{schema}\".\"fhir_sqlite_meta\" \
                         WHERE \"key\" = 'map_asset'"
                    ),
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .store()
        })
        .await
        .map_err(join_err)??;
        let Some(hex) = hex else { return Ok(None) };
        let bytes = crate::chain::hex_decode(&hex)
            .map_err(|_| StoreError::Other("bad hex asset".into()))?;
        RelMap::from_gz_bytes(&bytes)
            .map(Some)
            .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))
    }

    /// Upgrade an installed schema to this store's map: additive changes (new
    /// tables, new columns, new indexes) apply automatically; destructive ones
    /// (dropped tables and columns) require `allow_destructive`. Column type
    /// changes always refuse — those need a manual migration (`O10.4a`, `L12`).
    ///
    /// Mirrors `fhir-postgresql`'s `upgrade`, which was the only one of the six
    /// (audit **F-15**), and differs from it in three places that are SQLite's
    /// doing rather than choices:
    ///
    /// 1. **The whole upgrade is one transaction.** SQLite's DDL is
    ///    transactional and its lock budget is a single writer, so there is no
    ///    reason to chunk as PostgreSQL does — and chunking would be worse: an
    ///    upgrade that fails at chunk 7 of 20 leaves a schema that is neither
    ///    the old one nor the new one. Here it either lands or it does not
    ///    (`M14.31`).
    /// 2. **The audit envelope is diffed, not reconciled.** SQLite has no
    ///    `ADD COLUMN IF NOT EXISTS`, so applying those statements
    ///    unconditionally — which is what PostgreSQL does — fails on the second
    ///    run. They are filtered against `pragma_table_info` first, which is
    ///    what `ddl::history_audit_columns` tells its caller to do.
    /// 3. **`DROP COLUMN` has preconditions.** SQLite refuses to drop a column
    ///    that is indexed, part of the primary key, or named in a trigger. That
    ///    surfaces as a plain `SQLITE_ERROR`, so the message is rewritten to say
    ///    which column and why (`M14.32`).
    ///
    /// The backfill of folded search columns runs last and is part of the
    /// upgrade, not a step afterwards — see [`backfill_norm`](Self::backfill_norm)
    /// for why that is not optional. The transaction records that it is still to
    /// come, so an upgrade that stops before it ends is not mistaken for a
    /// finished one: [`search_ready`](Self::search_ready) refuses until
    /// `upgrade` has been run again.
    ///
    /// It also refolds values an earlier fold wrote (`L12`), and brings the
    /// indexes up to date with this release. Both can be needed when the map,
    /// and so the checksum, has not changed.
    pub async fn upgrade(
        &self,
        checksum: &str,
        allow_destructive: bool,
    ) -> Result<UpgradeReport, StoreError> {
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
    /// under the new one, version and timestamp preserved, no history entry
    /// (a representation change is not a new version), verified
    /// byte-identical before anything is dropped. All inside the same single
    /// transaction as the rest of the upgrade: on SQLite the migration either
    /// lands whole or not at all (`M14.31`).
    pub async fn upgrade_with(
        &self,
        checksum: &str,
        opts: crate::UpgradeOpts,
    ) -> Result<UpgradeReport, StoreError> {
        self.attach().await?;
        let s = self.map.schema.clone();
        let esc = escape_ident(&s);

        // The installed map, or a refusal that says which of the two reasons
        // applies: never installed, or installed before this port recorded the
        // asset. They need different remedies — `init` versus a reload — and a
        // single "cannot upgrade" would hide that.
        let old_hex = {
            let (conn, esc2) = (self.conn.clone(), esc.clone());
            tokio::task::spawn_blocking(move || -> Result<String, StoreError> {
                let c = conn.blocking_lock();
                let exists: i64 = c
                    .query_row(
                        &format!(
                            "SELECT count(*) FROM \"{esc2}\".sqlite_master \
                             WHERE type='table' AND name='fhir_sqlite_meta'"
                        ),
                        [],
                        |r| r.get(0),
                    )
                    .store()?;
                if exists == 0 {
                    return Err(StoreError::Other(format!("schema {esc2} is not installed")));
                }
                c.query_row(
                    &format!(
                        "SELECT \"value\" FROM \"{esc2}\".\"fhir_sqlite_meta\" \
                         WHERE \"key\" = 'map_asset'"
                    ),
                    [],
                    |r| r.get::<_, String>(0),
                )
                // Only a missing row says that it predates upgrades; any other
                // failure is reported as it is.
                .optional()
                .store()?
                .ok_or_else(|| {
                    StoreError::Other(
                        "installed schema predates upgrade support (no stored map asset); \
                         reinstall with `init` to make later upgrades possible"
                            .into(),
                    )
                })
            })
            .await
            .map_err(join_err)??
        };
        let old_map = RelMap::from_gz_bytes(
            &crate::chain::hex_decode(&old_hex)
                .map_err(|_| StoreError::Other("bad hex asset".into()))?,
        )
        .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))?;

        let (adds, destructive) = self.diff_maps(&old_map, &esc)?;
        // O10.4b: a moved column is not a drop. A map change that relocates
        // an element between tables (G2.6a's force-split, F-90) reaches the
        // diff as an ADD plus a DROP, and `allow_destructive` was defined
        // for abandoning data, not relocating it. Refuse a data-bearing
        // move by name, independent of the flag; an empty source proceeds.
        // Checked before the destructive gate: "rerun with
        // --allow-destructive" is the wrong advice for a relocation.
        let moved = old_map.moved_columns(&self.map);
        if !moved.is_empty() && !opts.reshred_moved {
            let (conn, esc2, moved2) = (self.conn.clone(), esc.clone(), moved.clone());
            let data_bearing =
                tokio::task::spawn_blocking(move || -> Result<Vec<String>, StoreError> {
                    let c = conn.blocking_lock();
                    let mut out = Vec::new();
                    for (t, col, nt) in &moved2 {
                        let has: i64 = c
                            .query_row(
                                &format!(
                                    "SELECT EXISTS(SELECT 1 FROM \"{esc2}\".\"{t}\" \
                                     WHERE \"{col}\" IS NOT NULL)"
                                ),
                                [],
                                |r| r.get(0),
                            )
                            .store()?;
                        if has != 0 {
                            out.push(format!("{t}.{col} → {nt}"));
                        }
                    }
                    Ok(out)
                })
                .await
                .map_err(join_err)??;
            if !data_bearing.is_empty() {
                return Err(StoreError::Other(format!(
                    "upgrade refuses {} moved column(s) holding data (O10.4b, F-90): {}. \
                     --allow-destructive does not cover relocation; rerun with \
                     reshred_moved (O10.4c), re-put the affected resource types \
                     through this artifact, or reload",
                    data_bearing.len(),
                    data_bearing.join(", ")
                )));
            }
        }
        if !destructive.is_empty() && !opts.allow_destructive {
            return Err(StoreError::Other(format!(
                "upgrade requires {} destructive change(s); rerun with --allow-destructive \
                 (first: {})",
                destructive.len(),
                destructive.first().expect("non-empty")
            )));
        }

        // Objects the per-resource diff cannot see, because they are not in the
        // relational map: the access log, the erasure flag, and the append-only
        // guards. Every one of these statements carries `IF NOT EXISTS`, so they
        // are *reconciled* — applied every time, counted never, which is what
        // keeps "a re-upgrade reports zero changes" true.
        let mut reconcile = fhir_sqlite_map::ddl::schema_wide_objects(&esc);
        let mut history_tables: Vec<String> = Vec::new();
        for rm in self.map.resources.values() {
            if let Some((_, hist)) = rm.find_table(TableKind::History) {
                reconcile.extend(fhir_sqlite_map::ddl::append_only_triggers(&esc, &hist.name));
                history_tables.push(hist.name.clone());
            }
            reconcile.extend(fhir_sqlite_map::ddl::superseded_indexes(&esc, rm));
        }
        // Compared with the catalogue, not with the old map's: a release can
        // change the indexes while the map stays the same.
        let indexes: Vec<(String, String)> = self
            .map
            .resources
            .values()
            .flat_map(|rm| fhir_sqlite_map::ddl::named_search_indexes(&esc, rm))
            .collect();
        let norm_columns = self.norm_columns();

        let new_hex = map_asset_hex(&self.map)?;
        let (checksum, version) = (
            checksum.to_string(),
            self.map.fhir_version.as_str().to_string(),
        );
        let n_drop = destructive.len();
        let conn = self.conn.clone();
        let esc2 = esc.clone();
        let new_map = std::sync::Arc::clone(&self.map);
        let reshred = opts.reshred_moved;

        let applied = tokio::task::spawn_blocking(move || -> Result<Applied, StoreError> {
            let mut c = conn.blocking_lock();
            let tx = c
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .store()?;
            // Before anything changes: a fold this build does not know is refused.
            let stale = stale_marker_in(&tx, &esc2)?;

            // Adds first: a resource type new in this artifact has no tables
            // until `adds` creates them, and reconciliation would then try to
            // put a trigger on a table that does not exist.
            for stmt in &adds {
                tx.execute_batch(stmt).map_err(|e| {
                    StoreError::Other(format!("upgrade: {e}\nstatement was:\n{stmt}"))
                })?;
            }
            let mut n_add = adds.len();
            let have = index_names(&tx, &esc2)?;
            for (_, stmt) in indexes.iter().filter(|(name, _)| !have.contains(name)) {
                tx.execute_batch(stmt).map_err(|e| {
                    StoreError::Other(format!("upgrade: {e}\nstatement was:\n{stmt}"))
                })?;
                n_add += 1;
            }
            // The audit envelope, filtered to the columns actually missing.
            for table in &history_tables {
                let have = installed_columns(&tx, &esc2, table)?;
                for stmt in fhir_sqlite_map::ddl::history_audit_columns(&esc2, table) {
                    if added_column_name(&stmt).is_some_and(|name| have.contains(&name)) {
                        continue;
                    }
                    tx.execute_batch(&stmt).map_err(|e| {
                        StoreError::Other(format!("upgrade: {e}\nstatement was:\n{stmt}"))
                    })?;
                }
            }
            for stmt in &reconcile {
                tx.execute_batch(stmt)
                    .map_err(|e| StoreError::Other(drop_column_hint(stmt, &e.to_string())))?;
            }

            // O10.4c: carry data across relocated columns by re-shredding
            // each affected resource — reconstruct under the *stored* old
            // map, shred under the new, same version_id and last_updated
            // (a representation change is not a new version, so no history
            // entry and no chain link), verified byte-identical before the
            // drops below can run. Placed after `adds` (the new tables must
            // exist) and before `destructive` (the old columns must still
            // exist to read).
            let mut n_reshred = 0usize;
            if reshred && !moved.is_empty() {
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
                    let Some(new_rm) = new_map.resources.get(rtype) else {
                        return Err(StoreError::Other(format!(
                            "{rtype} has moved columns but the new map does not \
                             carry the resource; re-shred cannot target it"
                        )));
                    };
                    let base = &old_rm.base_table().name;
                    if base != &new_rm.base_table().name {
                        return Err(StoreError::Other(format!(
                            "{rtype}: base table renamed {base} → {}; re-shred \
                             does not support that",
                            new_rm.base_table().name
                        )));
                    }
                    let ids: Vec<String> = {
                        let mut st = tx
                            .prepare(&format!(
                                "SELECT \"id\" FROM \"{esc2}\".\"{base}\" ORDER BY \"id\""
                            ))
                            .store()?;
                        let rows = st.query_map([], |r| r.get::<_, String>(0)).store()?;
                        rows.collect::<Result<_, _>>().store()?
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
                            format!("SELECT COUNT(*) FROM \"{esc2}\".\"{t}\" WHERE \"{key}\" = ?1 AND \"{c}\" IS NOT NULL")
                        })
                        .collect();
                    for id in ids {
                        // O10.4e: nothing in a moved source, nothing to carry. This resource may
                        // already be in the new shape, and rewriting it from the old shape would
                        // drop what was relocated.
                        let mut holds = false;
                        for sql in &sources {
                            let n: i64 = tx.query_row(sql, [&id], |r| r.get(0)).store()?;
                            if n > 0 {
                                holds = true;
                                break;
                            }
                        }
                        if !holds {
                            continue;
                        }
                        let input = fetch_recon_input(&tx, &esc2, old_rm, &id)?;
                        let value =
                            fhir_sqlite_map::reconstruct::reconstruct(old_rm, &input, Some(&id))?;
                        let (version_id, ts): (i64, String) = tx
                            .query_row(
                                &format!(
                                    "SELECT \"version_id\", \"last_updated\" FROM \
                                     \"{esc2}\".\"{base}\" WHERE \"id\" = ?1"
                                ),
                                [&id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .store()?;
                        tx.execute(
                            &format!("DELETE FROM \"{esc2}\".\"{base}\" WHERE \"id\" = ?1"),
                            [&id],
                        )
                        .store()?;
                        let out = fhir_sqlite_map::shred::shred_stored(new_rm, &value)?;
                        let plan = InsertPlan::build(new_rm, &out, &id)?;
                        plan.apply(&tx, &esc2, version_id, &ts)?;
                        let back = fetch_recon_input(&tx, &esc2, new_rm, &id)?;
                        let v2 =
                            fhir_sqlite_map::reconstruct::reconstruct(new_rm, &back, Some(&id))?;
                        verify_reshred_identity(rtype, &id, &value, &v2)?;
                        n_reshred += 1;
                    }
                }
                // The moved sources must now be empty — checked inside the
                // same transaction, before the drops run, so a miss rolls
                // everything back rather than dropping data.
                for (t, col, nt) in &moved {
                    let has: i64 = tx
                        .query_row(
                            &format!(
                                "SELECT EXISTS(SELECT 1 FROM \"{esc2}\".\"{t}\" \
                                 WHERE \"{col}\" IS NOT NULL)"
                            ),
                            [],
                            |r| r.get(0),
                        )
                        .store()?;
                    ensure_moved_source_empty(has, t, col, nt)?;
                }
            }

            for stmt in &destructive {
                tx.execute_batch(stmt)
                    .map_err(|e| StoreError::Other(drop_column_hint(stmt, &e.to_string())))?;
            }

            let refolded = match stale {
                Some(marker) => refold_in(&tx, &esc2, &norm_columns, marker)?,
                None => 0,
            };

            // L13: one transaction records the new schema and that its backfill
            // is still to come, so a stop from here on cannot look finished.
            let meta = format!(
                "INSERT OR REPLACE INTO \"{esc2}\".\"fhir_sqlite_meta\" (\"key\", \"value\") \
                 VALUES (?1, ?2)"
            );
            for (k, v) in [
                ("map_checksum", checksum.as_str()),
                ("fhir_version", &version),
                ("map_asset", &new_hex),
                (FOLD_VERSION_KEY, &FOLD_VERSION.to_string()),
                (BACKFILL_PENDING_KEY, "1"),
            ] {
                tx.execute(&meta, rusqlite::params![k, v]).store()?;
            }
            tx.commit().store()?;
            Ok(Applied {
                additive: n_add,
                reshredded: n_reshred,
                refolded,
            })
        })
        .await
        .map_err(join_err)??;

        let backfilled = self.backfill_norm().await?;
        self.write_transaction(move |tx| {
            tx.execute(
                &format!("DELETE FROM \"{esc}\".\"fhir_sqlite_meta\" WHERE \"key\" = ?1"),
                [BACKFILL_PENDING_KEY],
            )
            .store()
        })
        .await?;
        Ok(UpgradeReport {
            additive: applied.additive,
            destructive: n_drop,
            folded: applied.refolded + backfilled,
            reshredded: applied.reshredded,
        })
    }

    /// Diff the installed map against this store's, by name, across all
    /// resources. Returns the additive statements and the destructive ones.
    /// Indexes are not here: `upgrade` compares those with the catalogue.
    ///
    /// A column whose *type* changed is neither: it is an error. Widening
    /// `TEXT` to `TEXT` is not what these are — a type change means the shred
    /// writes a different value shape, and rewriting stored data is a migration
    /// somebody must design, not one a diff can infer (`L12`).
    fn diff_maps(
        &self,
        old_map: &RelMap,
        esc: &str,
    ) -> Result<(Vec<String>, Vec<String>), StoreError> {
        use std::collections::{HashMap, HashSet};
        let (mut adds, mut destructive) = (Vec::new(), Vec::new());
        let mut old_tables: HashMap<&str, &fhir_sqlite_map::model::Table> = HashMap::new();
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
                    adds.push(fhir_sqlite_map::ddl::create_table(esc, rm, t));
                    continue;
                };
                let old_cols: HashMap<&str, ColTy> =
                    old_t.cols.iter().map(|c| (c.name.as_str(), c.ty)).collect();
                let new_cols: HashSet<&str> = t.cols.iter().map(|c| c.name.as_str()).collect();
                for c in &t.cols {
                    match old_cols.get(c.name.as_str()) {
                        None => adds.push(format!(
                            "ALTER TABLE \"{esc}\".\"{}\" ADD COLUMN \"{}\" {}",
                            t.name,
                            c.name,
                            fhir_sqlite_map::ddl::col_sql(c.ty)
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
                            "ALTER TABLE \"{esc}\".\"{}\" DROP COLUMN \"{name}\"",
                            t.name
                        ));
                    }
                }
            }
        }
        for name in old_tables.keys() {
            if !new_names.contains(name) {
                destructive.push(format!("DROP TABLE \"{esc}\".\"{name}\""));
            }
        }
        Ok((adds, destructive))
    }

    /// Every folded column, as `(table, source column, folded column)`.
    fn norm_columns(&self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for rm in self.map.resources.values() {
            for t in &rm.tables {
                for (src, dst) in &t.norm_cols {
                    out.push((t.name.clone(), src.clone(), dst.clone()));
                }
            }
        }
        out
    }

    /// Populate folded search columns (P6.6) for rows written before the column
    /// existed, returning how many distinct values were folded.
    ///
    /// An upgrade that added the column would otherwise leave it NULL on every
    /// existing row, and a string search compares the folded column — so those
    /// resources would silently stop matching. **Silent under-return is the one
    /// failure mode a clinical search must not have**, which is why this runs as
    /// part of the upgrade rather than as a step an operator can forget
    /// (`L13`, `L14`).
    ///
    /// Folds distinct *values* rather than rows — a surname repeats across
    /// patients — in bounded batches, and is **resumable**: each pass looks only
    /// at rows still NULL, so an interrupted run resumes where it stopped rather
    /// than restarting. That matters here more than on PostgreSQL, because a
    /// SQLite writer holds the single write lock for the length of its
    /// transaction.
    ///
    /// On its own it does not refold what an earlier fold wrote, nor record an
    /// unfinished upgrade as finished; [`upgrade`](Self::upgrade) does both.
    pub async fn backfill_norm(&self) -> Result<usize, StoreError> {
        const BATCH: usize = 1000;
        self.attach().await?;
        let esc = escape_ident(&self.map.schema);
        let work = self.norm_columns();
        if work.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<usize, StoreError> {
            let mut c = conn.blocking_lock();
            let mut total = 0usize;
            for (tn, src, dst) in &work {
                loop {
                    let vals: Vec<String> = {
                        let mut stmt = c
                            .prepare(&format!(
                                "SELECT DISTINCT \"{src}\" FROM \"{esc}\".\"{tn}\" \
                                 WHERE \"{dst}\" IS NULL AND \"{src}\" IS NOT NULL \
                                 LIMIT {BATCH}"
                            ))
                            .store()?;
                        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).store()?;
                        rows.collect::<Result<_, _>>().store()?
                    };
                    if vals.is_empty() {
                        break;
                    }
                    let n = vals.len();
                    // One transaction per batch, not one for the whole column:
                    // that is what makes an interrupted run resumable instead of
                    // rolled back to nothing.
                    let tx = c
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                        .store()?;
                    {
                        let mut up = tx
                            .prepare(&format!(
                                "UPDATE \"{esc}\".\"{tn}\" SET \"{dst}\" = ?2 \
                                 WHERE \"{src}\" = ?1 AND \"{dst}\" IS NULL"
                            ))
                            .store()?;
                        for v in &vals {
                            up.execute(rusqlite::params![v, fold(v)]).store()?;
                        }
                    }
                    tx.commit().store()?;
                    total += n;
                    if n < BATCH {
                        break;
                    }
                }
            }
            Ok(total)
        })
        .await
        .map_err(join_err)?
    }

    /// How many tables the installed schema has, for tests and diagnostics.
    pub async fn table_count(&self) -> Result<usize, StoreError> {
        self.attach().await?;
        let schema = self.map.schema.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<usize, StoreError> {
            let c = conn.blocking_lock();
            let n: i64 = c
                .query_row(
                    &format!(
                        "SELECT count(*) FROM \"{}\".sqlite_master WHERE type='table'",
                        escape_ident(&schema)
                    ),
                    [],
                    |r| r.get(0),
                )
                .store()?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
        .await
        .map_err(join_err)?
    }

    /// Drop the schema by detaching and deleting its file.
    ///
    /// PostgreSQL needs `DROP SCHEMA … CASCADE` and pays for it in lock budget;
    /// here the whole schema is one file, so removing it is a single unlink and
    /// cannot half-succeed.
    pub async fn drop_schema(&self) -> Result<(), StoreError> {
        let schema = self.map.schema.clone();
        let file = self.attached_path(&schema);
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let c = conn.blocking_lock();
            let attached: i64 = c
                .query_row(
                    "SELECT count(*) FROM pragma_database_list WHERE name = ?1",
                    [&schema],
                    |r| r.get(0),
                )
                .store()?;
            if attached > 0 {
                c.execute_batch(&format!("DETACH DATABASE \"{}\"", escape_ident(&schema)))
                    .store()?;
            }
            for suffix in ["", "-wal", "-shm"] {
                let p = if suffix.is_empty() {
                    file.clone()
                } else {
                    PathBuf::from(format!("{}{suffix}", file.display()))
                };
                if p.exists() {
                    std::fs::remove_file(&p)
                        .map_err(|e| StoreError::Other(format!("removing {}: {e}", p.display())))?;
                }
            }
            Ok(())
        })
        .await
        .map_err(join_err)?
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use fhir_sqlite_map::model::{Column, ResourceMap, Table};
    use rusqlite::types::{Value, ValueRef};

    use super::*;

    fn deny_reads_from(connection: &mut Connection, denied: &'static str) {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
                AuthAction::Read { table_name, .. } if table_name == denied => Authorization::Deny,
                AuthAction::Pragma { pragma_name, .. } if pragma_name == denied => {
                    Authorization::Deny
                }
                _ => Authorization::Allow,
            }))
            .unwrap();
    }

    fn allow_all(connection: &mut Connection) {
        use rusqlite::hooks::{AuthContext, Authorization};

        connection
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("fhir-sqlite-unit-{name}-{}", std::process::id()));
        if path.exists() {
            std::fs::remove_dir_all(&path).unwrap();
        }
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn cell_rendering_and_ordinal_images_reject_corruption() {
        assert_eq!(
            cell_text(ValueRef::Null, ColTy::Text, 0, "x").unwrap(),
            None
        );
        assert_eq!(
            cell_text(ValueRef::Integer(0), ColTy::Bool, 0, "x").unwrap(),
            Some("false".into())
        );
        assert_eq!(
            cell_text(ValueRef::Integer(7), ColTy::Bool, 0, "x").unwrap(),
            Some("true".into())
        );
        for (raw, expected) in [
            ("true", "true"),
            ("t", "t"),
            ("false", "false"),
            ("f", "f"),
            ("1", "true"),
            ("0", "false"),
        ] {
            assert_eq!(
                cell_text(ValueRef::Text(raw.as_bytes()), ColTy::Bool, 2, "flag").unwrap(),
                Some(expected.into())
            );
        }
        assert!(cell_text(ValueRef::Text(b"yes"), ColTy::Bool, 2, "flag").is_err());
        assert!(cell_text(ValueRef::Text(&[0xff]), ColTy::Bool, 2, "flag").is_err());
        assert_eq!(
            cell_text(ValueRef::Integer(-4), ColTy::Int, 0, "x").unwrap(),
            Some("-4".into())
        );
        assert_eq!(
            cell_text(ValueRef::Real(1.25), ColTy::Numeric, 0, "x").unwrap(),
            Some("1.25".into())
        );
        assert_eq!(
            cell_text(ValueRef::Text(b"text"), ColTy::Text, 0, "x").unwrap(),
            Some("text".into())
        );
        assert!(cell_text(ValueRef::Text(&[0xff]), ColTy::Text, 3, "bad").is_err());
        assert!(cell_text(ValueRef::Blob(b"bytes"), ColTy::Text, 3, "bad").is_err());

        assert_eq!(fmt_ords(&[]), "{}");
        assert!(parse_ords("{}").unwrap().is_empty());
        assert_eq!(fmt_ords(&[1, -2, 3]), "{1,-2,3}");
        assert_eq!(parse_ords(" {1, -2,3} ").unwrap(), [1, -2, 3]);
        assert!(parse_ords("{1,nope}").is_err());
    }

    #[test]
    fn upgrade_parsers_and_encodings_are_lossless_and_diagnostic() {
        assert_eq!(escape_ident("a\"b"), "a\"\"b");
        assert_eq!(
            added_column_name("ALTER TABLE x ADD COLUMN \"audit_actor\" TEXT"),
            Some("audit_actor".into())
        );
        assert_eq!(added_column_name("CREATE TABLE x (a TEXT)"), None);
        let hinted = drop_column_hint("ALTER TABLE x DROP COLUMN y", "cannot drop");
        assert!(hinted.contains("table rebuilt"));
        assert!(hinted.contains("cannot drop"));
        assert_eq!(
            drop_column_hint("ALTER TABLE x ADD COLUMN y", "duplicate"),
            "upgrade: duplicate\nstatement was:\nALTER TABLE x ADD COLUMN y"
        );

        let bytes = [0, 1, 15, 16, 254, 255];
        let encoded = hex_encode(&bytes);
        assert_eq!(encoded, "00010f10feff");
        assert_eq!(crate::chain::hex_decode(&encoded).unwrap(), bytes);
        assert!(crate::chain::hex_decode("abc").is_err());
        assert!(crate::chain::hex_decode("zz").is_err());
        assert_eq!(map_asset_hex_with(|| Ok(vec![0, 255])).unwrap(), "00ff");
        let json_error = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        assert!(map_asset_hex_with(|| Err(json_error)).is_err());

        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "ATTACH DATABASE ':memory:' AS r5; CREATE TABLE r5.sample (a TEXT, b INTEGER)",
        )
        .unwrap();
        let tx = db.unchecked_transaction().unwrap();
        let columns = installed_columns(&tx, "r5", "sample").unwrap();
        assert_eq!(
            columns,
            ["a".to_string(), "b".to_string()].into_iter().collect()
        );
    }

    #[test]
    fn time_leaf_and_sql_value_conversions_cover_every_storage_kind() {
        use fhir_sqlite_map::shred::SqlVal;
        use fhir_sqlite_map::value::LeafVal;

        assert_eq!(
            utc_micros(std::time::UNIX_EPOCH),
            "1970-01-01 00:00:00.000000"
        );
        assert_eq!(
            utc_micros(std::time::UNIX_EPOCH - std::time::Duration::from_secs(1)),
            "1970-01-01 00:00:00.000000"
        );
        assert_eq!(
            utc_micros(std::time::UNIX_EPOCH + std::time::Duration::new(951_868_799, 123_456_000)),
            "2000-02-29 23:59:59.123456"
        );
        assert_eq!(civil_from_days(-1), Some((1969, 12, 31)));

        assert!(
            matches!(leaf_from_cols("s", Some("x".into()), None, None), LeafVal::Str(v) if v == "x")
        );
        assert!(matches!(
            leaf_from_cols("s", None, None, None),
            LeafVal::Str(v) if v.is_empty()
        ));
        assert!(
            matches!(leaf_from_cols("n", None, Some("1.20".into()), None), LeafVal::Num(v) if v == "1.20")
        );
        assert!(matches!(leaf_from_cols("n", None, None, None), LeafVal::Num(v) if v.is_empty()));
        assert!(matches!(
            leaf_from_cols("b", None, None, Some(1)),
            LeafVal::Bool(true)
        ));
        assert!(matches!(
            leaf_from_cols("b", None, None, None),
            LeafVal::Bool(false)
        ));
        assert!(matches!(
            leaf_from_cols("?", None, None, None),
            LeafVal::Null
        ));

        assert_eq!(sqlval(&SqlVal::Bool(true)), Value::Integer(1));
        assert_eq!(sqlval(&SqlVal::Int(-2)), Value::Integer(-2));
        for value in [
            SqlVal::Num("1.20".into()),
            SqlVal::Text("text".into()),
            SqlVal::Ts("2024-01-01T00:00:00Z".into()),
            SqlVal::Date("2024".into()),
            SqlVal::Jsonb("{}".into()),
        ] {
            assert!(matches!(sqlval(&value), Value::Text(_)));
        }
        assert_eq!(sqlval(&SqlVal::Bytes(vec![1, 2])), Value::Blob(vec![1, 2]));
        assert_eq!(opt_text(None), Value::Null);
        assert_eq!(opt_text(Some("x")), Value::Text("x".into()));
    }

    fn map_with_column(table: &str, column: &str, path: &str) -> RelMap {
        let resource = ResourceMap {
            name: "Patient".into(),
            tables: vec![Table {
                name: table.into(),
                kind: TableKind::Base,
                path: String::new(),
                cols: vec![Column {
                    name: column.into(),
                    ty: ColTy::Text,
                    path: path.into(),
                }],
                norm_cols: Vec::new(),
                adjunct_cols: Vec::new(),
            }],
            nodes: Vec::new(),
            root: 0,
            search: Vec::new(),
            path_bound: 0,
            value_sets: Vec::new(),
        };
        RelMap {
            fhir_version: "test".into(),
            schema: "r5".into(),
            resources: BTreeMap::from([("Patient".into(), resource)]),
        }
    }

    fn bundled_map(version: &str) -> Arc<RelMap> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fhir-sqlite-map/assets")
            .join(format!("fhir-sqlite-relmap-{version}.json.gz"));
        let bytes = std::fs::read(path).expect("bundled relational map");
        Arc::new(RelMap::from_gz_bytes(&bytes).expect("valid bundled relational map"))
    }

    #[test]
    fn moved_columns_distinguish_relocation_from_removal_and_retention() {
        let old = map_with_column("patient", "family", "Patient.name.family");
        let moved = map_with_column("patient_name", "family", "Patient.name.family");
        assert_eq!(
            old.moved_columns(&moved),
            [("patient".into(), "family".into(), "patient_name".into())]
        );
        assert!(old.moved_columns(&old).is_empty());
        assert!(
            old.moved_columns(&map_with_column("other", "x", "Patient.x"))
                .is_empty()
        );
        assert!(
            map_with_column("patient", "family", "")
                .moved_columns(&map_with_column("patient_name", "family", ""))
                .is_empty()
        );

        let before = serde_json::json!({"resourceType": "Patient", "id": "p1", "active": true});
        let reordered = serde_json::json!({"active": true, "id": "p1", "resourceType": "Patient"});
        verify_reshred_identity("Patient", "p1", &before, &reordered).unwrap();
        let changed = serde_json::json!({"resourceType": "Patient", "id": "p1", "active": false});
        assert!(
            verify_reshred_identity("Patient", "p1", &before, &changed)
                .expect_err("changed content must roll the migration back")
                .to_string()
                .contains("Patient/p1")
        );
        ensure_moved_source_empty(0, "old", "value", "new").unwrap();
        assert!(
            ensure_moved_source_empty(1, "old", "value", "new")
                .expect_err("left-behind source data must roll the migration back")
                .to_string()
                .contains("old.value")
        );
    }

    #[tokio::test]
    async fn reshred_refuses_cross_resource_moves_and_base_table_renames() {
        let old = map_with_column("patient", "active", "Patient.active");

        let dir = scratch("reshred-missing-resource");
        let db = dir.join("fhir.sqlite");
        let installed = SqliteStore::open(&db, Arc::new(old.clone())).await.unwrap();
        installed.init("old").await.unwrap();
        drop(installed);

        let mut cross_resource = map_with_column("other", "active", "Patient.active");
        let mut other = cross_resource.resources.remove("Patient").unwrap();
        other.name = "Other".into();
        cross_resource.resources.insert("Other".into(), other);
        let upgraded = SqliteStore::open(&db, Arc::new(cross_resource))
            .await
            .unwrap();
        let err = upgraded
            .upgrade_with(
                "new",
                crate::UpgradeOpts {
                    allow_destructive: true,
                    reshred_moved: true,
                },
            )
            .await
            .expect_err("a moved path cannot silently change resource type");
        assert!(err.to_string().contains("does not carry the resource"));
        drop(upgraded);

        let dir = scratch("reshred-base-rename");
        let db = dir.join("fhir.sqlite");
        let installed = SqliteStore::open(&db, Arc::new(old)).await.unwrap();
        installed.init("old").await.unwrap();
        drop(installed);

        let renamed = map_with_column("patient_renamed", "active", "Patient.active");
        let upgraded = SqliteStore::open(&db, Arc::new(renamed)).await.unwrap();
        let err = upgraded
            .upgrade_with(
                "new",
                crate::UpgradeOpts {
                    allow_destructive: true,
                    reshred_moved: true,
                },
            )
            .await
            .expect_err("re-shred cannot infer a base-table rename");
        assert!(err.to_string().contains("base table renamed"));
    }

    #[test]
    fn batched_insert_checks_shape_quotes_identifiers_and_chunks() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "ATTACH DATABASE ':memory:' AS r5; CREATE TABLE r5.\"odd\"\"table\" (\"a\" TEXT, \"b\" INTEGER)",
        )
        .unwrap();
        let tx = db.transaction().unwrap();
        let cols = ["a".into(), "b".into()];
        let rows: Vec<Vec<Value>> = (0..451)
            .map(|i| vec![Value::Text(format!("row-{i}")), Value::Integer(i)])
            .collect();
        insert_rows(&tx, "r5", "odd\"table", &cols, &rows).unwrap();
        assert_eq!(
            tx.query_row("SELECT count(*) FROM r5.\"odd\"\"table\"", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            451
        );
        insert_rows(&tx, "r5", "odd\"table", &cols, &[]).unwrap();
        assert!(insert_rows(&tx, "r5", "odd\"table", &cols, &[vec![Value::Null]]).is_err());
        assert!(
            insert_rows(
                &tx,
                "r5",
                "missing",
                &cols,
                &[vec![Value::Null, Value::Null]]
            )
            .is_err()
        );
    }

    #[test]
    fn lazy_query_helpers_report_binding_and_column_type_corruption() {
        let connection = Connection::open_in_memory().unwrap();

        let mut statement = connection.prepare("SELECT ?1").unwrap();
        assert!(query_search_ids(&mut statement, &[], "SELECT ?1").is_err());
        assert_eq!(
            query_search_ids(&mut statement, &["p1".into()], "SELECT ?1").unwrap(),
            ["p1"]
        );
        let mut statement = connection.prepare("SELECT X'00'").unwrap();
        assert!(query_search_ids(&mut statement, &[], "SELECT X'00'").is_err());

        let mut statement = connection.prepare("SELECT ?1, ?2").unwrap();
        assert!(query_reference_rows(&mut statement, &["Patient".into()]).is_err());
        let mut statement = connection.prepare("SELECT 'Patient', 'p1'").unwrap();
        assert_eq!(
            query_reference_rows(&mut statement, &[]).unwrap(),
            [("Patient".into(), "p1".into())]
        );
        let mut statement = connection.prepare("SELECT X'00', 'p1'").unwrap();
        assert!(query_reference_rows(&mut statement, &[]).is_err());

        let mut statement = connection
            .prepare(
                "SELECT 1, 'ts', '', '{\"resourceType\":\"Patient\"}' \
                 WHERE ?1 = 'p1'",
            )
            .unwrap();
        let history = query_history_entries(&mut statement, "p1").unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].op, '?');
        let mut statement = connection
            .prepare("SELECT 1, 'ts', 'C', NULL WHERE ?1 = ?2")
            .unwrap();
        assert!(query_history_entries(&mut statement, "p1").is_err());
        let mut statement = connection
            .prepare("SELECT X'00', 'ts', 'C', NULL WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_history_entries(&mut statement, "p1").is_err());
        let mut statement = connection
            .prepare("SELECT 1, 'ts', 'C', '{' WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_history_entries(&mut statement, "p1").is_err());

        let valid_access = "SELECT NULL, 'actor', NULL, NULL, 'read', 'Patient', 'p1', \
                            1, 'ok', 1, NULL WHERE ?1 = 'Patient' AND ?2 = 'p1'";
        let mut statement = connection.prepare(valid_access).unwrap();
        let access = query_access_records(&mut statement, "Patient", "p1").unwrap();
        assert_eq!(access.len(), 1);
        assert_eq!(access[0].audit.actor, "actor");
        let mut statement = connection
            .prepare(&format!("{valid_access} AND ?3 = 'extra'"))
            .unwrap();
        assert!(query_access_records(&mut statement, "Patient", "p1").is_err());
        let invalid_access = "SELECT NULL, X'00', NULL, NULL, 'read', 'Patient', 'p1', \
                              1, 'ok', 1, NULL WHERE ?1 = 'Patient' AND ?2 = 'p1'";
        let mut statement = connection.prepare(invalid_access).unwrap();
        assert!(query_access_records(&mut statement, "Patient", "p1").is_err());

        let mut statement = connection
            .prepare("SELECT 'Patient', 'p1', 1, 'key:00'")
            .unwrap();
        assert_eq!(query_countersigns(&mut statement).unwrap().len(), 1);
        let mut statement = connection
            .prepare("SELECT 'Patient', 'p1', 1, 'key:00' WHERE ?1")
            .unwrap();
        assert!(query_countersigns(&mut statement).is_err());
        let mut statement = connection
            .prepare("SELECT 'Patient', 'p1', X'00', 'key:00'")
            .unwrap();
        assert!(query_countersigns(&mut statement).is_err());

        let valid_audit = "SELECT 'p1', 1, 'ts', 'C', NULL, 'actor', NULL, NULL, \
                           NULL, NULL, NULL, NULL, NULL, NULL, NULL";
        let mut statement = connection.prepare(valid_audit).unwrap();
        assert_eq!(query_audit_rows(&mut statement).unwrap().len(), 1);
        let mut statement = connection
            .prepare(&format!("{valid_audit} WHERE ?1"))
            .unwrap();
        assert!(query_audit_rows(&mut statement).is_err());
        let mut statement = connection
            .prepare(
                "SELECT 'p1', X'00', 'ts', 'C', NULL, 'actor', NULL, NULL, NULL, NULL, NULL, \
                 NULL, NULL, NULL, NULL",
            )
            .unwrap();
        assert!(query_audit_rows(&mut statement).is_err());

        let columns = [("value".to_string(), ColTy::Text)];
        let mut statement = connection
            .prepare("SELECT 'p1', 'text' WHERE ?1 = 'p1'")
            .unwrap();
        let rows = query_recon_rows(&mut statement, &["p1"], &columns, false).unwrap();
        assert_eq!(rows[0].0, "p1");
        assert_eq!(rows[0].1.cols["value"], "text");
        let mut statement = connection
            .prepare("SELECT 'p1', '{1}', 'text' WHERE ?1 = 'p1'")
            .unwrap();
        let rows = query_recon_rows(&mut statement, &["p1"], &columns, true).unwrap();
        assert_eq!(rows[0].1.ords, [1]);
        let mut statement = connection
            .prepare("SELECT 'p1', 'text' WHERE ?1 = ?2")
            .unwrap();
        assert!(query_recon_rows(&mut statement, &["p1"], &columns, false).is_err());
        let mut statement = connection
            .prepare("SELECT 'p1', X'00' WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_recon_rows(&mut statement, &["p1"], &columns, false).is_err());

        let ext_sql = "SELECT 'p1', 'path', '{1}', 1, 2, 'url', 'leaf', 's', 'value', NULL, NULL \
                       WHERE ?1 = 'p1'";
        let mut statement = connection.prepare(ext_sql).unwrap();
        assert_eq!(query_ext_rows(&mut statement, &["p1"]).unwrap().len(), 1);
        let mut statement = connection
            .prepare(&format!("{ext_sql} AND ?2 = 'extra'"))
            .unwrap();
        assert!(query_ext_rows(&mut statement, &["p1"]).is_err());
        let mut statement = connection
            .prepare("SELECT 'p1', X'00', '{1}', 1, 2, 'url', 'leaf', 's', 'value', NULL, NULL WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_ext_rows(&mut statement, &["p1"]).is_err());

        let deep_sql = "SELECT 'p1', 'path', '{1}', 'leaf', 's', 'value', NULL, NULL \
                        WHERE ?1 = 'p1'";
        let mut statement = connection.prepare(deep_sql).unwrap();
        assert_eq!(query_deep_rows(&mut statement, &["p1"]).unwrap().len(), 1);
        let mut statement = connection
            .prepare(&format!("{deep_sql} AND ?2 = 'extra'"))
            .unwrap();
        assert!(query_deep_rows(&mut statement, &["p1"]).is_err());
        let mut statement = connection
            .prepare("SELECT 'p1', X'00', '{1}', 'leaf', 's', 'value', NULL, NULL WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_deep_rows(&mut statement, &["p1"]).is_err());

        let mut statement = connection
            .prepare("SELECT 'p1', 1, '{\"resourceType\":\"Patient\"}' WHERE ?1 = 'p1'")
            .unwrap();
        assert_eq!(
            query_contained_rows(&mut statement, &["p1"]).unwrap().len(),
            1
        );
        let mut statement = connection
            .prepare("SELECT 'p1', 1, '{}' WHERE ?1 = ?2")
            .unwrap();
        assert!(query_contained_rows(&mut statement, &["p1"]).is_err());
        let mut statement = connection
            .prepare("SELECT 'p1', X'00', '{}' WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_contained_rows(&mut statement, &["p1"]).is_err());
        let mut statement = connection
            .prepare("SELECT 'p1', 1, '{' WHERE ?1 = 'p1'")
            .unwrap();
        assert!(query_contained_rows(&mut statement, &["p1"]).is_err());
    }

    #[test]
    fn insert_plan_carries_every_auxiliary_row_kind() {
        use fhir_sqlite_map::shred::{DeepRow, ExtRow, Row, ShredOut, SqlVal};
        use fhir_sqlite_map::value::LeafVal;

        let table = |name: &str, kind: TableKind| Table {
            name: name.into(),
            kind,
            path: String::new(),
            cols: Vec::new(),
            norm_cols: Vec::new(),
            adjunct_cols: Vec::new(),
        };
        let rm = ResourceMap {
            name: "Patient".into(),
            tables: vec![
                table("patient", TableKind::Base),
                table("patient_name", TableKind::Elem),
                table("patient_ext", TableKind::Ext),
                table("patient_deep", TableKind::Deep),
                table("patient_contained", TableKind::Contained),
                table("patient_history", TableKind::History),
            ],
            nodes: Vec::new(),
            root: 0,
            search: Vec::new(),
            path_bound: 0,
            value_sets: Vec::new(),
        };
        let out = ShredOut {
            id: Some("p1".into()),
            rows: vec![
                Row {
                    table: 0,
                    ords: Vec::new(),
                    cols: vec![("active".into(), SqlVal::Bool(true))],
                },
                Row {
                    table: 1,
                    ords: vec![1],
                    cols: vec![("family".into(), SqlVal::Text("One".into()))],
                },
                Row {
                    table: 1,
                    ords: vec![2],
                    cols: vec![("given".into(), SqlVal::Text("Two".into()))],
                },
                Row {
                    table: 5,
                    ords: Vec::new(),
                    cols: Vec::new(),
                },
            ],
            ext: vec![ExtRow {
                path: "name".into(),
                ords: vec![1],
                modifier: true,
                ext_ord: 2,
                url: Some("urn:test".into()),
                leaf: "valueString".into(),
                val: LeafVal::Str("extension".into()),
            }],
            deep: vec![DeepRow {
                path: "recursive".into(),
                ords: vec![3],
                leaf: "valueBoolean".into(),
                val: LeafVal::Bool(true),
            }],
            contained: vec![(
                1,
                serde_json::json!({"resourceType": "Patient", "id": "c1"}),
            )],
        };
        let plan = InsertPlan::build(&rm, &out, "p1").unwrap();
        assert_eq!(plan.base_cols, ["active"]);
        assert_eq!(plan.batches.len(), 4);

        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "ATTACH DATABASE ':memory:' AS r5;
             CREATE TABLE r5.patient (id TEXT PRIMARY KEY, version_id INTEGER, last_updated TEXT, active INTEGER);
             CREATE TABLE r5.patient_name (rid TEXT, ords TEXT, family TEXT, given TEXT);
             CREATE TABLE r5.patient_ext (rid TEXT, path TEXT, ords TEXT, modifier INTEGER, ext_ord INTEGER, url TEXT, leaf TEXT, v_kind TEXT, v_text TEXT, v_num TEXT, v_bool INTEGER);
             CREATE TABLE r5.patient_deep (rid TEXT, path TEXT, ords TEXT, leaf TEXT, v_kind TEXT, v_text TEXT, v_num TEXT, v_bool INTEGER);
             CREATE TABLE r5.patient_contained (rid TEXT, ord INTEGER, resource TEXT);",
        )
        .unwrap();
        let tx = db.transaction().unwrap();
        plan.apply(&tx, "r5", 7, "2026-11-19 12:00:00.000000")
            .unwrap();
        assert_eq!(
            tx.query_row("SELECT active FROM r5.patient WHERE id='p1'", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            tx.query_row("SELECT count(*) FROM r5.patient_name", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            tx.query_row("SELECT v_text FROM r5.patient_ext", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "extension"
        );
        assert_eq!(
            tx.query_row("SELECT v_bool FROM r5.patient_deep", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(
            tx.query_row("SELECT resource FROM r5.patient_contained", [], |r| r
                .get::<_, String>(0))
                .unwrap()
                .contains("\"c1\"")
        );
        tx.commit().unwrap();

        let input = fetch_recon_input(&db, "r5", &rm, "p1").unwrap();
        assert_eq!(input.tables[0].len(), 1);
        assert_eq!(input.tables[1].len(), 2);
        assert_eq!(input.ext.len(), 1);
        assert_eq!(input.deep.len(), 1);
        assert_eq!(input.contained.len(), 1);

        db.execute(
            "UPDATE r5.patient_contained SET resource = '{' WHERE rid = 'p1'",
            [],
        )
        .unwrap();
        assert!(
            fetch_recon_input(&db, "r5", &rm, "p1")
                .expect_err("invalid contained JSON is stored corruption")
                .to_string()
                .contains("contained")
        );
    }

    #[test]
    fn keyed_tag_verdicts_only_report_proven_mismatches() {
        let key = crate::chain::ChainKey::from_hex(
            "current",
            "1111111111111111111111111111111111111111111111111111111111111111",
        )
        .unwrap();
        let keys = crate::chain::KeyRing::new(vec![key.clone()]);
        let pre = b"canonical history row";
        let valid = crate::chain::mac(&key, None, pre);
        let mut breaks = Vec::new();
        let mut countersigns = HashMap::new();

        for stored in [
            Some(valid.as_str()),
            None,
            Some("malformed"),
            Some("retired:00"),
        ] {
            check_mac(
                &keys,
                &countersigns,
                "Patient",
                "p1",
                1,
                stored,
                None,
                pre,
                &mut breaks,
            );
        }
        assert!(breaks.is_empty());

        check_mac(
            &keys,
            &countersigns,
            "Patient",
            "p1",
            1,
            Some("current:00"),
            None,
            pre,
            &mut breaks,
        );
        assert_eq!(breaks.len(), 1);
        assert_eq!(breaks[0].algorithm, "hmac-sha256");

        countersigns.insert(("Patient".into(), "p2".into(), 2), valid);
        check_mac(
            &keys,
            &countersigns,
            "Patient",
            "p2",
            2,
            None,
            None,
            pre,
            &mut breaks,
        );
        assert_eq!(breaks.len(), 1);

        countersigns.insert(("Patient".into(), "p3".into(), 3), "active:00".into());
        check_mac(
            &keys,
            &countersigns,
            "Patient",
            "p3",
            3,
            None,
            None,
            pre,
            &mut breaks,
        );
        assert_eq!(breaks.len(), 1, "a bad countersign cannot invent a break");
    }

    #[tokio::test]
    async fn history_target_requires_both_a_known_resource_and_history_table() {
        let map = Arc::new(map_with_column("patient", "active", "Patient.active"));
        let dir = scratch("history-target");
        let store = SqliteStore {
            path: dir.join("fhir.sqlite"),
            map,
            conn: Arc::new(tokio::sync::Mutex::new(
                Connection::open_in_memory().unwrap(),
            )),
            keys: crate::chain::KeyRing::default(),
        };
        assert!(matches!(
            store.hist_target("Missing"),
            Err(StoreError::Unsupported(_))
        ));
        assert!(
            store
                .hist_target("Patient")
                .expect_err("minimal test map has no history table")
                .to_string()
                .contains("no history table")
        );
        assert!(store.history_canon("Patient", "p1", 1).await.is_err());
        {
            let c = store.conn.lock().await;
            c.execute_batch(
                "CREATE TABLE r5.fhir_sqlite_countersign (\
                 rtype TEXT, id TEXT, version_id INTEGER, row_mac TEXT)",
            )
            .unwrap();
        }
        assert!(store.verify_audit().await.unwrap().is_empty());

        let mut no_history = (*bundled_map("r5")).clone();
        no_history.resources.retain(|name, _| name == "Patient");
        no_history
            .resources
            .get_mut("Patient")
            .unwrap()
            .tables
            .retain(|table| table.kind != TableKind::History);
        let no_history = SqliteStore::open(dir.join("no-history.sqlite"), Arc::new(no_history))
            .await
            .unwrap();
        no_history.init("no-history").await.unwrap();
        no_history.upgrade("no-history-again", false).await.unwrap();
        let patient = serde_json::json!({
            "resourceType": "Patient",
            "id": "no-history",
            "active": true
        });
        assert!(
            no_history
                .put(&patient, &crate::Audit::default())
                .await
                .expect_err("put requires an audit-history table")
                .to_string()
                .contains("has no history table")
        );
    }

    #[tokio::test]
    async fn blocking_task_panics_become_store_errors() {
        let err = tokio::task::spawn_blocking(|| panic!("intentional test panic"))
            .await
            .expect_err("task must panic");
        assert!(join_err(err).to_string().contains("blocking task failed"));
        assert!(matches!(
            sqlite_err(rusqlite::Error::InvalidQuery),
            StoreError::Other(message) if !message.is_empty()
        ));
        assert_eq!(Ok::<_, rusqlite::Error>(7).store().unwrap(), 7);
        assert!(Err::<(), _>(rusqlite::Error::InvalidQuery).store().is_err());
    }

    /// O10.3: a read whose caller has gone stops, and one still waiting its turn
    /// never starts, so the connection is free for the next request.
    #[tokio::test]
    async fn an_abandoned_read_gives_the_connection_back() {
        const ENDLESS: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) \
                               SELECT count(*) FROM n";
        let mut map = map_with_column("patient", "active", "Patient.active");
        map.resources.clear();
        let store = SqliteStore::open(scratch("abandoned").join("a.sqlite"), Arc::new(map))
            .await
            .unwrap();
        let count = |sql: &'static str| {
            store.read_while_awaited(move |c| c.query_row(sql, [], |r| r.get::<_, i64>(0)).store())
        };
        let brief = std::time::Duration::from_millis(200);
        let (first, second) = tokio::join!(
            tokio::time::timeout(brief, count(ENDLESS)),
            tokio::time::timeout(brief, count(ENDLESS)),
        );
        assert!(first.is_err() && second.is_err(), "neither can finish");

        let ample = std::time::Duration::from_secs(20);
        // Long enough to be looked at many times, and awaited throughout.
        let counted = count(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n LIMIT 200000) \
             SELECT count(*) FROM n",
        );
        assert_eq!(
            tokio::time::timeout(ample, counted)
                .await
                .expect("the connection was not given back")
                .unwrap(),
            200_000
        );
        let _ = tokio::time::timeout(
            ample,
            store.read_while_awaited(|_| -> Result<(), _> { panic!("intentional test panic") }),
        )
        .await
        .expect("a panic was not reported");
        tokio::time::timeout(ample, store.ping())
            .await
            .expect("free")
            .unwrap();
    }

    #[tokio::test]
    async fn store_lifecycle_accessors_and_empty_work_paths_are_observable() {
        let dir = scratch("lifecycle");
        let path = dir.join("nested").join("clinical.sqlite");
        let mut map = map_with_column("patient", "active", "Patient.active");
        map.resources.clear();
        let map = Arc::new(map);
        let store = SqliteStore::open(&path, Arc::clone(&map)).await.unwrap();
        let memory = SqliteStore::open(":memory:", Arc::clone(&map))
            .await
            .unwrap();
        drop(memory);

        assert_eq!(store.path(), path);
        assert_eq!(store.schema(), "r5");
        assert!(Arc::ptr_eq(store.map(), &map));
        assert_eq!(store.chain_key_id(), None);
        assert_eq!(
            store.attached_path("r5"),
            dir.join("nested/clinical-r5.sqlite")
        );
        assert_eq!(store.backfill_norm().await.unwrap(), 0);
        assert_eq!(store.installed_checksum().await.unwrap(), None);
        assert_eq!(store.table_count().await.unwrap(), 0);
        store.ping().await.unwrap();

        let keyed = store.with_chain_keys(crate::chain::KeyRing::new(vec![
            crate::chain::ChainKey::from_hex(
                "active",
                "1111111111111111111111111111111111111111111111111111111111111111",
            )
            .unwrap(),
        ]));
        assert_eq!(keyed.chain_key_id().as_deref(), Some("active"));
        keyed.drop_schema().await.unwrap();
        keyed.drop_schema().await.unwrap();

        let fallback = SqliteStore {
            path: PathBuf::from("/"),
            map,
            conn: Arc::new(tokio::sync::Mutex::new(
                Connection::open_in_memory().unwrap(),
            )),
            keys: crate::chain::KeyRing::default(),
        };
        assert_eq!(
            fallback.attached_path("r5"),
            PathBuf::from("/fhir-r5.sqlite")
        );
    }

    #[tokio::test]
    async fn open_and_schema_helpers_surface_real_storage_errors() {
        let dir = scratch("errors");
        let blocker = dir.join("not-a-directory");
        std::fs::write(&blocker, b"file").unwrap();
        let map = Arc::new(map_with_column("patient", "active", "Patient.active"));
        let err = SqliteStore::open(blocker.join("store.sqlite"), Arc::clone(&map))
            .await
            .err()
            .expect("a file cannot be used as a parent directory");
        assert!(!err.to_string().is_empty());
        assert!(SqliteStore::open(&dir, map).await.is_err());

        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("ATTACH DATABASE ':memory:' AS r5")
            .unwrap();
        let tx = db.transaction().unwrap();
        assert!(installed_columns(&tx, "bad\"schema", "table").is_err());

        let mut denied = Connection::open_in_memory().unwrap();
        deny_reads_from(&mut denied, "journal_mode");
        assert!(configure_connection(denied).is_err());

        let reused = scratch("reused");
        std::fs::write(reused.join("old"), b"old").unwrap();
        let reused = scratch("reused");
        assert!(!reused.join("old").exists());
    }

    /// The attached database's journal mode and `synchronous` level.
    async fn attached_modes(store: &SqliteStore) -> (String, i64) {
        let c = store.conn.lock().await;
        let mode = c
            .query_row("PRAGMA \"r5\".journal_mode", [], |r| r.get(0))
            .unwrap();
        let sync = c
            .query_row("PRAGMA \"r5\".synchronous", [], |r| r.get(0))
            .unwrap();
        (mode, sync)
    }

    /// M14.20: the file that holds the data is in WAL mode with
    /// `synchronous=FULL`, whether it is new or was written without WAL.
    #[tokio::test(flavor = "current_thread")]
    async fn the_attached_database_is_in_wal_mode() {
        let dir = scratch("attached-wal");
        let main = dir.join("fhir.sqlite");
        let patient = serde_json::json!({"resourceType": "Patient", "id": "p", "active": true});
        {
            let store = SqliteStore::open(&main, bundled_map("r5")).await.unwrap();
            store.init("wal").await.unwrap();
            store.put(&patient, &crate::Audit::cli()).await.unwrap();
            assert_eq!(attached_modes(&store).await, ("wal".to_string(), 2));
        }
        // As an earlier release left it.
        let file = dir.join("fhir-r5.sqlite");
        let old = Connection::open(&file).unwrap();
        let mode: String = old
            .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        drop(old);

        let store = SqliteStore::open(&main, bundled_map("r5")).await.unwrap();
        assert_eq!(store.get("Patient", "p").await.unwrap(), Some(patient));
        assert_eq!(attached_modes(&store).await, ("wal".to_string(), 2));
    }

    /// Converting needs the file to itself. Handles converting at once can be
    /// refused without the busy handler running, so the conversion has to try
    /// again; and it waits for a reader.
    #[test]
    fn conversion_to_wal_survives_other_converters_and_a_reader() {
        let dir = scratch("attached-wal-busy");
        let file = dir.join("data.sqlite");
        let attach = |main: usize| {
            let c = Connection::open(dir.join(format!("main-{main}.sqlite"))).unwrap();
            c.busy_timeout(std::time::Duration::from_secs(30)).unwrap();
            c.execute("ATTACH DATABASE ?1 AS \"r5\"", [file.to_string_lossy()])
                .unwrap();
            c
        };
        let reset = || {
            let c = Connection::open(&file).unwrap();
            let mode: String = c
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "delete");
            c.execute_batch("CREATE TABLE IF NOT EXISTS t (a)").unwrap();
        };

        for round in 0..200 {
            reset();
            let gate = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                let converters: Vec<_> = (0..8)
                    .map(|n| {
                        let (attach, gate) = (&attach, &gate);
                        s.spawn(move || {
                            let c = attach(n);
                            gate.wait();
                            configure_attached(&c, "r5")
                        })
                    })
                    .collect();
                for converter in converters {
                    let done = converter.join().unwrap();
                    assert!(done.is_ok(), "round {round}: {done:?}");
                }
            });
        }

        reset();
        let reader = Connection::open(&file).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM t;")
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            reader.execute_batch("COMMIT").unwrap();
        });
        configure_attached(&attach(0), "r5").unwrap();
        release.join().unwrap();
    }

    async fn sampled(name: &str, types: &[&str]) -> (PathBuf, SqliteStore) {
        let mut map = (*bundled_map("r5")).clone();
        map.resources.retain(|t, _| types.contains(&t.as_str()));
        let dir = scratch(name);
        let store = SqliteStore::open(dir.join("fhir.sqlite"), Arc::new(map))
            .await
            .unwrap();
        store.init(name).await.unwrap();
        (dir, store)
    }

    fn named(id: &str, family: &str) -> serde_json::Value {
        serde_json::json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]})
    }

    /// Whichever write is waiting for the lock, it is dated when it gets it, so
    /// times rise in the order the versions were committed (`H5.4`).
    #[tokio::test]
    async fn a_writer_that_waited_is_dated_when_it_got_the_lock() {
        let (dir, store) = sampled("waited", &["Patient"]).await;
        let store = Arc::new(store);
        let audit = crate::Audit::default();
        store.put(&named("p", "One"), &audit).await.unwrap();
        for op in ["U", "D", "X"] {
            let holder = Connection::open(dir.join("fhir-r5.sqlite")).unwrap();
            holder.execute_batch("BEGIN IMMEDIATE").unwrap();
            let waiting = {
                let (store, audit) = (Arc::clone(&store), audit.clone());
                tokio::spawn(async move {
                    match op {
                        "U" => store
                            .put(&named("p", "Two"), &audit)
                            .await
                            .map(|p| p.version_id),
                        "D" => store
                            .delete("Patient", "p", &audit)
                            .await
                            .map(|v| v.unwrap()),
                        _ => store.purge("Patient", "p", &audit).await.map(|_| 0),
                    }
                })
            };
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let released = utc_micros(std::time::SystemTime::now());
            holder.execute_batch("COMMIT").unwrap();
            waiting.await.unwrap().unwrap();
            let newest = store.history("Patient", "p").await.unwrap().remove(0);
            assert_eq!(newest.op.to_string(), op);
            assert!(
                newest.last_updated >= released,
                "{op}: dated {} but the lock was free at {released}",
                newest.last_updated
            );
        }
    }

    /// A version is never dated before the one it follows, whatever the clock
    /// says: a client polling with `_since` would not receive it.
    #[tokio::test]
    async fn a_version_is_not_dated_before_the_one_it_follows() {
        const AHEAD: &str = "2999-01-01 00:00:00.000000";
        let (_dir, store) = sampled("clock-behind", &["Patient"]).await;
        let audit = crate::Audit::default();
        store.put(&named("p", "One"), &audit).await.unwrap();
        {
            let c = store.conn.lock().await;
            c.execute_batch(&format!(
                "DROP TRIGGER r5.patient_history_append_only_upd_trg_ix; \
                 UPDATE r5.patient_history SET last_updated = '{AHEAD}'"
            ))
            .unwrap();
        }
        store.put(&named("p", "Two"), &audit).await.unwrap();
        store.delete("Patient", "p", &audit).await.unwrap();
        let history = store.history("Patient", "p").await.unwrap();
        assert_eq!(history.len(), 3);
        store.purge("Patient", "p", &audit).await.unwrap();
        let tombstone = store.history("Patient", "p").await.unwrap().remove(0);
        assert_eq!(tombstone.op, 'X');
        for entry in history.iter().chain([&tombstone]) {
            assert_eq!(entry.last_updated, AHEAD, "version {}", entry.version_id);
        }
        // An unreadable time cannot be compared, so the clock is used.
        let next = next_version(Some(ChainTip {
            version_id: 1,
            last_updated: "zzz".into(),
            sha256: None,
            sha3: None,
        }))
        .unwrap();
        assert!(is_stored_instant(&next.ts), "{}", next.ts);
    }

    /// P6.7: how many statements a page costs depends on its types, not on how
    /// many resources it holds.
    #[tokio::test]
    async fn get_all_statements_do_not_grow_with_the_page() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_dir, store) = sampled("get-all-batch", &["Patient", "Basic"]).await;
        let audit = crate::Audit::default();
        let mut page = Vec::new();
        for n in 0..100 {
            let id = format!("p{n}");
            let mut patient = named(&id, &format!("Family{n}"));
            patient["extension"] =
                serde_json::json!([{"url": "http://example.org/n", "valueInteger": n}]);
            patient["contained"] = serde_json::json!([{"resourceType": "Basic", "id": format!("c{n}"),
                "code": {"text": "contained"}}]);
            store.put(&patient, &audit).await.unwrap();
            page.push(("Patient".to_string(), id));
        }
        let basic = serde_json::json!({"resourceType": "Basic", "id": "p1", "code": {"text": "b"}});
        store.put(&basic, &audit).await.unwrap();
        store.put(&named("p7", "Rewritten"), &audit).await.unwrap();

        let selects = Arc::new(AtomicUsize::new(0));
        {
            let seen = Arc::clone(&selects);
            let mut c = store.conn.lock().await;
            c.authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(ctx.action, AuthAction::Select) {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                Authorization::Allow
            }))
            .unwrap();
        }
        assert_eq!(store.get_all(&page[..5]).await.unwrap().len(), 5);
        let small = selects.swap(0, Ordering::SeqCst);
        let got = store.get_all(&page).await.unwrap();
        let large = selects.swap(0, Ordering::SeqCst);
        assert!(small > 0);
        assert_eq!(small, large, "statements for 5 and for 100 resources");

        assert_eq!(got.len(), page.len());
        for ((rtype, id), got) in page.iter().zip(&got) {
            let got = got.as_ref().unwrap();
            let one = store.get_versioned(rtype, id).await.unwrap().unwrap();
            assert_eq!(got.resource, one.resource, "{id}");
            assert_eq!(got.version_id, one.version_id, "{id}");
        }
        assert_eq!(got[7].as_ref().unwrap().version_id, 2);

        // Repeats, absences, the same id in two types, and more ids than one
        // statement binds.
        let mut mixed = vec![
            ("Patient".to_string(), "p1".to_string()),
            ("Patient".to_string(), "nobody".to_string()),
            ("Basic".to_string(), "p1".to_string()),
            ("Patient".to_string(), "p1".to_string()),
        ];
        mixed.extend((0..MAX_PARAMS).map(|n| ("Patient".to_string(), format!("absent{n}"))));
        mixed.push(("Patient".to_string(), "p99".to_string()));
        let got = store.get_all(&mixed).await.unwrap();
        assert_eq!(got.len(), mixed.len());
        let types: Vec<Option<&str>> = got[..4]
            .iter()
            .map(|g| g.as_ref().and_then(|g| g.resource["resourceType"].as_str()))
            .collect();
        assert_eq!(
            types,
            [Some("Patient"), None, Some("Basic"), Some("Patient")]
        );
        assert!(got[4..mixed.len() - 1].iter().all(Option::is_none));
        assert_eq!(got.last().unwrap().as_ref().unwrap().resource["id"], "p99");
    }

    /// P6.4, M14.37: a history page is chosen from an index alone, in order.
    #[tokio::test]
    async fn a_history_page_is_chosen_from_the_index() {
        let (_dir, store) = sampled("history-plan", &["Patient"]).await;
        let c = store.conn.lock().await;
        for since in [false, true] {
            let sql = history_keys_sql("r5", "patient_history", since, 50);
            let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let bound = since.then_some("2020-01-01 00:00:00.000000");
            let plan: Vec<String> = st
                .query_map(rusqlite::params_from_iter(bound.iter()), |r| r.get(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(plan.len(), 1, "a separate sort: {plan:?}");
            assert!(
                plan[0].contains("USING COVERING INDEX patient_history_last_updated_version_id_ix"),
                "{plan:?}"
            );
        }
    }

    /// M14.36: a reader can hold up emptying the write-ahead log. The erasure
    /// stands, and purging again finishes it.
    #[tokio::test]
    async fn a_purge_held_up_by_a_reader_is_finished_by_the_next() {
        let (dir, store) = sampled("wal-reader", &["Patient"]).await;
        let audit = crate::Audit::default();
        store.put(&named("p", "One"), &audit).await.unwrap();
        store
            .conn
            .lock()
            .await
            .busy_timeout(std::time::Duration::from_millis(50))
            .unwrap();
        let reader = Connection::open(dir.join("fhir-r5.sqlite")).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM patient")
            .unwrap();
        let wal = || {
            std::fs::metadata(dir.join("fhir-r5.sqlite-wal"))
                .unwrap()
                .len()
        };
        assert!(store.purge("Patient", "p", &audit).await.unwrap().existed);
        assert!(wal() > 0, "the reader still needs the log");
        reader.execute_batch("COMMIT").unwrap();
        assert!(!store.purge("Patient", "p", &audit).await.unwrap().existed);
        assert_eq!(wal(), 0);
    }

    /// A read the engine refuses is an error, never `Unknown`: `status` used
    /// `.ok()`, which turned any failure into "never existed" (HTTP 404).
    /// Mutation-verified: restoring `.ok()` on either query makes the
    /// matching assertion see `Ok(Unknown)`.
    #[tokio::test(flavor = "current_thread")]
    async fn status_reports_a_failed_read_as_an_error_not_unknown() {
        let dir = scratch("status-errors");
        let store = SqliteStore::open(dir.join("fhir.sqlite"), bundled_map("r5"))
            .await
            .unwrap();
        store.init("status-errors").await.unwrap();
        assert!(matches!(
            store.status("Patient", "nobody").await,
            Ok(crate::ResourceStatus::Unknown)
        ));
        for denied in ["patient", "patient_history"] {
            {
                let mut c = store.conn.lock().await;
                deny_reads_from(&mut c, denied);
            }
            let got = store.status("Patient", "nobody").await;
            assert!(got.is_err(), "denied {denied}: {got:?}");
            {
                let mut c = store.conn.lock().await;
                allow_all(&mut c);
            }
        }
    }

    // A read that fails is not a read that found nothing: reporting one as the
    // other turns a fault into "no such version" or "not installed".
    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_read_is_an_error_not_an_absence() {
        let dir = scratch("failed-reads");
        let store = SqliteStore::open(dir.join("fhir.sqlite"), bundled_map("r5"))
            .await
            .unwrap();
        store.init("failed-reads").await.unwrap();
        assert!(matches!(
            store.vread("Patient", "nobody", 1).await,
            Ok(None)
        ));
        assert!(matches!(
            store.history_canon("Patient", "nobody", 1).await,
            Ok(None)
        ));

        {
            let mut c = store.conn.lock().await;
            deny_reads_from(&mut c, "patient_history");
        }
        let version = store.vread("Patient", "nobody", 1).await;
        assert!(version.is_err(), "vread: {version:?}");
        let canon = store.history_canon("Patient", "nobody", 1).await;
        assert!(canon.is_err(), "history_canon: {canon:?}");
        {
            let mut c = store.conn.lock().await;
            allow_all(&mut c);
            deny_reads_from(&mut c, "fhir_sqlite_meta");
        }
        let checksum = store.installed_checksum().await;
        assert!(checksum.is_err(), "installed_checksum: {checksum:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn corrupted_schema_objects_surface_specific_read_and_audit_errors() {
        let dir = scratch("fault-injection");
        let store = SqliteStore::open(dir.join("fhir.sqlite"), bundled_map("r5"))
            .await
            .unwrap();
        store.init("fault-injection").await.unwrap();

        {
            let mut c = store.conn.lock().await;
            deny_reads_from(&mut c, "sqlite_master");
        }
        assert!(store.installed_checksum().await.is_err());
        assert!(store.table_count().await.is_err());
        assert!(store.upgrade("denied-metadata", false).await.is_err());
        {
            let mut c = store.conn.lock().await;
            allow_all(&mut c);
        }

        let mut probe_map = (*bundled_map("r5")).clone();
        probe_map.resources.clear();
        let probe = SqliteStore::open(dir.join("probe.sqlite"), Arc::new(probe_map))
            .await
            .unwrap();
        probe.attach().await.unwrap();
        {
            let mut c = probe.conn.lock().await;
            deny_reads_from(&mut c, "pragma_database_list");
        }
        assert!(probe.attach().await.is_err());
        assert!(probe.drop_schema().await.is_err());
        {
            let mut c = probe.conn.lock().await;
            allow_all(&mut c);
        }
        probe.drop_schema().await.unwrap();

        // An old audit envelope with one missing column must attempt a real
        // additive repair. Denying ALTER proves the repair failure is
        // contextual and transactional; removing the denial then heals it.
        {
            let c = store.conn.lock().await;
            c.execute_batch("ALTER TABLE r5.patient_history DROP COLUMN reason")
                .unwrap();
        }
        {
            use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
            let mut c = store.conn.lock().await;
            c.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::AlterTable {
                    table_name: "patient_history",
                    ..
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        }
        assert!(store.upgrade("denied-audit-column", false).await.is_err());
        {
            let mut c = store.conn.lock().await;
            allow_all(&mut c);
        }
        store.upgrade("restored-audit-column", false).await.unwrap();

        // Reconciliation is also inside the upgrade transaction. Remove one
        // schema-wide object, deny its recreation, then prove a retry heals it.
        {
            let c = store.conn.lock().await;
            c.execute_batch("DROP TABLE r5.fhir_sqlite_access_log")
                .unwrap();
        }
        {
            use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
            let mut c = store.conn.lock().await;
            c.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::CreateTable {
                    table_name: "fhir_sqlite_access_log",
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        }
        assert!(store.upgrade("denied-reconcile", false).await.is_err());
        {
            let mut c = store.conn.lock().await;
            allow_all(&mut c);
        }
        store.upgrade("restored-reconcile", false).await.unwrap();

        let mut reduced_map = (*bundled_map("r5")).clone();
        reduced_map.resources.remove("Basic").unwrap();
        let reduced = SqliteStore::open(dir.join("fhir.sqlite"), Arc::new(reduced_map))
            .await
            .unwrap();
        {
            use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
            let mut c = reduced.conn.lock().await;
            c.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::DropTable { .. } => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        }
        assert!(reduced.upgrade("denied-drop", true).await.is_err());
        {
            let mut c = reduced.conn.lock().await;
            allow_all(&mut c);
        }
        drop(reduced);

        let mut moved_map = (*bundled_map("r5")).clone();
        let patient_map = moved_map.resources.get_mut("Patient").unwrap();
        let position = patient_map.tables[0]
            .cols
            .iter()
            .position(|column| column.name == "multiple_birth_boolean")
            .unwrap();
        let column = patient_map.tables[0].cols.remove(position);
        patient_map.tables.push(Table {
            name: "patient_multiple_birth_moved".into(),
            kind: TableKind::Elem,
            path: "Patient.multipleBirth".into(),
            cols: vec![column],
            norm_cols: Vec::new(),
            adjunct_cols: Vec::new(),
        });
        let moved = SqliteStore::open(dir.join("fhir.sqlite"), Arc::new(moved_map))
            .await
            .unwrap();
        {
            let mut c = moved.conn.lock().await;
            deny_reads_from(&mut c, "patient");
        }
        assert!(moved.upgrade("denied-moved-read", true).await.is_err());
        {
            let mut c = moved.conn.lock().await;
            allow_all(&mut c);
        }
        drop(moved);

        let patient = serde_json::json!({
            "resourceType": "Patient",
            "id": "fault-patient",
            "active": true,
            "managingOrganization": {"reference": "Organization/fault-org"}
        });
        store.put(&patient, &crate::Audit::default()).await.unwrap();
        let orphan = serde_json::json!({
            "resourceType": "Patient",
            "id": "missing-history",
            "active": false
        });
        store.put(&orphan, &crate::Audit::default()).await.unwrap();

        assert!(matches!(
            store.history_canon("Missing", "x", 1).await,
            Err(StoreError::Unsupported(_))
        ));

        {
            let c = store.conn.lock().await;
            c.execute(
                "INSERT INTO r5.fhir_sqlite_countersign \
                 (rtype,id,version_id,row_mac,signed_at,actor,reason) \
                 VALUES ('Patient','fault-patient',1,'retired:00','2024-01-01T00:00:00.000000Z','tester','coverage')",
                [],
            )
            .unwrap();
            c.execute(
                "INSERT INTO r5.fhir_sqlite_erasure (token) VALUES ('fault-injection')",
                [],
            )
            .unwrap();
            c.execute(
                "DELETE FROM r5.patient_history WHERE id='missing-history'",
                [],
            )
            .unwrap();
            c.execute(
                "DELETE FROM r5.fhir_sqlite_erasure WHERE token='fault-injection'",
                [],
            )
            .unwrap();
        }
        assert_eq!(
            store
                .delete("Patient", "missing-history", &crate::Audit::default())
                .await
                .unwrap(),
            Some(1),
            "a damaged store with a live row but no history starts a fresh tombstone chain"
        );
        let subscriber = tracing_subscriber::fmt()
            .with_test_writer()
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut direct_breaks = Vec::new();
        let preimage = b"coverage-preimage";
        check_mac(
            &crate::chain::KeyRing::default(),
            &HashMap::new(),
            "Patient",
            "unknown-key",
            1,
            Some("retired:00"),
            None,
            preimage,
            &mut direct_breaks,
        );
        check_mac(
            &crate::chain::KeyRing::default(),
            &HashMap::new(),
            "Patient",
            "malformed-tag",
            1,
            Some("not-a-tag"),
            None,
            preimage,
            &mut direct_breaks,
        );
        assert!(direct_breaks.is_empty());
        assert!(store.verify_audit().await.unwrap().is_empty());
        store.emit_checkpoint("clean").await;

        {
            let c = store.conn.lock().await;
            c.execute(
                "INSERT INTO r5.fhir_sqlite_countersign \
                 (rtype,id,version_id,row_mac,signed_at,actor,reason) \
                 VALUES ('Patient','bad-version','not-an-integer','retired:00','2024-01-01T00:00:00.000000Z','tester','coverage')",
                [],
            )
            .unwrap();
        }
        assert!(store.verify_audit().await.is_err());
        {
            let c = store.conn.lock().await;
            c.execute(
                "DELETE FROM r5.fhir_sqlite_countersign WHERE id='bad-version'",
                [],
            )
            .unwrap();
        }

        {
            let c = store.conn.lock().await;
            let trigger: String = c
                .query_row(
                    "SELECT name FROM r5.sqlite_master WHERE type='trigger' \
                     AND tbl_name='patient_history' AND name LIKE '%upd%'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            c.execute_batch(&format!("DROP TRIGGER r5.\"{}\"", escape_ident(&trigger)))
                .unwrap();
            c.execute(
                "UPDATE r5.patient_history SET resource = replace(resource, '\"active\":true', '\"active\":false') \
                 WHERE id='fault-patient' AND version_id=1",
                [],
            )
            .unwrap();
        }
        assert!(!store.verify_audit().await.unwrap().is_empty());
        store.emit_checkpoint("tampered").await;

        {
            let c = store.conn.lock().await;
            c.execute_batch("DROP TABLE r5.fhir_sqlite_countersign")
                .unwrap();
        }
        assert!(store.verify_audit().await.is_err());
        store.emit_checkpoint("missing-countersigns").await;

        {
            let c = store.conn.lock().await;
            c.execute_batch("DROP TABLE r5.patient").unwrap();
        }
        assert!(store.get("Patient", "fault-patient").await.is_err());
        assert!(store.put(&patient, &crate::Audit::default()).await.is_err());
        assert!(
            store
                .delete("Patient", "fault-patient", &crate::Audit::default())
                .await
                .is_err()
        );
        let params = vec![("active".to_string(), "true".to_string())];
        assert!(
            store
                .search_full("Patient", &params, 10, 0, &[], true)
                .await
                .expect_err("count must fail after the base table is removed")
                .to_string()
                .contains("count:")
        );
        assert!(
            store
                .search_full("Patient", &params, 10, 0, &[], false)
                .await
                .expect_err("prepare must fail after the base table is removed")
                .to_string()
                .contains("preparing search:")
        );

        {
            let c = store.conn.lock().await;
            c.execute_batch("DROP TABLE r5.fhir_sqlite_access_log")
                .unwrap();
        }
        assert!(
            store
                .access_log_for("Patient", "fault-patient")
                .await
                .is_err()
        );
    }
}

/// Double any embedded quote, so an identifier cannot terminate its own quoting.
///
/// Schema names come from the generator, not from a request, so this is
/// belt-and-braces — but an identifier that is interpolated rather than bound is
/// exactly the shape that later becomes an injection when someone makes it
/// configurable.
fn escape_ident(s: &str) -> String {
    s.replace('"', "\"\"")
}

fn sqlite_err(e: rusqlite::Error) -> StoreError {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    if matches!(e.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked)) {
        return StoreError::Busy(e.to_string());
    }
    StoreError::Other(e.to_string())
}

/// Apply the durability and concurrency contract to a newly opened handle.
///
/// Kept separate from filesystem opening so each pragma failure is testable
/// with SQLite's authorizer hook; otherwise `open` can only observe failures
/// that happen before a connection exists.
fn configure_connection(c: Connection) -> Result<Connection, StoreError> {
    c.pragma_update(None, "foreign_keys", "ON").store()?;
    // Returns a row, so it is a query rather than an update.
    let _: String = c
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .store()?;
    c.pragma_update(None, "busy_timeout", 30_000).store()?;
    c.pragma_update(None, "synchronous", "FULL").store()?;
    overwrite_deleted(&c, "main")?;
    Ok(c)
}

/// M3.18: overwrite deleted content with zeros. Without this SQLite only marks
/// the space free, and what was erased stays readable in the file.
fn overwrite_deleted(c: &Connection, schema: &str) -> Result<(), StoreError> {
    let on: i64 = c
        .query_row(&format!("PRAGMA \"{schema}\".secure_delete=ON"), [], |r| {
            r.get(0)
        })
        .store()?;
    if on != 1 {
        return Err(StoreError::Other(format!(
            "{schema}: SQLite did not turn secure_delete on"
        )));
    }
    Ok(())
}

/// How long converting a database to WAL waits for it to be free.
const WAL_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// M14.20 for an attached database. The pragmas in [`configure_connection`]
/// reach only `main`, and the data is here (F-131).
fn configure_attached(c: &Connection, schema: &str) -> Result<(), StoreError> {
    let q = escape_ident(schema);
    overwrite_deleted(c, &q)?;
    let started = std::time::Instant::now();
    // Changing the mode needs the file to itself, and SQLite does not always
    // call the busy handler for it, so wait here. A file already in WAL mode
    // answers at once.
    loop {
        let answer = c.query_row(&format!("PRAGMA \"{q}\".journal_mode=WAL"), [], |r| {
            r.get::<_, String>(0)
        });
        let refused = match answer {
            Ok(mode) if mode == "wal" => break,
            Ok(mode) => StoreError::Other(format!("{schema}: journal mode stayed {mode}, not wal")),
            Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                sqlite_err(err)
            }
            Err(err) => return Err(sqlite_err(err)),
        };
        if started.elapsed() >= WAL_WAIT {
            return Err(refused);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    c.execute_batch(&format!("PRAGMA \"{q}\".synchronous=FULL"))
        .store()
}

/// Convert a driver result without repeating an error-only closure at every
/// call site. Besides keeping the adapter in one testable place, this avoids
/// LLVM attributing otherwise-successful statements solely to the closure's
/// never-taken error edge.
trait SqliteResultExt<T> {
    fn store(self) -> Result<T, StoreError>;
}

impl<T> SqliteResultExt<T> for rusqlite::Result<T> {
    fn store(self) -> Result<T, StoreError> {
        self.map_err(sqlite_err)
    }
}

fn join_err(e: tokio::task::JoinError) -> StoreError {
    StoreError::Other(format!("blocking task failed: {e}"))
}

/// The columns a table actually has, for the upgrade path's envelope diff.
///
/// `pragma_table_info` is the table-valued form, so it can be queried with the
/// schema qualified — the `PRAGMA` statement form cannot, and would silently
/// report on `main` instead, which on a multi-version database is a different
/// FHIR release's tables.
fn installed_columns(
    tx: &rusqlite::Transaction<'_>,
    schema: &str,
    table: &str,
) -> Result<std::collections::HashSet<String>, StoreError> {
    let mut stmt = tx
        .prepare(&format!(
            "SELECT name FROM \"{schema}\".pragma_table_info(?1)"
        ))
        .store()?;
    let rows = stmt.query_map([table], |r| r.get::<_, String>(0)).store()?;
    rows.collect::<Result<_, _>>().store()
}

/// What the transaction of an upgrade did.
struct Applied {
    additive: usize,
    reshredded: usize,
    refolded: usize,
}

/// The names of the indexes a schema has.
fn index_names(
    c: &Connection,
    schema: &str,
) -> Result<std::collections::HashSet<String>, StoreError> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT name FROM \"{schema}\".sqlite_master WHERE type = 'index'"
        ))
        .store()?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).store()?;
    rows.collect::<Result<_, _>>().store()
}

/// One value from the meta table, or `None` when the key is not recorded.
fn meta_value(c: &Connection, schema: &str, key: &str) -> Result<Option<String>, StoreError> {
    c.query_row(
        &format!("SELECT \"value\" FROM \"{schema}\".\"fhir_sqlite_meta\" WHERE \"key\" = ?1"),
        [key],
        |r| r.get(0),
    )
    .optional()
    .store()
}

/// What marks a folded value of this schema as out of date, or `None` when none
/// can be (`L13`). A fold version this build does not know is an error.
fn stale_marker_in(c: &Connection, schema: &str) -> Result<Option<&'static str>, StoreError> {
    let version = match meta_value(c, schema, FOLD_VERSION_KEY)? {
        // Written before the version was recorded.
        None => 1,
        Some(v) => v.parse::<u32>().map_err(|_| {
            StoreError::Other(format!(
                "schema {schema}: the recorded fold version is not a number"
            ))
        })?,
    };
    stale_fold_marker(version).map_err(|e| {
        StoreError::Other(format!(
            "schema {schema}: {e}; use the release that upgraded it, or a later one"
        ))
    })
}

/// Refold in place the stored folded values that contain `marker`, returning
/// how many distinct values there were. `fold(old)` is what folding the source
/// again would give.
fn refold_in(
    tx: &rusqlite::Transaction<'_>,
    schema: &str,
    columns: &[(String, String, String)],
    marker: &str,
) -> Result<usize, StoreError> {
    let mut total = 0usize;
    for (table, _, dst) in columns {
        let stale: Vec<String> = {
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT DISTINCT \"{dst}\" FROM \"{schema}\".\"{table}\" \
                     WHERE instr(\"{dst}\", ?1) > 0"
                ))
                .store()?;
            let rows = stmt
                .query_map([marker], |r| r.get::<_, String>(0))
                .store()?;
            rows.collect::<Result<_, _>>().store()?
        };
        if stale.is_empty() {
            continue;
        }
        let mut up = tx
            .prepare(&format!(
                "UPDATE \"{schema}\".\"{table}\" SET \"{dst}\" = ?2 WHERE \"{dst}\" = ?1"
            ))
            .store()?;
        for old in &stale {
            up.execute(rusqlite::params![old, fold(old)]).store()?;
        }
        total += stale.len();
    }
    Ok(total)
}

/// `?1, ?2, …` for a list of `n` bound values.
fn placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The column name in an `ALTER TABLE … ADD COLUMN "name" …` statement.
///
/// Parsing back what was just formatted is not elegant, but the alternative is
/// for `ddl::history_audit_columns` to return structure the other five ports do
/// not need. `None` means the statement was not the shape expected, and the
/// caller then applies it rather than skipping it — a redundant `ADD COLUMN`
/// fails loudly, whereas a skipped one loses an audit column silently.
fn added_column_name(stmt: &str) -> Option<String> {
    let rest = stmt.split_once(" ADD COLUMN \"")?.1;
    rest.split_once('"').map(|(name, _)| name.to_string())
}

/// SQLite reports every `DROP COLUMN` precondition as a bare `SQLITE_ERROR`.
///
/// It refuses to drop a column that is a primary key, is indexed, is named in a
/// trigger, or carries a `UNIQUE` constraint — all of which the generated
/// schema uses. An operator who ran with `--allow-destructive` and got
/// "SQL logic error" has no way to tell that from a bug in this code.
fn drop_column_hint(stmt: &str, err: &str) -> String {
    if stmt.contains(" DROP COLUMN ") {
        format!(
            "upgrade: {err}\nstatement was:\n{stmt}\n\
             SQLite cannot drop a column that is indexed, part of the primary key, \
             or referenced by a trigger. Dropping it needs the table rebuilt, which \
             is a migration to design rather than one to infer."
        )
    } else {
        format!("upgrade: {err}\nstatement was:\n{stmt}")
    }
}

/// The stored map asset is gzip, and the meta table's `value` is `TEXT`. Hex
/// rather than base64 so the encoding matches `fhir-postgresql` byte for byte
/// and a map asset can be lifted from one port's meta table into another's.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn map_asset_hex(map: &RelMap) -> Result<String, StoreError> {
    map_asset_hex_with(|| map.to_gz_bytes())
}

fn map_asset_hex_with(
    serialize: impl FnOnce() -> Result<Vec<u8>, serde_json::Error>,
) -> Result<String, StoreError> {
    serialize()
        .map(|bytes| hex_encode(&bytes))
        .map_err(|error| StoreError::Other(error.to_string()))
}

fn verify_reshred_identity(
    rtype: &str,
    id: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> Result<(), StoreError> {
    if fhir_sqlite_map::canon::canonicalize(before) != fhir_sqlite_map::canon::canonicalize(after) {
        return Err(StoreError::Other(format!(
            "re-shred verification failed for {rtype}/{id}: the new-shape reconstruction is not \
             byte-identical; the transaction is rolled back"
        )));
    }
    Ok(())
}

fn ensure_moved_source_empty(
    has_data: i64,
    table: &str,
    column: &str,
    destination: &str,
) -> Result<(), StoreError> {
    if has_data != 0 {
        return Err(StoreError::Other(format!(
            "re-shred left data behind in {table}.{column} (destined for {destination}); the \
             transaction is rolled back"
        )));
    }
    Ok(())
}

/// Everything `reconstruct` needs for one resource, read under `rm` — the
/// caller's choice of map, not necessarily the store's own. `get` reads
/// under the bundled map; `O10.4c`'s re-shred migration reads under the
/// *stored* old map, which is the whole point of the extraction.
fn fetch_recon_input(
    c: &rusqlite::Connection,
    s: &str,
    rm: &fhir_sqlite_map::model::ResourceMap,
    id: &str,
) -> Result<fhir_sqlite_map::reconstruct::ReconIn, StoreError> {
    fetch_recon_inputs(c, s, rm, &[id])?
        .remove(id)
        .ok_or_else(unread_owner)
}

type ReconInputs = std::collections::HashMap<String, fhir_sqlite_map::reconstruct::ReconIn>;

/// [`fetch_recon_input`] for at most [`MAX_PARAMS`] resources of one type, with
/// one statement for each table. Every id gets an entry.
fn fetch_recon_inputs(
    c: &rusqlite::Connection,
    s: &str,
    rm: &fhir_sqlite_map::model::ResourceMap,
    ids: &[&str],
) -> Result<ReconInputs, StoreError> {
    use fhir_sqlite_map::reconstruct::ReconIn;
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
    let marks = placeholders(ids.len());

    for (ti, t) in rm.tables.iter().enumerate() {
        match t.kind {
            TableKind::Base | TableKind::Elem => {
                // Carry each column's declared type, not just its name:
                // rendering a cell back to its text image needs it
                // (see `cell_text`).
                let cols: Vec<(String, ColTy)> =
                    t.cols.iter().map(|c| (c.name.clone(), c.ty)).collect();
                let (key_col, want_ords) = match t.kind {
                    TableKind::Base => ("id", false),
                    _ => ("rid", true),
                };
                // A table with no data columns still has rows worth reading:
                // their existence is what says the element was present at all.
                let mut select = vec![format!("\"{key_col}\"")];
                if want_ords {
                    select.push("\"ords\"".to_string());
                }
                select.extend(cols.iter().map(|(c, _)| format!("\"{c}\"")));
                let sql = format!(
                    "SELECT {} FROM \"{s}\".\"{}\" WHERE \"{key_col}\" IN ({marks})",
                    select.join(", "),
                    t.name
                );
                let mut st = c.prepare(&sql).store()?;
                for (rid, row) in query_recon_rows(&mut st, ids, &cols, want_ords)? {
                    input_of(&mut inputs, &rid)?.tables[ti].push(row);
                }
            }
            TableKind::Ext => {
                let mut st = c
                    .prepare(&format!(
                        "SELECT \"rid\", \"path\", \"ords\", \"modifier\", \"ext_ord\", \"url\", \
                                \"leaf\", \"v_kind\", \"v_text\", \"v_num\", \"v_bool\" \
                         FROM \"{s}\".\"{}\" WHERE \"rid\" IN ({marks})",
                        t.name
                    ))
                    .store()?;
                for (rid, row) in query_ext_rows(&mut st, ids)? {
                    input_of(&mut inputs, &rid)?.ext.push(row);
                }
            }
            TableKind::Deep => {
                let mut st = c
                    .prepare(&format!(
                        "SELECT \"rid\", \"path\", \"ords\", \"leaf\", \"v_kind\", \"v_text\", \
                                \"v_num\", \"v_bool\" \
                         FROM \"{s}\".\"{}\" WHERE \"rid\" IN ({marks})",
                        t.name
                    ))
                    .store()?;
                for (rid, row) in query_deep_rows(&mut st, ids)? {
                    input_of(&mut inputs, &rid)?.deep.push(row);
                }
            }
            TableKind::Contained => {
                let mut st = c
                    .prepare(&format!(
                        "SELECT \"rid\", \"ord\", \"resource\" FROM \"{s}\".\"{}\" \
                         WHERE \"rid\" IN ({marks})",
                        t.name
                    ))
                    .store()?;
                for (rid, row) in query_contained_rows(&mut st, ids)? {
                    input_of(&mut inputs, &rid)?.contained.push(row);
                }
            }
            TableKind::History => {}
        }
    }

    Ok(inputs)
}

fn input_of<'a>(
    inputs: &'a mut ReconInputs,
    rid: &str,
) -> Result<&'a mut fhir_sqlite_map::reconstruct::ReconIn, StoreError> {
    inputs.get_mut(rid).ok_or_else(unread_owner)
}

fn unread_owner() -> StoreError {
    StoreError::Other("a stored row belongs to a resource that was not asked for".into())
}

/// Parse a stored ordinal image; a malformed one is corrupt stored data
/// (RCA-IN-6) and fails the read, never an empty ordinal list.
fn ords_from_image(idx: usize, image: &str) -> rusqlite::Result<Vec<i16>> {
    parse_ords(image).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn query_recon_rows(
    statement: &mut rusqlite::Statement<'_>,
    ids: &[&str],
    columns: &[(String, ColTy)],
    want_ords: bool,
) -> Result<Vec<(String, fhir_sqlite_map::reconstruct::InRow)>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(ids), |row| {
            let mut ords = Vec::new();
            let mut offset = 1usize;
            if want_ords {
                let image: String = row.get(1)?;
                ords = ords_from_image(1, &image)?;
                offset = 2;
            }
            let mut values = std::collections::HashMap::new();
            for (index, (name, ty)) in columns.iter().enumerate() {
                let index = index + offset;
                if let Some(value) = cell_text(row.get_ref(index)?, *ty, index, name)? {
                    values.insert(name.clone(), value);
                }
            }
            Ok((
                row.get(0)?,
                fhir_sqlite_map::reconstruct::InRow { ords, cols: values },
            ))
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

fn query_ext_rows(
    statement: &mut rusqlite::Statement<'_>,
    ids: &[&str],
) -> Result<Vec<(String, fhir_sqlite_map::shred::ExtRow)>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(ids), |row| {
            let ext = fhir_sqlite_map::shred::ExtRow {
                path: row.get(1)?,
                ords: ords_from_image(2, &row.get::<_, String>(2)?)?,
                modifier: row.get::<_, i64>(3)? != 0,
                ext_ord: row.get(4)?,
                url: row.get(5)?,
                leaf: row.get(6)?,
                val: leaf_from_cols(
                    &row.get::<_, String>(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get::<_, Option<i64>>(10)?,
                ),
            };
            Ok((row.get(0)?, ext))
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

fn query_deep_rows(
    statement: &mut rusqlite::Statement<'_>,
    ids: &[&str],
) -> Result<Vec<(String, fhir_sqlite_map::shred::DeepRow)>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(ids), |row| {
            let deep = fhir_sqlite_map::shred::DeepRow {
                path: row.get(1)?,
                ords: ords_from_image(2, &row.get::<_, String>(2)?)?,
                leaf: row.get(3)?,
                val: leaf_from_cols(
                    &row.get::<_, String>(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get::<_, Option<i64>>(7)?,
                ),
            };
            Ok((row.get(0)?, deep))
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

/// `(rid, (ord, resource))` for each contained resource.
type ContainedRow = (String, (i16, serde_json::Value));

fn query_contained_rows(
    statement: &mut rusqlite::Statement<'_>,
    ids: &[&str],
) -> Result<Vec<ContainedRow>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(ids), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i16>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .store()?;
    let mut values = Vec::new();
    for row in rows {
        let (rid, ordinal, raw) = row.store()?;
        let value = serde_json::from_str(&raw)
            .map_err(|error| StoreError::Other(format!("contained: {error}")))?;
        values.push((rid, (ordinal, value)));
    }
    Ok(values)
}

// ---------------------------------------------------------------- write & read

/// What a `put` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutKind {
    Created,
    Updated,
}

/// Outcome of a `put`: which resource, at which version, and whether it existed.
#[derive(Debug, Clone)]
pub struct Put {
    pub id: String,
    pub version_id: i64,
    /// When the version was written (UTC).
    pub last_updated: String,
    pub kind: PutKind,
}

impl SqliteStore {
    /// Store a resource, appending a history row with its hash chain.
    ///
    /// One `BEGIN IMMEDIATE` transaction covers the whole operation. That is
    /// both the isolation and the serialization: SQLite admits a single writer,
    /// so taking the write lock up front is what `pg_advisory_xact_lock` and
    /// `SELECT … FOR UPDATE` were buying in the PostgreSQL store (M14.18).
    ///
    /// A rewrite deletes the base row first and lets `ON DELETE CASCADE` clear
    /// the children, which is why `foreign_keys=ON` in `open` is load-bearing
    /// rather than hygiene. History is untouched by that delete — it has no
    /// foreign key to the base table, precisely so that it survives.
    pub async fn put(
        &self,
        resource: &serde_json::Value,
        audit: &crate::Audit,
    ) -> Result<Put, StoreError> {
        self.attach().await?;
        let prepared = self.prepare_put(resource)?;
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| put_in_tx(tx, &prepared, &audit, signing.as_ref()))
            .await
    }

    /// Everything a write can work out before it holds the write lock: the
    /// shredded rows, the canonical bytes and the table names. Kept outside the
    /// transaction so that time spent here is not time other writers wait.
    fn prepare_put(&self, resource: &serde_json::Value) -> Result<PreparedPut, StoreError> {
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

        // `?` rather than flattening to `Other`: `StoreError::Shred` exists so a
        // caller can tell a rejected *resource* from a failed *store*. Rendering
        // it as a string erases that, and every bad submission then looks like
        // an internal fault — a 500 where the truth is a 400 (audit F-23).
        let out = fhir_sqlite_map::shred::shred_in_map(&self.map, rm, resource)?;
        let id = out
            .id
            .clone()
            .ok_or_else(|| StoreError::Other("resource has no id".into()))?;

        // The bytes the chain commits to are computed *here*, in Rust, not by
        // the database (M14.15/spec 14). The PostgreSQL store asked the server
        // for `(($1::text)::jsonb)::text`; no other engine reproduces those
        // bytes, so a chain written by one dialect could never be verified by
        // another. `canon::canonicalize` is dialect-independent by construction.
        let canon = fhir_sqlite_map::canon::canonicalize(resource);

        let plan = InsertPlan::build(rm, &out, &id)?;
        let schema = self.map.schema.clone();
        let hist = rm
            .find_table(fhir_sqlite_map::model::TableKind::History)
            .map(|(_, t)| t.name.clone())
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
        let base = rm.base_table().name.clone();
        Ok(PreparedPut {
            id,
            canon,
            plan,
            schema,
            hist,
            base,
        })
    }

    /// Run `work` on this connection inside one `BEGIN IMMEDIATE` transaction,
    /// committing only if it succeeds (M14.19a).
    ///
    /// The write lock is taken before `work` reads anything, so whatever it
    /// decides from (a version precondition, a criteria match) cannot change
    /// before it writes, whether the other writer is another task, another
    /// handle or another process. A second writer waits in `BEGIN` for up to
    /// `busy_timeout`, then reads the committed result.
    async fn write_transaction<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, StoreError> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<T, StoreError> {
            let mut c = conn.blocking_lock();
            let tx = c
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .store()?;
            let out = work(&tx)?;
            tx.commit().store()?;
            Ok(out)
        })
        .await
        .map_err(join_err)?
    }

    /// Read a resource back, reconstructed from its rows.
    ///
    /// `Ok(None)` for absent. Every child table is read with a single
    /// `WHERE rid = ?` and reconstruction is order-insensitive, so no ordering
    /// clause is needed — see the `ords` rationale in spec M14.7.
    pub async fn get(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        Ok(self.read_current(rtype, id).await?.map(|g| g.resource))
    }

    /// The current resource and its `version_id`, both read inside one
    /// snapshot — the body of [`Self::get`] and of [`Self::get_versioned`].
    async fn read_current(&self, rtype: &str, id: &str) -> Result<Option<crate::Got>, StoreError> {
        self.attach().await?;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?
            .clone();
        let schema = self.map.schema.clone();
        let id = id.to_string();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<Option<crate::Got>, StoreError> {
            let guard = conn.blocking_lock();

            // R4.5: one snapshot for the whole reconstruction.
            //
            // A read touches the base table and every child table as separate
            // statements. Outside a transaction each statement gets its own WAL
            // snapshot, so a writer committing between them yields a resource
            // that never existed — base columns from one version, child rows
            // from the next. Holding this store's connection mutex hides that
            // from a single handle and does nothing about a second connection,
            // which is an ordinary deployment shape.
            //
            // It was not hypothetical: a reader on a second handle observed
            // `patient_name` from version 8 beside `patient_telecom` from
            // version 12 (audit F-21). WAL makes a consistent read *possible*,
            // which M14.19 already said; it does not take one for you.
            //
            // Deferred rather than immediate: this is read-only and must not
            // take a write lock, and a deferred transaction pins its snapshot
            // at the first statement — which is the one below.
            let tx = guard.unchecked_transaction().store()?;
            let s = escape_ident(&schema);
            read_current_in(&tx, &s, &rm, &id)
        })
        .await
        .map_err(join_err)?
    }

    /// The canonical bytes recorded for a version, as stored.
    ///
    /// Exposed so a verifier can rehash exactly what was signed rather than
    /// re-deriving it from a reconstructed resource, which would beg the
    /// question the audit chain exists to answer.
    pub async fn history_canon(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<String>, StoreError> {
        self.attach().await?;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let hist = rm
            .find_table(fhir_sqlite_map::model::TableKind::History)
            .map(|(_, t)| t.name.clone())
            .ok_or_else(|| StoreError::Other("no history table".into()))?;
        let schema = self.map.schema.clone();
        let id = id.to_string();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Option<String>, StoreError> {
            let c = conn.blocking_lock();
            Ok(c.query_row(
                &format!(
                    "SELECT \"resource\" FROM \"{}\".\"{hist}\" WHERE \"id\" = ?1 AND \"version_id\" = ?2",
                    escape_ident(&schema)
                ),
                rusqlite::params![&id, version_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .store()?
            .flatten())
        })
        .await
        .map_err(join_err)?
    }
}

/// Reconstruct one resource and its `version_id` on an existing read
/// connection or transaction so callers can share a single WAL snapshot
/// (`db:R4.5`, F-163).
fn read_current_in(
    c: &rusqlite::Connection,
    s: &str,
    rm: &fhir_sqlite_map::model::ResourceMap,
    id: &str,
) -> Result<Option<crate::Got>, StoreError> {
    Ok(read_many_in(c, s, rm, &[id])?.remove(id))
}

/// The current resources among `ids`, by id; an id with none is left out.
///
/// Each table is read once for every [`MAX_PARAMS`] ids, so the number of
/// statements does not grow with the page (P6.7).
fn read_many_in(
    c: &rusqlite::Connection,
    s: &str,
    rm: &fhir_sqlite_map::model::ResourceMap,
    ids: &[&str],
) -> Result<std::collections::HashMap<String, crate::Got>, StoreError> {
    let base = &rm.base_table().name;
    let mut out = std::collections::HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PARAMS) {
        // The versions come from the same snapshot as the bodies: read
        // separately, a write between the two paired an older body with a newer
        // version, which a caller then sends back as its `If-Match`.
        let mut st = c
            .prepare(&format!(
                "SELECT \"id\", \"version_id\", \"last_updated\" FROM \"{s}\".\"{base}\" \
                 WHERE \"id\" IN ({})",
                placeholders(chunk.len())
            ))
            .store()?;
        let versions: Vec<(String, i64, String)> = st
            .query_map(rusqlite::params_from_iter(chunk), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .store()?
            .collect::<Result<_, _>>()
            .store()?;
        if versions.is_empty() {
            continue;
        }

        let present: Vec<&str> = versions.iter().map(|(id, ..)| id.as_str()).collect();
        let mut inputs = fetch_recon_inputs(c, s, rm, &present)?;
        for (id, version_id, last_updated) in versions {
            let input = inputs.remove(&id).ok_or_else(unread_owner)?;
            // `?` rather than flattening to `Other`, and here it matters more
            // than on the write side: reconstruction audits row consumption and
            // reports a residue as an integrity error (R4.7). That is the signal
            // that says stored data went unread — exactly what F-20 produced —
            // and a generic string makes it indistinguishable from an I/O
            // hiccup (audit F-23).
            let resource = fhir_sqlite_map::reconstruct::reconstruct(rm, &input, Some(&id))?;
            out.insert(
                id,
                crate::Got {
                    resource,
                    version_id,
                    last_updated,
                },
            );
        }
    }
    Ok(out)
}

/// A write that has been shredded and is waiting for the write lock.
struct PreparedPut {
    id: String,
    canon: String,
    plan: InsertPlan,
    schema: String,
    hist: String,
    base: String,
}

/// The body of a create-or-update, inside the caller's write transaction.
fn put_in_tx(
    tx: &rusqlite::Transaction<'_>,
    prepared: &PreparedPut,
    audit: &crate::Audit,
    signing: Option<&crate::chain::ChainKey>,
) -> Result<Put, StoreError> {
    let PreparedPut {
        id,
        canon,
        plan,
        schema,
        hist,
        base,
    } = prepared;
    let s = escape_ident(schema);

    // Previous version and chain tips, from history rather than the base
    // row: history is the record that cannot be deleted, so it is the
    // authority on what version number comes next even for a resource
    // that was deleted and is being recreated.
    let NextVersion {
        version_id,
        ts,
        prev_sha256,
        prev_sha3,
    } = next_version(chain_tip(tx, &s, hist, id)?)?;

    let existed: i64 = tx
        .query_row(
            &format!("SELECT count(*) FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
            [&id],
            |r| r.get(0),
        )
        .store()?;
    if existed > 0 {
        tx.execute(
            &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
            [&id],
        )
        .store()?;
    }

    plan.apply(tx, &s, version_id, &ts)?;

    // 'C' and 'U' are distinct in the history op column; recording every
    // version as an update would lose the distinction, and the op is part
    // of the hashed preimage, so it cannot be corrected later.
    let op = if existed > 0 { "U" } else { "C" };
    let pre = crate::chain::preimage(id, version_id, &ts, op, Some(canon), audit.into());
    let (row_hash, row_hash_sha3) =
        crate::chain::link(prev_sha256.as_deref(), prev_sha3.as_deref(), &pre);
    let row_mac = signing
        .as_ref()
        .map(|k| crate::chain::mac(k, prev_sha256.as_deref(), &pre));

    tx.execute(
        &format!(
            "INSERT INTO \"{s}\".\"{hist}\" \
                   (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                    \"actor\", \"actor_source\", \"client\", \"request_id\", \"reason\", \
                    \"prev_hash\", \"row_hash\", \"prev_hash_sha3\", \"row_hash_sha3\", \
                    \"row_mac\") \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)"
        ),
        rusqlite::params![
            &id,
            version_id,
            &ts,
            op,
            // The canonical bytes are what is stored, so what is read
            // back is exactly what was signed. Storing the submitted
            // text instead would make verification depend on the
            // client's key order and whitespace.
            &canon,
            &audit.actor,
            &audit.actor_source,
            &audit.client,
            &audit.request_id,
            &audit.reason,
            &prev_sha256,
            &row_hash,
            &prev_sha3,
            &row_hash_sha3,
            &row_mac,
        ],
    )
    .store()?;

    Ok(Put {
        id: id.clone(),
        version_id,
        last_updated: ts,
        kind: if existed > 0 {
            PutKind::Updated
        } else {
            PutKind::Created
        },
    })
}

/// Where one resource type's current rows and history live.
struct Target {
    schema: String,
    base: String,
    hist: String,
}

/// The body of a delete, inside the caller's write transaction. `None` when
/// there was no current version to delete; nothing is written then.
fn delete_in_tx(
    tx: &rusqlite::Transaction<'_>,
    target: &Target,
    id: &str,
    audit: &crate::Audit,
    signing: Option<&crate::chain::ChainKey>,
) -> Result<Option<i64>, StoreError> {
    let Target { schema, base, hist } = target;
    let s = escape_ident(schema);

    let present: i64 = tx
        .query_row(
            &format!("SELECT count(*) FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
            [&id],
            |r| r.get(0),
        )
        .store()?;
    if present == 0 {
        return Ok(None);
    }

    let NextVersion {
        version_id,
        ts,
        prev_sha256: prev_256,
        prev_sha3: prev_3,
    } = next_version(chain_tip(tx, &s, hist, id)?)?;

    tx.execute(
        &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
        [&id],
    )
    .store()?;

    // No resource in the preimage: there is no content to commit to, and
    // an empty string is what `preimage` substitutes for `None`, so a
    // tombstone still extends the chain.
    let pre = crate::chain::preimage(id, version_id, &ts, "D", None, audit.into());
    let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
    let row_mac = signing
        .as_ref()
        .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

    tx.execute(
        &format!(
            "INSERT INTO \"{s}\".\"{hist}\" \
                   (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                    \"actor\", \"actor_source\", \"client\", \"request_id\", \"reason\", \
                    \"prev_hash\", \"row_hash\", \"prev_hash_sha3\", \"row_hash_sha3\", \
                    \"row_mac\") \
                 VALUES (?1,?2,?3,'D',NULL,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"
        ),
        rusqlite::params![
            &id,
            version_id,
            &ts,
            &audit.actor,
            &audit.actor_source,
            &audit.client,
            &audit.request_id,
            &audit.reason,
            &prev_256,
            &row_hash,
            &prev_3,
            &row_sha3,
            &row_mac,
        ],
    )
    .store()?;

    Ok(Some(version_id))
}

/// The newest history row of `id`, or `None` when it has no history.
fn chain_tip(
    c: &Connection,
    s: &str,
    hist: &str,
    id: &str,
) -> Result<Option<ChainTip>, StoreError> {
    c.query_row(
        &format!(
            "SELECT \"version_id\", \"last_updated\", \"row_hash\", \"row_hash_sha3\" \
             FROM \"{s}\".\"{hist}\" WHERE \"id\" = ?1 ORDER BY \"version_id\" DESC LIMIT 1"
        ),
        [id],
        |r| {
            Ok(ChainTip {
                version_id: r.get(0)?,
                last_updated: r.get(1)?,
                sha256: r.get(2)?,
                sha3: r.get(3)?,
            })
        },
    )
    .optional()
    .store()
}

/// What the version after a chain tip records.
struct NextVersion {
    version_id: i64,
    ts: String,
    prev_sha256: Option<Vec<u8>>,
    prev_sha3: Option<Vec<u8>>,
}

/// Number and date the version that follows `tip`. The caller holds the write
/// lock, so a writer that had to wait is dated when it got the lock.
fn next_version(tip: Option<ChainTip>) -> Result<NextVersion, StoreError> {
    let now = utc_micros(std::time::SystemTime::now());
    let Some(tip) = tip else {
        return Ok(NextVersion {
            version_id: 1,
            ts: now,
            prev_sha256: None,
            prev_sha3: None,
        });
    };
    // Never earlier than the version before it, even if the clock was set
    // back: a client polling `_since` the newest time it saw would miss it.
    let ts = if is_stored_instant(&tip.last_updated) && tip.last_updated > now {
        tip.last_updated
    } else {
        now
    };
    Ok(NextVersion {
        version_id: tip
            .version_id
            .checked_add(1)
            .ok_or_else(|| StoreError::Unsupported("version_id overflow".into()))?,
        ts,
        prev_sha256: tip.sha256,
        prev_sha3: tip.sha3,
    })
}

/// Whether `id` is live, deleted or unknown, read on `c`. The caller supplies
/// the transaction that makes the two statements one observation.
fn status_in(
    c: &rusqlite::Connection,
    target: &Target,
    id: &str,
) -> Result<crate::ResourceStatus, StoreError> {
    use rusqlite::OptionalExtension as _;
    let Target { schema, base, hist } = target;
    let s = escape_ident(schema);
    // `.optional()`, not `.ok()`: no row is "absent", but a failed read is an
    // error. `.ok()` reported any SQL failure as Unknown — a 404 for a
    // resource the store simply could not read.
    let live: Option<i64> = c
        .query_row(
            &format!("SELECT \"version_id\" FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
            [id],
            |r| r.get(0),
        )
        .optional()
        .store()?;
    if let Some(v) = live {
        return Ok(crate::ResourceStatus::Active(v));
    }
    let tomb: Option<i64> = c
        .query_row(
            &format!(
                "SELECT \"version_id\" FROM \"{s}\".\"{hist}\" \
                 WHERE \"id\" = ?1 ORDER BY \"version_id\" DESC LIMIT 1"
            ),
            [id],
            |r| r.get(0),
        )
        .optional()
        .store()?;
    Ok(match tomb {
        Some(v) => crate::ResourceStatus::Deleted(v),
        None => crate::ResourceStatus::Unknown,
    })
}

/// The version precondition shared by guarded writes and guarded deletes
/// (`H5.4a`, `H5.4c`, `H5.4e`). `0` means "no active current resource exists at
/// this id": it accepts both `Unknown` and `Deleted(_)`, failing with
/// [`StoreError::Conflict`] only when an `Active` row exists.
fn check_expected(status: &crate::ResourceStatus, expected: i64) -> Result<(), StoreError> {
    let found = match *status {
        crate::ResourceStatus::Active(v) if v == expected => return Ok(()),
        crate::ResourceStatus::Unknown | crate::ResourceStatus::Deleted(_) if expected == 0 => {
            return Ok(());
        }
        crate::ResourceStatus::Active(v) | crate::ResourceStatus::Deleted(v) => v,
        crate::ResourceStatus::Unknown => 0,
    };
    Err(StoreError::Conflict { expected, found })
}

/// Ids matching compiled conditional criteria, on the caller's connection so
/// that the match and what follows from it share one transaction.
fn matching_in(
    c: &rusqlite::Connection,
    q: &crate::sqlite_search::CompiledQuery,
) -> Result<Vec<String>, StoreError> {
    let mut st = c
        .prepare(&q.sql)
        .map_err(|e| StoreError::Other(format!("preparing search: {e}\n{}", q.sql)))?;
    query_search_ids(&mut st, &q.binds, &q.sql)
}

/// Rebuild a `LeafVal` from its four stored column images.
fn leaf_from_cols(
    kind: &str,
    text: Option<String>,
    num: Option<String>,
    b: Option<i64>,
) -> fhir_sqlite_map::value::LeafVal {
    use fhir_sqlite_map::value::LeafVal;
    match kind {
        "s" => LeafVal::Str(text.unwrap_or_default()),
        "n" => LeafVal::Num(num.unwrap_or_default()),
        "b" => LeafVal::Bool(b.unwrap_or(0) != 0),
        _ => LeafVal::Null,
    }
}

/// `YYYY-MM-DD HH:MM:SS.ffffff`, UTC, fixed width.
///
/// Fixed width is the point: these are compared as text (M14.12), so a variable
/// number of fractional digits would make lexicographic and chronological order
/// disagree. Rendered without a chrono dependency, which the crate does not have.
fn utc_micros(t: std::time::SystemTime) -> String {
    render_utc_micros(t).unwrap_or_else(|| UTC_MICROS_FALLBACK.to_string())
}

/// Fallback for [`utc_micros`] (RCA-NONE-3): the Unix epoch, rendered.
///
/// Why it is correct: a clock before 1970 has no `Duration` since the epoch
/// and has always rendered as the epoch, so the stored text stays fixed width
/// and comparable. A date outside `i64` days cannot come from a real clock;
/// it renders the same way rather than panicking.
const UTC_MICROS_FALLBACK: &str = "1970-01-01 00:00:00.000000";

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
        "{y:04}-{m:02}-{dd:02} {hh:02}:{mm:02}:{ss:02}.{micros:06}"
    ))
}

/// A `_since` cutoff in the form `last_updated` is stored in, so that the
/// textual `>=` in [`SqliteStore::history_page`] is a chronological one.
///
/// Stored stamps are `YYYY-MM-DD HH:MM:SS.ffffff` UTC ([`render_utc_micros`]);
/// callers pass RFC 3339 (`fhir-axum`'s `_since`, `SV2.17`). Compared as
/// given, `' '` sorts below `'T'`, so every version on the cutoff's own date
/// compared low and was dropped. An RFC 3339 instant is converted (offset
/// applied; a fraction finer than a microsecond rounds *up*, so at-or-after
/// never admits a version before the cutoff). The stored form passes through.
/// Anything else is refused rather than compared as text.
fn since_cutoff(v: &str) -> Result<String, StoreError> {
    if is_stored_instant(v) {
        return Ok(v.to_string());
    }
    let refuse = || {
        StoreError::Unsupported(
            "history since must be an RFC 3339 instant with an offset".to_string(),
        )
    };
    let (secs, micros) = parse_rfc3339_micros(v).ok_or_else(refuse)?;
    // Nothing is stored before the epoch (`UTC_MICROS_FALLBACK`), so an
    // earlier cutoff admits everything, exactly as the epoch does.
    let Ok(secs) = u64::try_from(secs) else {
        return Ok(UTC_MICROS_FALLBACK.to_string());
    };
    std::time::UNIX_EPOCH
        .checked_add(std::time::Duration::new(secs, micros * 1000))
        .and_then(render_utc_micros)
        .ok_or_else(refuse)
}

/// Whether `v` is already in the stored `YYYY-MM-DD HH:MM:SS.ffffff` form.
fn is_stored_instant(v: &str) -> bool {
    v.len() == 26
        && v.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            10 => c == b' ',
            13 | 16 => c == b':',
            19 => c == b'.',
            _ => c.is_ascii_digit(),
        })
}

/// An RFC 3339 instant (`YYYY-MM-DDTHH:MM:SS[.f+](Z|±HH:MM)`) as seconds
/// since the epoch and microseconds, or `None` if it is not one — including a
/// calendar date that does not exist, such as February 30th.
fn parse_rfc3339_micros(v: &str) -> Option<(i64, u32)> {
    fn digits(s: &str) -> Option<i64> {
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    }
    let b = v.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let field = |r: std::ops::Range<usize>| v.get(r).and_then(digits);
    let (y, mo, d) = (field(0..4)?, field(5..7)?, field(8..10)?);
    let (h, mi, s) = (field(11..13)?, field(14..16)?, field(17..19)?);
    let mut rest = v.get(19..)?;
    let mut micros: i64 = 0;
    if let Some(f) = rest.strip_prefix('.') {
        let n = f.bytes().take_while(u8::is_ascii_digit).count();
        let frac = f.get(..n).filter(|x| !x.is_empty())?;
        let head: String = frac.chars().chain(std::iter::repeat('0')).take(6).collect();
        micros = digits(&head)?;
        if frac.bytes().skip(6).any(|c| c != b'0') {
            micros += 1;
        }
        rest = f.get(n..)?;
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            let (oh, om) = (digits(rest.get(1..3)?)?, digits(rest.get(4..6)?)?);
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let (mo, d) = (u32::try_from(mo).ok()?, u32::try_from(d).ok()?);
    let days = days_from_civil(y, mo, d);
    if civil_from_days(days) != Some((y, mo, d)) {
        return None;
    }
    let mut secs = days * 86_400 + h * 3600 + mi * 60 + s - offset;
    if micros == 1_000_000 {
        secs += 1;
        micros = 0;
    }
    Some((secs, u32::try_from(micros).ok()?))
}

/// Howard Hinnant's `days_from_civil`, the inverse of [`civil_from_days`],
/// for the four-digit years an RFC 3339 instant can name.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let (m, d) = (i64::from(m), i64::from(d));
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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

/// The rows one resource turns into, rendered as bound statements.
///
/// Built outside the transaction so that time spent formatting SQL is not time
/// holding the write lock — with one writer, that lock is the whole system's
/// throughput.
struct InsertPlan {
    id: String,
    /// `(table name, column names, per-row values)`
    batches: Vec<(String, Vec<String>, Vec<Vec<rusqlite::types::Value>>)>,
    base_table: String,
    base_cols: Vec<String>,
    base_vals: Vec<rusqlite::types::Value>,
}

impl InsertPlan {
    fn build(
        rm: &fhir_sqlite_map::model::ResourceMap,
        out: &fhir_sqlite_map::shred::ShredOut,
        id: &str,
    ) -> Result<Self, StoreError> {
        use fhir_sqlite_map::model::TableKind;
        use rusqlite::types::Value as V;

        let mut plan = Self {
            id: id.to_string(),
            batches: Vec::new(),
            base_table: rm.base_table().name.clone(),
            base_cols: Vec::new(),
            base_vals: Vec::new(),
        };

        // Group element rows by table, so each table is one multi-row insert
        // rather than one statement per row.
        let mut by_table: std::collections::BTreeMap<u32, Vec<&fhir_sqlite_map::shred::Row>> =
            std::collections::BTreeMap::new();
        for r in &out.rows {
            by_table.entry(r.table).or_default().push(r);
        }

        for (ti, rows) in by_table {
            let t = &rm.tables[fhir_sqlite_map::model::index(ti)];
            match t.kind {
                TableKind::Base => {
                    let r = rows[0];
                    for (name, v) in &r.cols {
                        plan.base_cols.push(name.clone());
                        plan.base_vals.push(sqlval(v));
                    }
                }
                TableKind::Elem => {
                    // The column union across the batch: a row that did not set
                    // a column binds NULL for it.
                    let mut names: Vec<String> = Vec::new();
                    for r in &rows {
                        for (n, _) in &r.cols {
                            if !names.contains(n) {
                                names.push(n.clone());
                            }
                        }
                    }
                    let mut cols = vec!["rid".to_string(), "ords".to_string()];
                    cols.extend(names.clone());
                    let mut vals = Vec::new();
                    for r in &rows {
                        let mut row = vec![V::Text(id.to_string()), V::Text(fmt_ords(&r.ords))];
                        for n in &names {
                            row.push(
                                r.cols
                                    .iter()
                                    .find(|(c, _)| c == n)
                                    .map(|(_, v)| sqlval(v))
                                    .unwrap_or(V::Null),
                            );
                        }
                        vals.push(row);
                    }
                    plan.batches.push((t.name.clone(), cols, vals));
                }
                _ => {}
            }
        }

        // Extensions, spill, and contained come from their own lists rather than
        // from `rows`.
        if let Some((_, t)) = rm.find_table(TableKind::Ext)
            && !out.ext.is_empty()
        {
            let cols = [
                "rid", "path", "ords", "modifier", "ext_ord", "url", "leaf", "v_kind", "v_text",
                "v_num", "v_bool",
            ]
            .map(String::from)
            .to_vec();
            let vals = out
                .ext
                .iter()
                .map(|e| {
                    let (kind, text, num, b) = e.val.cols();
                    vec![
                        V::Text(id.to_string()),
                        V::Text(e.path.clone()),
                        V::Text(fmt_ords(&e.ords)),
                        V::Integer(i64::from(e.modifier)),
                        V::Integer(i64::from(e.ext_ord)),
                        opt_text(e.url.as_deref()),
                        V::Text(e.leaf.clone()),
                        V::Text(kind.to_string()),
                        opt_text(text),
                        opt_text(num),
                        b.map_or(V::Null, |x| V::Integer(i64::from(x))),
                    ]
                })
                .collect();
            plan.batches.push((t.name.clone(), cols, vals));
        }

        if let Some((_, t)) = rm.find_table(TableKind::Deep)
            && !out.deep.is_empty()
        {
            let cols = [
                "rid", "path", "ords", "leaf", "v_kind", "v_text", "v_num", "v_bool",
            ]
            .map(String::from)
            .to_vec();
            let vals = out
                .deep
                .iter()
                .map(|d| {
                    let (kind, text, num, b) = d.val.cols();
                    vec![
                        V::Text(id.to_string()),
                        V::Text(d.path.clone()),
                        V::Text(fmt_ords(&d.ords)),
                        V::Text(d.leaf.clone()),
                        V::Text(kind.to_string()),
                        opt_text(text),
                        opt_text(num),
                        b.map_or(V::Null, |x| V::Integer(i64::from(x))),
                    ]
                })
                .collect();
            plan.batches.push((t.name.clone(), cols, vals));
        }

        if let Some((_, t)) = rm.find_table(TableKind::Contained)
            && !out.contained.is_empty()
        {
            let cols = ["rid", "ord", "resource"].map(String::from).to_vec();
            let vals = out
                .contained
                .iter()
                .map(|(ord, v)| {
                    vec![
                        V::Text(id.to_string()),
                        V::Integer(i64::from(*ord)),
                        V::Text(v.to_string()),
                    ]
                })
                .collect();
            plan.batches.push((t.name.clone(), cols, vals));
        }

        Ok(plan)
    }

    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        schema: &str,
        version_id: i64,
        ts: &str,
    ) -> Result<(), StoreError> {
        use rusqlite::types::Value as V;

        // Base row first: every child row has a foreign key to it, and with
        // `foreign_keys=ON` an out-of-order insert is refused rather than
        // silently accepted.
        let mut cols = vec![
            "id".to_string(),
            "version_id".to_string(),
            "last_updated".to_string(),
        ];
        cols.extend(self.base_cols.clone());
        let mut vals: Vec<V> = vec![
            V::Text(self.id.clone()),
            V::Integer(version_id),
            V::Text(ts.to_string()),
        ];
        vals.extend(self.base_vals.clone());
        insert_rows(
            tx,
            schema,
            &self.base_table,
            &cols,
            std::slice::from_ref(&vals),
        )?;

        for (table, cols, rows) in &self.batches {
            insert_rows(tx, schema, table, cols, rows)?;
        }
        Ok(())
    }
}

/// One row of the access log, on the caller's connection.
fn insert_access(
    c: &rusqlite::Connection,
    schema: &str,
    rec: &crate::AccessRecord,
) -> Result<(), StoreError> {
    let ts = utc_micros(std::time::SystemTime::now());
    c.execute(
        &format!(
            "INSERT INTO \"{}\".\"fhir_sqlite_access_log\" \
               (\"ts\", \"request_id\", \"actor\", \"actor_source\", \"client\", \
                \"interaction\", \"rtype\", \"id\", \"version_id\", \"outcome\", \
                \"result_count\", \"reason\") \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            escape_ident(schema)
        ),
        rusqlite::params![
            &ts,
            &rec.audit.request_id,
            &rec.audit.actor,
            &rec.audit.actor_source,
            &rec.audit.client,
            &rec.interaction,
            &rec.rtype,
            &rec.id,
            &rec.version_id,
            &rec.outcome,
            &rec.result_count,
            &rec.audit.reason,
        ],
    )
    .store()?;
    Ok(())
}

/// One multi-row `INSERT`, chunked to stay under SQLite's bound-parameter limit.
///
/// The conservative [`MAX_PARAMS`] is used because exceeding the limit is a
/// runtime error on exactly the resources that are large enough to matter.
fn insert_rows(
    tx: &rusqlite::Transaction<'_>,
    schema: &str,
    table: &str,
    cols: &[String],
    rows: &[Vec<rusqlite::types::Value>],
) -> Result<(), StoreError> {
    if rows.is_empty() {
        return Ok(());
    }
    let per_row = cols.len().max(1);
    let chunk = (MAX_PARAMS / per_row).max(1);

    let collist = cols
        .iter()
        .map(|c| format!("\"{}\"", escape_ident(c)))
        .collect::<Vec<_>>()
        .join(", ");

    for group in rows.chunks(chunk) {
        let mut placeholders = Vec::with_capacity(group.len());
        let mut flat: Vec<&rusqlite::types::Value> = Vec::new();
        let mut n = 1usize;
        for row in group {
            if row.len() != cols.len() {
                return Err(StoreError::Other(format!(
                    "{table}: {} values for {} columns",
                    row.len(),
                    cols.len()
                )));
            }
            let marks: Vec<String> = (0..row.len())
                .map(|_| {
                    let m = format!("?{n}");
                    n += 1;
                    m
                })
                .collect();
            placeholders.push(format!("({})", marks.join(", ")));
            flat.extend(row.iter());
        }
        let sql = format!(
            "INSERT INTO \"{}\".\"{}\" ({collist}) VALUES {}",
            escape_ident(schema),
            escape_ident(table),
            placeholders.join(", ")
        );
        tx.execute(&sql, rusqlite::params_from_iter(flat))
            .map_err(|e| StoreError::Other(format!("inserting into {table}: {e}")))?;
    }
    Ok(())
}

fn sqlval(v: &fhir_sqlite_map::shred::SqlVal) -> rusqlite::types::Value {
    use fhir_sqlite_map::shred::SqlVal as S;
    use rusqlite::types::Value as V;
    match v {
        S::Bool(b) => V::Integer(i64::from(*b)),
        S::Int(i) => V::Integer(*i),
        // Numeric, date, and JSON all cross as text: the column affinities are
        // TEXT (M14.10) and the lexical form is what M3.6 requires to survive
        // round-trip. Timestamptz sort columns normalize offsets to canonical
        // UTC ISO-8601 so SQLite lexical order equals chronological order (M14.12).
        S::Ts(s) => V::Text(
            fhir_store::search::normalize_fhir_ts(s, fhir_store::search::UtcFormat::IsoZ)
                .unwrap_or_else(|| s.clone()),
        ),
        S::Num(s) | S::Text(s) | S::Date(s) | S::Jsonb(s) => V::Text(s.clone()),
        // U4a: the checksum adjunct crosses as a BLOB, not as text. SQLite
        // compares BLOBs bytewise, which is what an equality probe needs.
        S::Bytes(b) => V::Blob(b.clone()),
    }
}

fn opt_text(s: Option<&str>) -> rusqlite::types::Value {
    s.map_or(rusqlite::types::Value::Null, |x| {
        rusqlite::types::Value::Text(x.to_string())
    })
}

// -------------------------------------------------------- history and versions

/// One history row chosen for a page, before its body is read.
struct HistoryKey {
    /// Which of the page's tables it is in.
    target: usize,
    rowid: i64,
    last_updated: String,
    version_id: i64,
}

/// The newest `count` rows of one history table, from its `last_updated` index
/// alone (M14.37). With `since`, `?1` is the earliest instant to include.
fn history_keys_sql(s: &str, hist: &str, since: bool, count: i64) -> String {
    let filter = if since {
        " WHERE \"last_updated\" >= ?1"
    } else {
        ""
    };
    format!(
        "SELECT rowid, \"last_updated\", \"version_id\" FROM \"{s}\".\"{hist}\"{filter} \
         ORDER BY \"last_updated\" DESC, \"version_id\" DESC LIMIT {count}"
    )
}

impl SqliteStore {
    /// Every stored version of a resource, newest first.
    ///
    /// A deletion appears as an entry with `op == 'D'` and no resource, which is
    /// how a reader tells "deleted" from "never existed" — the base row is gone
    /// in both cases, so history is the only witness.
    pub async fn history(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::HistEntry>, StoreError> {
        let (schema, hist) = self.hist_target(rtype)?;
        let id = id.to_string();
        let conn = self.conn.clone();
        self.attach().await?;
        tokio::task::spawn_blocking(move || -> Result<Vec<crate::HistEntry>, StoreError> {
            let c = conn.blocking_lock();
            let mut st = c
                .prepare(&format!(
                    "SELECT \"version_id\", \"last_updated\", \"op\", \"resource\" \
                     FROM \"{}\".\"{hist}\" WHERE \"id\" = ?1 ORDER BY \"version_id\" DESC",
                    escape_ident(&schema)
                ))
                .store()?;
            query_history_entries(&mut st, &id)
        })
        .await
        .map_err(join_err)?
    }

    /// History across one type, or every mapped type (`rtype` `None`),
    /// newest first — the store half of type-/system-level `_history`
    /// (`fhir-axum`'s `SV2.17` is the HTTP slice over it).
    ///
    /// Returns at most `count` `(rtype, id, entry)` rows, ordered by
    /// `last_updated` then `version_id`, both descending. `since` keeps
    /// versions written **at or after** that instant (FHIR `_since`). It is
    /// an RFC 3339 instant (or the stored form), normalised by
    /// `since_cutoff` to the fixed-width UTC text every stored
    /// `last_updated` uses, so the textual comparison is chronological; a
    /// malformed one is `Unsupported`. There is
    /// no cursor: the result is the newest `count` entries, an honest
    /// slice rather than an approximate page.
    pub async fn history_page(
        &self,
        rtype: Option<&str>,
        count: i64,
        since: Option<&str>,
    ) -> Result<Vec<(String, String, crate::HistEntry)>, StoreError> {
        self.attach().await?;
        let targets: Vec<(String, String)> = match rtype {
            Some(t) => vec![(t.to_string(), self.hist_target(t)?.1)],
            None => {
                let mut v = Vec::new();
                for t in self.map.resources.keys() {
                    v.push((t.clone(), self.hist_target(t)?.1));
                }
                v
            }
        };
        // Spec P6.3: a page holds 1 to `MAX_HISTORY_PAGE` entries. A count
        // outside that range is refused, never raised, lowered or capped
        // (RCA-IN-2): it is the caller's error, and the message names it.
        if !(1..=MAX_HISTORY_PAGE).contains(&count) {
            return Err(StoreError::Unsupported(format!(
                "history count must be between 1 and {MAX_HISTORY_PAGE}"
            )));
        }
        let schema = self.map.schema.clone();
        let since = since.map(since_cutoff).transpose()?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(
            move || -> Result<Vec<(String, String, crate::HistEntry)>, StoreError> {
                let guard = conn.blocking_lock();
                // One snapshot, so that the rows chosen are the rows read.
                let c = guard.unchecked_transaction().store()?;
                let s = escape_ident(&schema);

                // Choose from the index first. The bodies are most of the
                // table, and all but `count` of them would be thrown away.
                let mut keys: Vec<HistoryKey> = Vec::new();
                for (target, (_, hist)) in targets.iter().enumerate() {
                    let mut st = c
                        .prepare(&history_keys_sql(&s, hist, since.is_some(), count))
                        .store()?;
                    let rows = st
                        .query_map(rusqlite::params_from_iter(since.iter()), |r| {
                            Ok(HistoryKey {
                                target,
                                rowid: r.get(0)?,
                                last_updated: r.get(1)?,
                                version_id: r.get(2)?,
                            })
                        })
                        .store()?;
                    for row in rows {
                        keys.push(row.store()?);
                    }
                }
                keys.sort_by(|a, b| {
                    (b.last_updated.as_str(), b.version_id)
                        .cmp(&(a.last_updated.as_str(), a.version_id))
                });
                keys.truncate(usize::try_from(count).unwrap_or(usize::MAX));

                let mut out = Vec::with_capacity(keys.len());
                for key in keys {
                    let (t, hist) = &targets[key.target];
                    let (id, op, raw): (String, String, Option<String>) = c
                        .prepare_cached(&format!(
                            "SELECT \"id\", \"op\", \"resource\" FROM \"{s}\".\"{hist}\" \
                             WHERE rowid = ?1"
                        ))
                        .store()?
                        .query_row([key.rowid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .store()?;
                    let version_id = key.version_id;
                    let resource = match raw {
                        Some(txt) => Some(serde_json::from_str(&txt).map_err(|e| {
                            StoreError::Other(format!("history {t}/{id}/{version_id}: {e}"))
                        })?),
                        None => None,
                    };
                    out.push((
                        t.clone(),
                        id,
                        crate::HistEntry {
                            version_id,
                            last_updated: key.last_updated,
                            op: op.chars().next().unwrap_or('?'),
                            resource,
                        },
                    ));
                }
                Ok(out)
            },
        )
        .await
        .map_err(join_err)?
    }

    /// One specific version, as it was stored.
    ///
    /// Read from history rather than reassembled from the live tables, which is
    /// the only way an old version can be returned at all — and means the bytes
    /// returned are the bytes the hash chain covers.
    ///
    /// Returns a `HistEntry`, not a bare resource: a deleted version has no
    /// content, and a caller must be able to tell "version 3 was a deletion"
    /// from "version 3 does not exist". The first is 410 Gone, the second 404.
    pub async fn vread(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<crate::HistEntry>, StoreError> {
        let (schema, hist) = self.hist_target(rtype)?;
        self.attach().await?;
        let id = id.to_string();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Option<crate::HistEntry>, StoreError> {
            let c = conn.blocking_lock();
            let row = c
                .query_row(
                    &format!(
                        "SELECT \"version_id\", \"last_updated\", \"op\", \"resource\" \
                         FROM \"{}\".\"{hist}\" WHERE \"id\" = ?1 AND \"version_id\" = ?2",
                        escape_ident(&schema)
                    ),
                    rusqlite::params![&id, version_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()
                .store()?;
            let Some((version_id, last_updated, op, raw)) = row else {
                return Ok(None);
            };
            let resource = match raw {
                Some(t) => Some(
                    serde_json::from_str(&t)
                        .map_err(|e| StoreError::Other(format!("version {version_id}: {e}")))?,
                ),
                None => None,
            };
            Ok(Some(crate::HistEntry {
                version_id,
                last_updated,
                op: op.chars().next().unwrap_or('?'),
                resource,
            }))
        })
        .await
        .map_err(join_err)?
    }

    /// Delete a resource, leaving a tombstone in history.
    ///
    /// Returns the tombstone's version, or `None` if there was nothing to
    /// delete. The base row goes (cascading to its children) but history does
    /// not: a deletion that erased its own evidence would defeat the audit
    /// trail, which is why the history table has no foreign key to the base
    /// table.
    pub async fn delete(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, StoreError> {
        self.attach().await?;
        let target = self.delete_target(rtype)?;
        let id = id.to_string();
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| delete_in_tx(tx, &target, &id, &audit, signing.as_ref()))
            .await
    }

    /// The tables a read-then-write on `rtype` has to consult.
    fn delete_target(&self, rtype: &str) -> Result<Target, StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = rm.base_table().name.clone();
        let (schema, hist) = self.hist_target(rtype)?;
        Ok(Target { schema, base, hist })
    }

    /// Recompute every history chain and report what does not match.
    ///
    /// An empty result is the claim "nothing in history has been altered since
    /// it was written". Rows predating the chain columns have no stored hash;
    /// those are skipped rather than reported, because calling them breaks would
    /// train an operator to ignore the report — the same reasoning as the
    /// PostgreSQL store.
    ///
    /// Both chains are checked independently. They are SHA-256 and SHA-3, which
    /// are different constructions, so one line of cryptanalysis cannot take
    /// both (spec M3.16a).
    ///
    /// `keys` also verifies the keyed tag where one was written. Passing an
    /// empty ring is not an error — rows then report as unverifiable rather than
    /// broken, because "I do not hold that key" and "this row was altered" are
    /// different claims and conflating them makes the report useless (M3.16b).
    pub async fn verify_audit(&self) -> Result<Vec<crate::ChainBreak>, StoreError> {
        self.attach().await?;
        let map = self.map.clone();
        let schema = self.map.schema.clone();
        let keys = self.keys.clone();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<Vec<crate::ChainBreak>, StoreError> {
            let c = conn.blocking_lock();
            Ok(verify_audit_in(&c, &map, &schema, &keys)?.0)
        })
        .await
        .map_err(join_err)?
    }

    /// Compute one digest covering every active chain head across this store's
    /// namespace (`M3.16c`).
    ///
    /// Record this somewhere the database cannot reach. The MAC stops a row
    /// from being rewritten, whereas a chain missing its newest version still
    /// verifies on its own — comparing today's witness against a retained
    /// off-box witness makes truncation and mass deletion visible.
    ///
    /// Byte-compatible with PostgreSQL's `Store::chain_witness`: covers
    /// `(resource type, id, latest version, row_hash, row_hash_sha3)` in
    /// deterministic order, formatted as `<chains>:<sha256-hex>`, or signed via
    /// [`crate::chain::mac`] when a signing key is configured.
    pub async fn chain_witness(&self) -> Result<String, StoreError> {
        self.attach().await?;
        let map = self.map.clone();
        let schema = self.map.schema.clone();
        let keys = self.keys.clone();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<String, StoreError> {
            use sha2::{Digest as _, Sha256};

            let c = conn.blocking_lock();
            let tx = c.unchecked_transaction().store()?;
            let s = escape_ident(&schema);
            let mut acc = Sha256::new();
            let mut chains = 0u64;

            for rm in map.resources.values() {
                let Some((_, hist)) = rm.find_table(TableKind::History) else {
                    continue;
                };
                let mut st = tx
                    .prepare(&format!(
                        "SELECT h.\"id\", h.\"version_id\", h.\"row_hash\", h.\"row_hash_sha3\" \
                         FROM \"{s}\".\"{}\" h \
                         WHERE h.\"version_id\" = ( \
                             SELECT MAX(h2.\"version_id\") FROM \"{s}\".\"{}\" h2 WHERE h2.\"id\" = h.\"id\" \
                         ) \
                         ORDER BY h.\"id\" ASC",
                        hist.name, hist.name
                    ))
                    .store()?;
                let rows = st
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<Vec<u8>>>(2)?,
                            row.get::<_, Option<Vec<u8>>>(3)?,
                        ))
                    })
                    .store()?;
                for row in rows {
                    let (id, version, h256, h3) = row.store()?;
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
                    chains = chains
                        .checked_add(1)
                        .ok_or_else(|| StoreError::Other("chain witness count overflow".into()))?;
                }
            }
            let digest = acc.finalize();
            let body = format!("{chains}:{}", hex_encode(&digest));
            Ok(match keys.signing() {
                Some(k) => crate::chain::mac(k, None, body.as_bytes()),
                None => body,
            })
        })
        .await
        .map_err(join_err)?
    }

    /// Counter-sign every history row under the current signing key (`M3.16d`),
    /// returning how many rows were signed.
    ///
    /// Verification and counter-signing share one `BEGIN IMMEDIATE` transaction
    /// (`M14.19a`): if any chain fails verification under this keyring, nothing
    /// is counter-signed so forged history cannot be laundered into a new
    /// key's authority. The digests are unkeyed, so a chain that verifies is not
    /// enough: every row must also verify under a held key, unless `policy`
    /// accepts exactly the number of rows that do not. Counter-signatures are written to `fhir_sqlite_countersign`
    /// without touching historical `row_mac` tags.
    ///
    /// # Errors
    /// If no signing key is configured, if verification reports any break, if
    /// `policy` does not permit the tags that were found (the error gives the
    /// counts), or on a database error. Nothing is signed then.
    pub async fn resign_history(
        &self,
        audit: &crate::Audit,
        reason: &str,
        policy: crate::chain::ResignPolicy,
    ) -> Result<u64, StoreError> {
        let Some(signing_key) = self.keys.signing().cloned() else {
            return Err(StoreError::Other("re-signing needs a signing key".into()));
        };
        self.attach().await?;
        let map = self.map.clone();
        let schema = self.map.schema.clone();
        let keys = self.keys.clone();
        let actor = audit.actor.clone();
        let reason_str = reason.to_string();

        let signed = self
            .write_transaction(move |tx| {
                let (breaks, tags) = verify_audit_in(tx, &map, &schema, &keys)?;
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
                    .permit(&tags)
                    .map_err(|e| StoreError::Other(e.to_string()))?;
                let signed_at = utc_micros(std::time::SystemTime::now());
                let s = escape_ident(&schema);
                let mut total = 0u64;
                for rm in map.resources.values() {
                    let Some((_, hist)) = rm.find_table(TableKind::History) else {
                        continue;
                    };
                    let mut st = tx
                        .prepare(&format!(
                            "SELECT \"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                                    \"actor\", \"prev_hash\", \"actor_source\", \"client\", \
                                    \"request_id\", \"reason\" \
                             FROM \"{s}\".\"{}\" ORDER BY \"id\", \"version_id\"",
                            hist.name
                        ))
                        .store()?;
                    let rows = st
                        .query_map([], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, String>(5)?,
                                row.get::<_, Option<Vec<u8>>>(6)?,
                                (
                                    row.get::<_, Option<String>>(7)?,
                                    row.get::<_, Option<String>>(8)?,
                                    row.get::<_, Option<String>>(9)?,
                                    row.get::<_, Option<String>>(10)?,
                                ),
                            ))
                        })
                        .store()?;
                    let mut collect = Vec::new();
                    for row in rows {
                        collect.push(row.store()?);
                    }
                    drop(st);
                    for (id, version_id, ts, op, resource, row_actor, prev_256, rest) in collect {
                        let (actor_source, client, request_id, reason) = rest;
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
                        tx.execute(
                            &format!(
                                "INSERT OR IGNORE INTO \"{s}\".\"fhir_sqlite_countersign\" \
                                   (\"rtype\", \"id\", \"version_id\", \"row_mac\", \"signed_at\", \"actor\", \"reason\") \
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
                            ),
                            rusqlite::params![
                                &rm.name,
                                &id,
                                version_id,
                                &tag,
                                &signed_at,
                                &actor,
                                &reason_str,
                            ],
                        )
                        .store()?;
                        total = total.checked_add(1).ok_or_else(|| {
                            StoreError::Other("countersign row count overflow".into())
                        })?;
                    }
                }
                Ok(total)
            })
            .await?;

        tracing::warn!(
            key_id = self.keys.signing().map(|k| k.id()).unwrap_or(""),
            actor = %audit.actor,
            %reason,
            rows = signed,
            "counter-signed history under a new key"
        );
        self.emit_checkpoint("after-resign").await;
        Ok(signed)
    }

    /// `(schema, history table name)` for a resource type.
    fn hist_target(&self, rtype: &str) -> Result<(String, String), StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let hist = rm
            .find_table(fhir_sqlite_map::model::TableKind::History)
            .map(|(_, t)| t.name.clone())
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
        Ok((self.map.schema.clone(), hist))
    }
}

/// Walk every history chain: what does not match, and how many rows got each
/// verdict on their keyed tag.
fn verify_audit_in(
    c: &rusqlite::Connection,
    map: &RelMap,
    schema: &str,
    keys: &crate::chain::KeyRing,
) -> Result<(Vec<crate::ChainBreak>, crate::chain::MacCounts), StoreError> {
    let s = escape_ident(schema);
    let mut breaks = Vec::new();
    let mut tags = crate::chain::MacCounts::default();

    // Counter-signatures, keyed by the row they vouch for. Read up front:
    // there is one small table for the whole schema, and querying it per
    // history row would turn a linear walk into a quadratic one.
    let mut st = c
        .prepare(&format!(
            "SELECT \"rtype\", \"id\", \"version_id\", \"row_mac\" \
             FROM \"{s}\".\"fhir_sqlite_countersign\" ORDER BY \"seq\" ASC"
        ))
        .store()?;
    let countersigns = query_countersigns(&mut st)?;

    for rm in map.resources.values() {
        let Some((_, hist)) = rm.find_table(TableKind::History) else {
            continue;
        };
        let mut st = c
            .prepare(&format!(
                "SELECT \"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                        \"actor\", \"prev_hash\", \"row_hash\", \"prev_hash_sha3\", \
                        \"row_hash_sha3\", \"row_mac\", \"actor_source\", \"client\", \
                        \"request_id\", \"reason\" \
                 FROM \"{s}\".\"{}\" ORDER BY \"id\", \"version_id\"",
                hist.name
            ))
            .store()?;

        let rows = query_audit_rows(&mut st)?;
        let mut verifier = crate::chain::ChainVerifier::new(keys);

        for row in rows {
            let (id, version_id, ts, op, resource, actor, prev_256, row_256, prev_3, row_3, ..) =
                row;
            let (row_mac, actor_source, client, request_id, reason) =
                (row.10, row.11, row.12, row.13, row.14);
            let countersign = countersigns
                .get(&(rm.name.clone(), id.clone(), version_id))
                .map(String::as_str);
            let verdict = verifier.check_row(
                &crate::chain::AuditRow {
                    rtype: &rm.name,
                    id: &id,
                    version_id,
                    last_updated: &ts,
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
            tags.record(&verdict);
            log_mac_warning(&rm.name, &id, version_id, verdict);
        }
    }
    Ok((breaks, tags))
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

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn check_mac(
    keys: &crate::chain::KeyRing,
    countersigns: &std::collections::HashMap<(String, String, i64), String>,
    rtype: &str,
    id: &str,
    version_id: i64,
    stored: Option<&str>,
    prev_sha256: Option<&[u8]>,
    pre: &[u8],
    breaks: &mut Vec<crate::ChainBreak>,
) {
    let cs = countersigns
        .get(&(rtype.to_string(), id.to_string(), version_id))
        .map(String::as_str);
    let verdict = keys.check_with_countersign(stored, cs, prev_sha256, pre);
    if verdict == crate::chain::MacCheck::Mismatch {
        breaks.push(crate::ChainBreak::new(
            rtype,
            id,
            version_id,
            "hmac-sha256",
            "keyed tag does not match",
        ));
    }
    log_mac_warning(rtype, id, version_id, verdict);
}

// --------------------------------------------------------------------- search

/// One page of search results.
///
/// An alias rather than its own type: the HTTP layer was written against
/// `SearchOutcome`, and two structurally identical types would mean a
/// conversion at every boundary for no benefit.
pub type Page = crate::SearchOutcome;

impl SqliteStore {
    /// Run a search, returning a page of ids.
    ///
    /// Values are bound, never interpolated: the fuzz target in the PostgreSQL
    /// original asserts that every attacker-controlled value lands in `binds`
    /// and never in `sql`, and that invariant is the reason this returns a
    /// `CompiledQuery` from the builder rather than assembling SQL here.
    /// Just the ids, for callers that do not need a total or a cursor.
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

    /// A page plus, optionally, the total — but no keyset cursor.
    pub async fn search_full(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::sqlite_search::SortKey],
        want_total: bool,
    ) -> Result<Page, StoreError> {
        self.search_page(rtype, params, count, offset, sort, want_total, None)
            .await
    }

    /// A page, with an optional keyset cursor.
    ///
    /// `after_id` narrows only the page query, never the count: a `_total` that
    /// shrank as the caller paged would make paging impossible to drive.
    #[allow(clippy::too_many_arguments)]
    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::sqlite_search::SortKey],
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<Page, StoreError> {
        self.attach().await?;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let q = crate::sqlite_search::build_search_sql(
            &self.map, rm, params, count, offset, sort, after_id,
        )?;
        self.read_while_awaited(move |c| -> Result<Page, StoreError> {
            // R4.5a: one snapshot for the count and the page. The mutex hides a
            // write through this handle, not through a second connection.
            // Dropped, so rolled back: this only reads.
            let c = c.unchecked_transaction().store()?;

            let total = if want_total {
                // The count query uses only the leading binds; the paging binds
                // belong to the page query alone.
                let cb: Vec<&String> = q.binds.iter().take(q.count_binds).collect();
                let n: i64 = c
                    .query_row(&q.count_sql, rusqlite::params_from_iter(cb), |r| r.get(0))
                    .map_err(|e| StoreError::Other(format!("count: {e}\n{}", q.count_sql)))?;
                Some(n)
            } else {
                None
            };

            let mut st = c
                .prepare(&q.sql)
                .map_err(|e| StoreError::Other(format!("preparing search: {e}\n{}", q.sql)))?;
            let ids = query_search_ids(&mut st, &q.binds, &q.sql)?;
            Ok(crate::SearchOutcome { ids, total })
        })
        .await
    }

    /// Run a read that stops when nobody waits for it any more.
    ///
    /// Every operation on this handle takes turns on one connection, and work
    /// on a blocking thread goes on after its future is dropped. A search whose
    /// request has timed out would hold up all the others until it finished.
    async fn read_while_awaited<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let awaited = Arc::new(());
        let waiting = Arc::downgrade(&awaited);
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut guard = conn.blocking_lock();
            if waiting.strong_count() == 0 {
                return Err(StoreError::Other("the read was abandoned".into()));
            }
            // Gone when this read ends, even by a panic, so that the handler
            // cannot stop whatever uses the connection next.
            let reading = Arc::new(());
            let this_read = Arc::downgrade(&reading);
            guard
                .progress_handler(
                    ABANDONED_CHECK_STEPS,
                    Some(move || waiting.strong_count() == 0 && this_read.strong_count() > 0),
                )
                .store()?;
            let result = read(&guard);
            guard.progress_handler(0, None::<fn() -> bool>).store()?;
            result
        })
        .await
        .map_err(join_err)?;
        drop(awaited);
        result
    }
}

// ------------------------------------------------------- access log & erasure

impl SqliteStore {
    /// Record one disclosure (PR12.5).
    ///
    /// A store that logs only mutations cannot answer "who looked at this
    /// patient", which is the question an audit usually opens with. This is
    /// therefore a read-path obligation, not a write-path one.
    ///
    /// The timestamp is supplied here rather than defaulted by the database:
    /// SQLite's `strftime` cannot produce the six fractional digits the rest of
    /// the schema fixes on, and mixed widths would not sort as text (M14.12).
    pub async fn log_access(&self, rec: &crate::AccessRecord) -> Result<(), StoreError> {
        self.attach().await?;
        let schema = self.map.schema.clone();
        let rec = rec.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            insert_access(&conn.blocking_lock(), &schema, &rec)
        })
        .await
        .map_err(join_err)?
    }

    /// How many disclosures have been recorded, for tests and diagnostics.
    pub async fn access_log_len(&self) -> Result<i64, StoreError> {
        self.attach().await?;
        let schema = self.map.schema.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<i64, StoreError> {
            let c = conn.blocking_lock();
            c.query_row(
                &format!(
                    "SELECT count(*) FROM \"{}\".\"fhir_sqlite_access_log\"",
                    escape_ident(&schema)
                ),
                [],
                |r| r.get(0),
            )
            .store()
        })
        .await
        .map_err(join_err)?
    }

    /// Erase one resource and its history (GDPR Art. 17, spec M3.18).
    ///
    /// The one sanctioned exception to append-only history, and deliberately
    /// noisy rather than quiet: the history rows go, and a single tombstone
    /// takes their place recording who erased it, when, why, and the hash the
    /// chain ended on. What is left is a *verifiable hole* — `verify_audit` can
    /// still see that a chain existed and was deliberately terminated — rather
    /// than something indistinguishable from a chain that never happened.
    ///
    /// The append-only trigger permits the delete only while the erasure flag
    /// row exists (M14.22). Inserting and removing it inside the transaction is
    /// what makes that permission scoped: unlike PostgreSQL's session GUC, an
    /// aborted erasure cannot leave the escape hatch open, because the flag
    /// rolls back with everything else.
    ///
    /// The erased content is overwritten in the database file and the write-ahead
    /// log is emptied (M14.36). Space freed before a release that did so keeps
    /// its old content until one `VACUUM`.
    ///
    /// What this cannot do is un-say the data: backups and replicas still hold
    /// it until they age out. A deployment promising erasure
    /// has to mean the whole estate.
    pub async fn purge(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<crate::PurgeReport, StoreError> {
        self.attach().await?;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = rm.base_table().name.clone();
        let (schema, hist) = self.hist_target(rtype)?;
        let id = id.to_string();
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        let conn = self.conn.clone();

        let report =
            tokio::task::spawn_blocking(move || -> Result<crate::PurgeReport, StoreError> {
                let mut c = conn.blocking_lock();
                let target = Target { schema, base, hist };
                let report = purge_in(&mut c, &target, &id, &audit, signing.as_ref())?;
                // Also when nothing was left to erase, so that purging again
                // finishes what another handle held up.
                empty_wal(&c, &target.schema);
                Ok(report)
            })
            .await
            .map_err(join_err)??;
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
}

/// The erasing transaction of [`SqliteStore::purge`].
fn purge_in(
    c: &mut Connection,
    target: &Target,
    id: &str,
    audit: &crate::Audit,
    signing: Option<&crate::chain::ChainKey>,
) -> Result<crate::PurgeReport, StoreError> {
    let Target { schema, base, hist } = target;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .store()?;
    let s = escape_ident(schema);

    let Some(tip) = chain_tip(&tx, &s, hist, id)? else {
        return Ok(crate::PurgeReport {
            versions_erased: 0,
            existed: false,
        });
    };

    // Open the escape hatch, and close it before committing. Scoped to
    // this transaction by construction.
    tx.execute(
        &format!("INSERT INTO \"{s}\".\"fhir_sqlite_erasure\" (\"token\") VALUES (?1)"),
        [id],
    )
    .store()?;

    tx.execute(
        &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = ?1"),
        [id],
    )
    .store()?;
    let erased = tx
        .execute(
            &format!("DELETE FROM \"{s}\".\"{hist}\" WHERE \"id\" = ?1 AND \"op\" <> 'X'"),
            [id],
        )
        .store()?;
    // M3.18a: earlier tombstones stay. Nothing else left means nothing
    // to erase, so nothing is written.
    if erased == 0 {
        return Ok(crate::PurgeReport {
            versions_erased: 0,
            existed: false,
        });
    }
    let erased = u64::try_from(erased)
        .map_err(|_| StoreError::Other("erased row count exceeds u64".to_string()))?;

    let NextVersion {
        version_id: tomb_version,
        ts,
        prev_sha256: tip_256,
        prev_sha3: tip_3,
    } = next_version(Some(tip))?;
    let pre = crate::chain::preimage(id, tomb_version, &ts, "X", None, audit.into());
    let (row_hash, row_sha3) = crate::chain::link(tip_256.as_deref(), tip_3.as_deref(), &pre);
    let row_mac = signing
        .as_ref()
        .map(|k| crate::chain::mac(k, tip_256.as_deref(), &pre));

    // `prev_hash` deliberately records the tip of the chain that was
    // erased. Those rows are gone, so the link cannot be re-derived —
    // that is the point. It is evidence that something was there.
    tx.execute(
        &format!(
            "INSERT INTO \"{s}\".\"{hist}\" \
               (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                \"actor\", \"actor_source\", \"client\", \"request_id\", \"reason\", \
                \"prev_hash\", \"row_hash\", \"prev_hash_sha3\", \"row_hash_sha3\", \
                \"row_mac\") \
             VALUES (?1,?2,?3,'X',NULL,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"
        ),
        rusqlite::params![
            id,
            tomb_version,
            &ts,
            &audit.actor,
            &audit.actor_source,
            &audit.client,
            &audit.request_id,
            &audit.reason,
            &tip_256,
            &row_hash,
            &tip_3,
            &row_sha3,
            &row_mac,
        ],
    )
    .store()?;

    tx.execute(
        &format!("DELETE FROM \"{s}\".\"fhir_sqlite_erasure\" WHERE \"token\" = ?1"),
        [id],
    )
    .store()?;

    tx.commit().store()?;
    Ok(crate::PurgeReport {
        versions_erased: erased,
        existed: true,
    })
}

/// Move the write-ahead log into the database file and cut it to nothing: until
/// then it can still hold pages from before an erasure (M3.18, M14.36).
///
/// Another handle can hold this up. After `busy_timeout` that is
/// logged and not returned, because the erasure has been committed.
fn empty_wal(c: &Connection, schema: &str) {
    let busy = c.query_row(
        &format!(
            "PRAGMA \"{}\".wal_checkpoint(TRUNCATE)",
            escape_ident(schema)
        ),
        [],
        |r| r.get::<_, i64>(0),
    );
    let error = match busy {
        Ok(0) => return,
        Ok(_) => "another handle is using the database".to_string(),
        Err(e) => e.to_string(),
    };
    tracing::warn!(
        %schema, %error,
        "the write-ahead log could not be emptied after an erasure and may still hold erased \
         content; purge the same resource again"
    );
}

// ------------------------------------------------------- the server's surface
//
// The HTTP layer was written against the inherited PostgreSQL `Store` and calls
// fourteen of its methods. These give `SqliteStore` the same names and shapes so
// the server can be pointed at it by changing a type rather than by being
// rewritten — and so the two implementations stay comparable while both exist.

impl SqliteStore {
    /// The map this store serves. The server reads it to build its
    /// CapabilityStatement and to resolve search parameters.
    #[must_use]
    pub fn map(&self) -> &Arc<RelMap> {
        &self.map
    }

    /// How long an operation waits for another handle's write to end before it
    /// fails with "database is locked": 30 seconds unless set here. A server
    /// sets less than its request timeout, so that the client is told why.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_busy_timeout(&self, limit: std::time::Duration) -> Result<(), StoreError> {
        self.conn.lock().await.busy_timeout(limit).store()
    }

    /// Is the database reachable? Used by the readiness probe.
    ///
    /// For a file this is nearly always true, which is itself worth saying: a
    /// green readiness check here is a much weaker signal than it is against a
    /// networked server, and should not be read as one.
    pub async fn ping(&self) -> Result<(), StoreError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let c = conn.blocking_lock();
            let _: i64 = c.query_row("SELECT 1", [], |r| r.get(0)).store()?;
            Ok(())
        })
        .await
        .map_err(join_err)?
    }

    /// A resource with its current version, or `None`.
    pub async fn get_versioned(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Option<crate::Got>, StoreError> {
        // One snapshot for body and version. This used to be `get` then
        // `status`, two statements with the connection lock released between
        // them, so a concurrent update could pair an older body with a newer
        // version.
        self.read_current(rtype, id).await
    }

    /// Several resources at once, preserving order and absence inside one
    /// deferred WAL snapshot (`db:R4.5`, F-163). Each table of a type is read
    /// once per 900 ids, whatever the length of `items` (P6.7).
    ///
    /// Absence is `None` in place rather than a shorter list: the caller is
    /// resolving `_include` targets and needs to know *which* ones were missing.
    pub async fn get_all(
        &self,
        items: &[(String, String)],
    ) -> Result<Vec<Option<crate::Got>>, StoreError> {
        self.attach().await?;
        if items.is_empty() {
            return Ok(Vec::new());
        }
        // Each type with the distinct ids asked of it.
        let mut wanted = std::collections::BTreeMap::new();
        for (rtype, id) in items {
            let rm = self
                .map
                .resources
                .get(rtype.as_str())
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            let (_, ids) = wanted
                .entry(rtype.clone())
                .or_insert_with(|| (rm.clone(), std::collections::BTreeSet::new()));
            ids.insert(id.clone());
        }
        let items = items.to_vec();
        let schema = self.map.schema.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<Option<crate::Got>>, StoreError> {
            let guard = conn.blocking_lock();
            let tx = guard.unchecked_transaction().store()?;
            let s = escape_ident(&schema);
            let mut found = std::collections::HashMap::new();
            for (rtype, (rm, ids)) in &wanted {
                let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                found.insert(rtype.as_str(), read_many_in(&tx, &s, rm, &ids)?);
            }
            // Copied, not moved: the caller may ask for one resource twice.
            Ok(items
                .iter()
                .map(|(rtype, id)| {
                    found
                        .get(rtype.as_str())
                        .and_then(|by_id| by_id.get(id))
                        .map(|got| crate::Got {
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

    /// Whether a resource is live, deleted, or unknown — and at which version.
    ///
    /// The three are distinct on the wire: live is 200, deleted is 410 Gone, and
    /// unknown is 404. Collapsing the last two would tell a caller that a record
    /// it once held never existed.
    pub async fn status(&self, rtype: &str, id: &str) -> Result<crate::ResourceStatus, StoreError> {
        self.attach().await?;
        let target = self.delete_target(rtype)?;
        let id = id.to_string();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<crate::ResourceStatus, StoreError> {
            let guard = conn.blocking_lock();
            // One read transaction over both tables: a delete landing between
            // two independent statements would report Unknown for a resource
            // that is merely gone, which is a 404 where a 410 is owed. Deferred,
            // as in `get`: read-only, snapshot pinned at the first statement.
            let tx = guard.unchecked_transaction().store()?;
            status_in(&tx, &target, &id)
        })
        .await
        .map_err(join_err)?
    }

    /// Write a resource, optionally guarded by the version the caller expects
    /// (H5.4a). `Some(0)` means "must not exist yet"; a stale or deleted
    /// version is [`StoreError::Conflict`] and nothing is written.
    ///
    /// The check and the write are one `BEGIN IMMEDIATE` transaction. They were
    /// two, first with nothing spanning them (audit F-22) and then with a
    /// process-local lock, which a second handle on the same file did not share:
    /// every racer was told it had won (audit F-121).
    /// Build the optimistic-concurrency precondition for one `put` op before
    /// acquiring the write lock.
    fn put_guard(
        &self,
        resource: &serde_json::Value,
        expected_version: Option<i64>,
    ) -> Result<Option<(Target, String, i64)>, StoreError> {
        let Some(expected) = expected_version else {
            return Ok(None);
        };
        let rtype = resource
            .get("resourceType")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| StoreError::Other("resource has no resourceType".into()))?;
        let id = resource
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| StoreError::Other("resource has no id".into()))?;
        Ok(Some((self.delete_target(rtype)?, id.to_string(), expected)))
    }

    pub async fn put_audited(
        &self,
        resource: &serde_json::Value,
        expected_version: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<crate::PutOutcome, StoreError> {
        self.attach().await?;
        let guard = self.put_guard(resource, expected_version)?;
        // Not `?` yet: a stale caller is told about the conflict even when the
        // body it sent would also have been refused.
        let prepared = self.prepare_put(resource);
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        let put = self
            .write_transaction(move |tx| {
                if let Some((target, id, expected)) = &guard {
                    check_expected(&status_in(tx, target, id)?, *expected)?;
                }
                put_in_tx(tx, &prepared?, &audit, signing.as_ref())
            })
            .await?;
        Ok(put_outcome(put))
    }

    /// Delete, reporting whether there was anything to delete.
    pub async fn delete_audited(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<bool, StoreError> {
        Ok(self.delete(rtype, id, audit).await?.is_some())
    }

    /// Delete only if the current version is the one the caller expects
    /// (H5.4c), the delete counterpart of [`Self::put_audited`].
    ///
    /// `None` is [`Self::delete_audited`]. With `Some(expected)` the version is
    /// checked inside the deleting transaction, and the outcome is:
    ///
    /// - current version equals `expected`: deleted, `Ok(true)`;
    /// - current version differs: [`StoreError::Conflict`];
    /// - no current version (already deleted, or never existed): `Ok(false)`
    ///   for `Some(0)` ("must not exist"), otherwise `Conflict`, with `found`
    ///   the delete marker's version, or 0.
    ///
    /// A conflict deletes nothing and appends no history row.
    pub async fn delete_expected_audited(
        &self,
        rtype: &str,
        id: &str,
        expected_version: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<bool, StoreError> {
        self.attach().await?;
        let target = self.delete_target(rtype)?;
        let id = id.to_string();
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| {
            if let Some(expected) = expected_version {
                check_expected(&status_in(tx, &target, &id)?, expected)?;
            }
            Ok(delete_in_tx(tx, &target, &id, &audit, signing.as_ref())?.is_some())
        })
        .await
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
        self.attach().await?;
        let schema = self.map.schema.clone();
        let recs = recs.to_vec();
        self.write_transaction(move |tx| {
            for rec in &recs {
                insert_access(tx, &schema, rec)?;
            }
            Ok(())
        })
        .await
    }
}

impl SqliteStore {
    /// Reference targets of `param` across `ids`, for `_include` resolution.
    ///
    /// Returns `(target type, target id)` pairs. `= ANY($1)` has no SQLite
    /// equivalent, so the ids become a generated `IN (?,?,…)` list, chunked to
    /// stay under the bound-parameter limit.
    pub async fn refs_of(
        &self,
        rtype: &str,
        ids: &[String],
        param: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        use fhir_sqlite_map::model::TargetKind;
        self.attach().await?;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?
            .clone();
        let def = rm
            .search
            .iter()
            .find(|d| d.code == param)
            .ok_or_else(|| StoreError::Other(format!("unknown _include parameter {param:?}")))?
            .clone();
        if def.targets.is_empty() {
            return Err(StoreError::Other(format!(
                "search parameter {param:?} has no reference targets"
            )));
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let schema = self.map.schema.clone();
        let ids = ids.to_vec();
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || -> Result<Vec<(String, String)>, StoreError> {
            let c = conn.blocking_lock();
            let s = escape_ident(&schema);
            let mut out = Vec::new();
            for t in &def.targets {
                let TargetKind::Reference {
                    c_type,
                    c_id,
                    types,
                    ..
                } = &t.kind
                else {
                    continue;
                };
                let table = &rm.tables[fhir_sqlite_map::model::index(t.table)].name;
                let id_col = if t.table == 0 { "id" } else { "rid" };
                let filter_clause: String = t
                    .filter
                    .iter()
                    .map(|f| format!(" AND \"{}\" = ?", f.col))
                    .collect();
                let chunk_size = MAX_PARAMS.checked_sub(t.filter.len()).unwrap_or(1).max(1);
                for chunk in ids.chunks(chunk_size) {
                    let marks = placeholders(chunk.len());
                    let sql = format!(
                        "SELECT DISTINCT \"{c_type}\", \"{c_id}\" FROM \"{s}\".\"{table}\" \
                         WHERE \"{id_col}\" IN ({marks}) \
                           AND \"{c_type}\" IS NOT NULL AND \"{c_id}\" IS NOT NULL{filter_clause}"
                    );
                    let mut st = c.prepare(&sql).store()?;
                    let mut params: Vec<String> = chunk.to_vec();
                    params.extend(t.filter.iter().map(|f| f.value.clone()));
                    for (rt, rid) in query_reference_rows(&mut st, &params)? {
                        if types.is_empty() || types.iter().any(|allowed| allowed == &rt) {
                            out.push((rt, rid));
                        }
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(join_err)?
    }

    /// Run several writes as one all-or-nothing `BEGIN IMMEDIATE` transaction
    /// (FHIR transaction Bundles). Outcomes are returned in op order.
    pub async fn transact(&self, ops: &[crate::TxOp]) -> Result<Vec<crate::TxOutcome>, StoreError> {
        self.transact_audited(ops, &crate::Audit::unattributed())
            .await
    }

    /// [`Self::transact`], attributing every entry in the bundle to one
    /// principal — a transaction is one act by one actor (`M14.19`, `M14.19a`).
    ///
    /// All operations are prepared (shredded and canonicalized) before taking
    /// the write lock, then checked and applied sequentially inside one
    /// `BEGIN IMMEDIATE` transaction. Any error aborts before commit and drops
    /// the transaction so SQLite rolls back every write cleanly.
    pub async fn transact_audited(
        &self,
        ops: &[crate::TxOp],
        audit: &crate::Audit,
    ) -> Result<Vec<crate::TxOutcome>, StoreError> {
        enum PreparedTxOp {
            Put {
                guard: Result<Option<(Target, String, i64)>, StoreError>,
                prepared: Box<Result<PreparedPut, StoreError>>,
            },
            Delete {
                target: Result<Target, StoreError>,
                id: String,
            },
        }

        self.attach().await?;
        let mut prepared_ops = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                crate::TxOp::Put { resource, expected } => {
                    let guard = self.put_guard(resource, *expected);
                    let prepared = Box::new(self.prepare_put(resource));
                    prepared_ops.push(PreparedTxOp::Put { guard, prepared });
                }
                crate::TxOp::Delete { rtype, id } => {
                    prepared_ops.push(PreparedTxOp::Delete {
                        target: self.delete_target(rtype),
                        id: id.clone(),
                    });
                }
            }
        }

        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| {
            let mut outcomes = Vec::with_capacity(prepared_ops.len());
            for op in prepared_ops {
                match op {
                    PreparedTxOp::Put { guard, prepared } => {
                        if let Some((target, id, expected)) = guard? {
                            check_expected(&status_in(tx, &target, &id)?, expected)?;
                        }
                        let prepared = (*prepared)?;
                        let put = put_in_tx(tx, &prepared, &audit, signing.as_ref())?;
                        outcomes.push(crate::TxOutcome::Put(put_outcome(put)));
                    }
                    PreparedTxOp::Delete { target, id } => {
                        let target = target?;
                        let deleted =
                            delete_in_tx(tx, &target, &id, &audit, signing.as_ref())?.is_some();
                        outcomes.push(crate::TxOutcome::Delete(deleted));
                    }
                }
            }
            Ok(outcomes)
        })
        .await
    }
}

fn query_search_ids(
    statement: &mut rusqlite::Statement<'_>,
    binds: &[String],
    sql: &str,
) -> Result<Vec<String>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(binds.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(|error| StoreError::Other(format!("search: {error}\n{sql}")))?;
    rows.collect::<Result<_, _>>().store()
}

fn query_reference_rows(
    statement: &mut rusqlite::Statement<'_>,
    ids: &[String],
) -> Result<Vec<(String, String)>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params_from_iter(ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

type AuditRow = (
    String,
    i64,
    String,
    String,
    Option<String>,
    String,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn query_countersigns(
    statement: &mut rusqlite::Statement<'_>,
) -> Result<std::collections::HashMap<(String, String, i64), String>, StoreError> {
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .store()?;
    let mut countersigns = std::collections::HashMap::new();
    for row in rows {
        let (rtype, id, version, mac) = row.store()?;
        countersigns.insert((rtype, id, version), mac);
    }
    Ok(countersigns)
}

fn query_audit_rows(statement: &mut rusqlite::Statement<'_>) -> Result<Vec<AuditRow>, StoreError> {
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<Vec<u8>>>(6)?,
                row.get::<_, Option<Vec<u8>>>(7)?,
                row.get::<_, Option<Vec<u8>>>(8)?,
                row.get::<_, Option<Vec<u8>>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

fn put_outcome(put: Put) -> crate::PutOutcome {
    crate::PutOutcome {
        id: put.id,
        version_id: put.version_id,
        last_updated: put.last_updated,
        created: put.kind == PutKind::Created,
    }
}

// ----------------------------------------------------------- conditional ops

impl SqliteStore {
    /// Conditional criteria compiled to SQL.
    ///
    /// Capped at two results, because every caller only needs to distinguish
    /// none / exactly one / more than one — and "more than one" is a 412
    /// regardless of whether it is two matches or two thousand.
    fn criteria_query(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
    ) -> Result<crate::sqlite_search::CompiledQuery, StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        require_criteria(criteria)?;
        crate::sqlite_search::build_search_sql(&self.map, rm, criteria, 2, 0, &[], None)
    }

    /// Create only if nothing matches the criteria (`If-None-Exist`).
    ///
    /// It never replaces a live resource: when nothing matches but the body's
    /// id is currently active, the result is `StoreError::Conflict` with
    /// `expected: 0` and nothing is written (`H5.4e`). When the id is `Unknown`
    /// or `Deleted`, expected version `0` succeeds (`H5.4e`), writing the next
    /// version (`v + 1` after a deletion) while preserving prior history.
    ///
    /// The race this has to survive is two callers submitting the same
    /// `If-None-Exist` at once: both search, both find nothing, and both create.
    /// The search and the create share one `BEGIN IMMEDIATE` transaction
    /// (M14.19a), which admits one writer at a time across every handle and
    /// process on the file, so the second caller searches after the first has
    /// committed.
    pub async fn conditional_create_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &serde_json::Value,
        audit: &crate::Audit,
    ) -> Result<crate::CondCreate, StoreError> {
        self.attach().await?;
        let q = self.criteria_query(rtype, criteria)?;
        // H5.4e: a create must not replace an active resource. With no match,
        // the body's id must have no active current row (`Unknown` or `Deleted`),
        // which is expected version 0. A body without an id is refused by
        // `prepare_put`, so the guard is not `?` yet either.
        let guard = self.put_guard(resource, Some(0));
        // Not `?` yet: a body that would be refused only matters if it is
        // about to be written.
        let prepared = require_same_type(rtype, resource).and_then(|()| self.prepare_put(resource));
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| {
            let mut ids = matching_in(tx, &q)?;
            Ok(match ids.len() {
                0 => {
                    let prepared = prepared?;
                    if let Some((target, id, expected)) = guard? {
                        check_expected(&status_in(tx, &target, &id)?, expected)?;
                    }
                    crate::CondCreate::Created(put_outcome(put_in_tx(
                        tx,
                        &prepared,
                        &audit,
                        signing.as_ref(),
                    )?))
                }
                1 => crate::CondCreate::Existing(ids.remove(0)),
                _ => crate::CondCreate::Multiple,
            })
        })
        .await
    }

    /// Delete the single resource matching the criteria, if there is exactly one.
    ///
    /// More than one match is refused rather than resolved: deleting several
    /// records because a query was less selective than its author believed is
    /// not something to do on a guess. The match and the delete share one
    /// transaction (M14.19a).
    pub async fn conditional_delete_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        audit: &crate::Audit,
    ) -> Result<crate::CondDelete, StoreError> {
        self.attach().await?;
        let q = self.criteria_query(rtype, criteria)?;
        let target = self.delete_target(rtype)?;
        let audit = audit.clone();
        let signing = self.keys.signing().cloned();
        self.write_transaction(move |tx| {
            let ids = matching_in(tx, &q)?;
            Ok(match ids.as_slice() {
                [] => crate::CondDelete::NoMatch,
                [id] => {
                    delete_in_tx(tx, &target, id, &audit, signing.as_ref())?;
                    crate::CondDelete::Deleted
                }
                _ => crate::CondDelete::Multiple,
            })
        })
        .await
    }
}

impl SqliteStore {
    /// Log a chain checkpoint: proof, at a moment, that history verified.
    ///
    /// Deliberately a log line and not a table row. A checkpoint's value comes
    /// from living somewhere the database cannot rewrite — an attacker with
    /// write access could forge a checkpoint stored beside the data it vouches
    /// for, but not one already shipped to a log collector.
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

impl SqliteStore {
    /// Log the witness over the chain heads without verifying history, and say
    /// that it was not verified (`M3.16c`).
    ///
    /// A server emits one at startup, where [`emit_checkpoint`](Self::emit_checkpoint)
    /// would read all of history first.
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

    /// Disclosure-log rows recorded for one resource, newest first.
    ///
    /// Answers "who looked at this patient", which is the question an audit
    /// usually opens with — and the reason the log exists at all (PR12.5).
    pub async fn access_log_for(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::AccessRecord>, StoreError> {
        self.attach().await?;
        let schema = self.map.schema.clone();
        let (rtype, id) = (rtype.to_string(), id.to_string());
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<crate::AccessRecord>, StoreError> {
            let c = conn.blocking_lock();
            let mut st = c
                .prepare(&format!(
                    "SELECT \"request_id\", \"actor\", \"actor_source\", \"client\", \
                            \"interaction\", \"rtype\", \"id\", \"version_id\", \"outcome\", \
                            \"result_count\", \"reason\" \
                     FROM \"{}\".\"fhir_sqlite_access_log\" \
                     WHERE \"rtype\" = ?1 AND \"id\" = ?2 ORDER BY \"seq\" DESC",
                    escape_ident(&schema)
                ))
                .store()?;
            query_access_records(&mut st, &rtype, &id)
        })
        .await
        .map_err(join_err)?
    }
}

fn query_history_entries(
    statement: &mut rusqlite::Statement<'_>,
    id: &str,
) -> Result<Vec<crate::HistEntry>, StoreError> {
    let rows = statement
        .query_map([id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .store()?;
    let mut out = Vec::new();
    for row in rows {
        let (version_id, last_updated, op, raw) = row.store()?;
        let resource = match raw {
            Some(text) => Some(
                serde_json::from_str(&text)
                    .map_err(|error| StoreError::Other(format!("history {version_id}: {error}")))?,
            ),
            None => None,
        };
        out.push(crate::HistEntry {
            version_id,
            last_updated,
            op: op.chars().next().unwrap_or('?'),
            resource,
        });
    }
    Ok(out)
}

fn query_access_records(
    statement: &mut rusqlite::Statement<'_>,
    rtype: &str,
    id: &str,
) -> Result<Vec<crate::AccessRecord>, StoreError> {
    let rows = statement
        .query_map(rusqlite::params![rtype, id], |row| {
            Ok(crate::AccessRecord {
                audit: crate::Audit {
                    request_id: row.get(0)?,
                    actor: row.get(1)?,
                    actor_source: row.get(2)?,
                    client: row.get(3)?,
                    reason: row.get(10)?,
                },
                interaction: row.get(4)?,
                rtype: row.get(5)?,
                id: row.get(6)?,
                version_id: row.get(7)?,
                outcome: row.get(8)?,
                result_count: row.get(9)?,
            })
        })
        .store()?;
    rows.collect::<Result<_, _>>().store()
}

#[cfg(test)]
mod utc_micros_tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_epoch_renders_as_itself() {
        assert_eq!(utc_micros(UNIX_EPOCH), "1970-01-01 00:00:00.000000");
    }

    #[test]
    fn a_leap_day_renders_with_fixed_width_micros() {
        let t = UNIX_EPOCH + Duration::new(951_868_799, 123_456_000);
        assert_eq!(utc_micros(t), "2000-02-29 23:59:59.123456");
    }

    #[test]
    fn a_clock_before_the_epoch_renders_as_the_declared_fallback() {
        let t = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(utc_micros(t), UTC_MICROS_FALLBACK);
        assert_eq!(UTC_MICROS_FALLBACK, "1970-01-01 00:00:00.000000");
    }

    #[test]
    fn since_cutoff_normalises_rfc3339_to_the_stored_form() {
        let ok = |v: &str| since_cutoff(v).expect(v);
        assert_eq!(ok("2026-11-26T19:56:00Z"), "2026-11-26 19:56:00.000000");
        assert_eq!(ok("2026-11-26t19:56:00z"), "2026-11-26 19:56:00.000000");
        assert_eq!(
            ok("2026-11-26T21:56:00+02:00"),
            "2026-11-26 19:56:00.000000"
        );
        assert_eq!(
            ok("2026-11-26T00:30:00-01:00"),
            "2026-11-26 01:30:00.000000"
        );
        assert_eq!(
            ok("2026-01-01T00:30:00+01:00"),
            "2025-12-31 23:30:00.000000"
        );
        assert_eq!(ok("2024-02-29T12:00:00.5Z"), "2024-02-29 12:00:00.500000");
        // Finer than a microsecond rounds up, never down, and carries.
        assert_eq!(
            ok("2026-11-26T19:56:00.0000001Z"),
            "2026-11-26 19:56:00.000001"
        );
        assert_eq!(
            ok("2026-11-26T19:56:00.1234560Z"),
            "2026-11-26 19:56:00.123456"
        );
        assert_eq!(
            ok("2026-11-26T19:56:59.9999995Z"),
            "2026-11-26 19:57:00.000000"
        );
        // The stored form passes through; before the epoch is the epoch.
        assert_eq!(
            ok("2026-11-26 19:56:00.123456"),
            "2026-11-26 19:56:00.123456"
        );
        assert_eq!(ok("1969-12-31T23:59:59Z"), UTC_MICROS_FALLBACK);
        for bad in [
            "yesterday",
            "2026-11-26",
            "2026-11-26T19:56:00",
            "2026-11-26 19:56:00Z",
            "2026-02-30T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-11-26T24:00:00Z",
            "2026-11-26T19:56:00.Z",
            "2026-11-26T19:56:00+2:00",
            "2026-11-26T19:56:00+24:00",
            "2026-11-26T19:56:00Zjunk",
        ] {
            assert!(since_cutoff(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn days_from_civil_inverts_civil_from_days() {
        for days in [-719_468, -1, 0, 1, 19_723, 20_418, 2_932_896] {
            let (y, m, d) = civil_from_days(days).expect("fits");
            assert_eq!(days_from_civil(y, m, d), days, "{y}-{m}-{d}");
        }
    }

    #[test]
    fn civil_from_days_is_exact_and_refuses_what_does_not_fit() {
        assert_eq!(civil_from_days(0), Some((1970, 1, 1)));
        assert_eq!(civil_from_days(-1), Some((1969, 12, 31)));
        assert_eq!(civil_from_days(i64::MAX), None);
    }
}
