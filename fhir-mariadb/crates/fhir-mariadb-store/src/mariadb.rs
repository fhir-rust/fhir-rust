//! The MySQL store (spec section 14, T64).
//!
//! Built alongside the inherited PostgreSQL store rather than replacing it in
//! one edit, for the same reason the SQLite port did: converting every call site
//! at once means nothing compiles, and so nothing is testable, until the whole
//! file is done. The PostgreSQL module is deleted when this one reaches parity.
//!
//! # Differences from the PostgreSQL store that shape this module
//!
//! - **A schema is a database** (M14.21). `CREATE SCHEMA` survives as a synonym
//!   for `CREATE DATABASE`, and qualified names work as before — but identifiers
//!   are backquoted, since `"` is a string delimiter unless the server happens
//!   to run in `ANSI_QUOTES` mode.
//! - **Installation is not atomic** (M14.22). MySQL's DDL implicitly commits, so
//!   the staged-schema-then-rename dance has no equivalent and a failed install
//!   leaves a partial schema behind. This is a real regression from PostgreSQL
//!   and is surfaced, not hidden: `init` reports how far it got.
//! - **`Ext` and `Deep` carry a hash surrogate key** (M14.12). Their natural keys
//!   include unbounded text, which MySQL cannot key on, and a prefix index
//!   cannot enforce uniqueness over the full value. The store computes that hash
//!   here, in Rust — the same reasoning as the canonical form: a rule the
//!   database applies is a rule that can differ between engines.
//! - **The driver is async**, so unlike the SQLite store there is no
//!   `spawn_blocking` around every call.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use fhir_mariadb_map::fold::{FOLD_VERSION, stale_fold_marker};
use fhir_mariadb_map::model::{ColTy, RelMap};
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, Pool};

use crate::{StoreError, UpgradeReport};

/// Render one stored cell as the **text image** the shared reconstruction
/// engine expects, given the column's declared type.
///
/// This exists because the driver is typed and the shared engine is not.
/// `reconstruct::prim_json` parses each column out of a `String`, and for a
/// boolean it accepts exactly `"true"`, `"t"`, `"false"`, or `"f"` — the image
/// PostgreSQL yields. MariaDB binds `Bool` to `TINYINT(1)`, `Int` to `INT`, and
/// the derived sort columns to `DATE`/`DATETIME(6)`, and reads them back over
/// the binary protocol as `Value::Int` and `Value::Date`.
///
/// The previous code asked for a `String` regardless:
///
/// ```ignore
/// if let Some(Some(v)) = row.get::<Option<String>, _>(i + off) {
/// ```
///
/// `mysql_common`'s `FromValue for String` accepts `Bytes` only, and
/// `Row::get` **panics** on a conversion failure rather than returning `None`.
/// So reading any resource carrying a boolean, an integer, or a date did not
/// lose the field — it panicked inside the store:
///
/// ```text
/// Could not retrieve `Option<String>`: Couldn't convert the value `Int(1)`
/// ```
///
/// Since almost every real `Patient` carries `active` or `birthDate`, that made
/// the port unusable for real data, and a panic in a library is a denial of
/// service for whatever hosts it (T11.9). Audit F-20.
///
/// `Ok(None)` means SQL NULL, a legitimately absent element. Anything this
/// cannot render is an error naming the column, never a silent omission (R4.3).
fn cell_text(v: &mysql_async::Value, ty: ColTy, name: &str) -> Result<Option<String>, StoreError> {
    use mysql_async::Value as V;
    let bad = || {
        StoreError::Other(format!(
            "column {name}: cannot render {v:?} as a {ty:?} text image"
        ))
    };
    Ok(match (ty, v) {
        (_, V::NULL) => None,

        // The one type whose SQL image differs from its JSON image.
        (ColTy::Bool, V::Int(i)) => Some(if *i == 0 { "false" } else { "true" }.to_string()),
        (ColTy::Bool, V::UInt(u)) => Some(if *u == 0 { "false" } else { "true" }.to_string()),
        (ColTy::Bool, V::Bytes(b)) => match std::str::from_utf8(b).map_err(|_| bad())? {
            s @ ("true" | "t" | "false" | "f") => Some(s.to_string()),
            "1" => Some("true".to_string()),
            "0" => Some("false".to_string()),
            _ => return Err(bad()),
        },

        (_, V::Int(i)) => Some(i.to_string()),
        (_, V::UInt(u)) => Some(u.to_string()),
        (_, V::Float(f)) => Some(f.to_string()),
        (_, V::Double(d)) => Some(d.to_string()),
        (_, V::Bytes(b)) => Some(std::str::from_utf8(b).map_err(|_| bad())?.to_string()),

        // Derived sort columns (`_sort`), which reconstruction ignores — but
        // they are selected with everything else, so they still have to render
        // rather than blow up. ISO-8601, matching what the shredder wrote.
        (_, V::Date(y, mo, d, h, mi, sec, us)) => Some(if *us == 0 {
            format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{sec:02}")
        } else {
            format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{sec:02}.{us:06}")
        }),
        (_, V::Time(neg, days, h, mi, sec, us)) => {
            let sign = if *neg { "-" } else { "" };
            Some(format!(
                "{sign}{}:{mi:02}:{sec:02}.{us:06}",
                days * 24 + u32::from(*h)
            ))
        }
    })
}

/// A history row's chain tip:
/// `(version_id, last_updated, sha256 link, sha3 link)`.
type ChainTip = (i64, String, Option<Vec<u8>>, Option<Vec<u8>>);

/// What the next history row starts from.
struct NextVersion {
    version_id: i64,
    last_updated: String,
    prev_256: Option<Vec<u8>>,
    prev_3: Option<Vec<u8>>,
}

/// How long one statement may run by default (`M14.39`).
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for a named lock, in seconds: a write for another write of
/// the same resource id, an upgrade for another upgrade.
const LOCK_WAIT_SECS: u32 = 20;

/// Meta key: the fold that wrote the `_norm` values. Absent means version 1.
const META_FOLD_VERSION: &str = "fold_version";

/// Meta key: present while an upgrade still owes a backfill (`L13`).
const META_BACKFILL_PENDING: &str = "backfill_pending";

/// A pool bound to one relational map.
///
/// Unlike SQLite, MariaDB is a real multi-writer server, so pooling is worth
/// having: concurrent writers make progress rather than serialising.
pub struct MariaDbStore {
    pool: Pool,
    map: Arc<RelMap>,
    keys: crate::chain::KeyRing,
}

/// The schema and the signing key's id only. The pool's own `Debug` prints the
/// connection options, password included.
impl std::fmt::Debug for MariaDbStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MariaDbStore")
            .field("schema", &self.map.schema)
            .field("chain_key_id", &self.keys.signing().map(|k| k.id()))
            .finish_non_exhaustive()
    }
}

impl MariaDbStore {
    /// Connect using a URL such as `mysql://root@127.0.0.1:3306`.
    ///
    /// The schema (FHIR version) named by the map is *not* selected as the
    /// default database: every statement qualifies its tables, so leaving the
    /// connection unbound means a mistyped qualification fails loudly instead of
    /// silently hitting whatever database happened to be current.
    /// TLS comes from `FHIR_MARIADB_SSL_MODE` and defaults to verifying
    /// (`O10.7`, **F-54**). Use [`connect_with`](Self::connect_with) to pass a
    /// mode explicitly.
    ///
    /// # Errors
    /// If the DSN is malformed, if `FHIR_MARIADB_SSL_MODE` is not a mode this
    /// port implements, or if the server cannot be reached.
    pub async fn connect(url: &str, map: Arc<RelMap>) -> Result<Self, StoreError> {
        Self::connect_with(url, map, crate::ssl::SslMode::from_env()?).await
    }

    /// Connect with an explicit TLS mode.
    ///
    /// # Errors
    /// If the DSN is malformed or the server cannot be reached. A server that
    /// does not offer TLS fails here under any mode but `Disabled` — which is
    /// the point: `O10.7` would rather this refuse to start than carry PHI in
    /// the clear.
    pub async fn connect_with(
        url: &str,
        map: Arc<RelMap>,
        ssl: crate::ssl::SslMode,
    ) -> Result<Self, StoreError> {
        Self::connect_with_timeout(
            url,
            map,
            ssl,
            Some(statement_timeout(std::env::var_os(STATEMENT_TIMEOUT_MS))?),
        )
        .await
    }

    /// Connect with an explicit TLS mode and statement time limit (`M14.39`).
    ///
    /// `None` leaves the server's own setting in place. [`connect`](Self::connect)
    /// and [`connect_with`](Self::connect_with) take the limit from
    /// `FHIR_MARIADB_STATEMENT_TIMEOUT_MS`, or [`DEFAULT_STATEMENT_TIMEOUT`].
    ///
    /// # Errors
    /// As [`connect_with`](Self::connect_with), and if the limit is under a
    /// millisecond, which the server would read as no limit, or too large for
    /// the server to hold.
    pub async fn connect_with_timeout(
        url: &str,
        map: Arc<RelMap>,
        ssl: crate::ssl::SslMode,
        statement_timeout: Option<Duration>,
    ) -> Result<Self, StoreError> {
        crate::ssl::install_tls_provider();
        let opts = Opts::from_url(url).map_err(|e| StoreError::Db(format!("bad DSN: {e}")))?;
        let mut builder = ssl.apply(
            mysql_async::OptsBuilder::from_opts(opts),
            crate::ssl::root_ca_from_env().as_deref(),
        );
        if let Some(limit) = statement_timeout {
            // `setup` runs on every new connection and after every reset.
            builder = builder.setup(vec![statement_limit_sql(limit)?]);
        }
        let pool = Pool::new(builder);
        // Fail here rather than at first use: a store that constructs
        // successfully and then cannot talk to anything is a worse diagnostic
        // than a connection error at startup.
        let mut conn = pool.get_conn().await.map_err(db_err)?;
        "SELECT 1".ignore(&mut conn).await.map_err(db_err)?;
        drop(conn);
        Ok(Self {
            pool,
            map,
            keys: crate::chain::KeyRing::default(),
        })
    }

    /// Attach a key ring for signing and verifying history.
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

    /// The schema (FHIR version) name this store's map describes.
    #[must_use]
    pub fn schema(&self) -> &str {
        &self.map.schema
    }

    /// The id of the signing key, if this store is keyed.
    #[must_use]
    pub fn chain_key_id(&self) -> Option<String> {
        self.keys.signing().map(|k| k.id().to_string())
    }

    /// A connection without the statement time limit, for work whose length
    /// follows the size of the data: installing, upgrading, backfilling and
    /// walking all of history (`M14.39`).
    async fn maintenance_conn(&self) -> Result<Conn, StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        // The limit comes back before the connection serves anyone else, even
        // where the DSN turns resets off.
        conn.reset_connection(true);
        NO_STATEMENT_LIMIT.ignore(&mut conn).await.map_err(db_err)?;
        Ok(conn)
    }

    /// Is the server reachable?
    pub async fn ping(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        "SELECT 1".ignore(&mut conn).await.map_err(db_err)
    }

    /// Install the schema.
    ///
    /// Idempotent (`G2.5`): when the schema is already installed from the same
    /// `checksum` this does nothing and returns `0`; when it was installed from
    /// a different one it refuses. Until 0.6.10 a second call failed on the
    /// first `CREATE TABLE` whatever the checksum (**F-166**).
    ///
    /// It also refuses an installed schema that is not
    /// [`search_ready`](Self::search_ready) (`L13`).
    ///
    /// Returns the number of statements applied. **Not atomic** — MariaDB commits
    /// DDL implicitly, so a failure part-way leaves the statements that already
    /// ran (M14.22). The error names how many succeeded, because an operator
    /// cleaning up needs to know whether the database is empty or half-built;
    /// "install failed" alone leaves them guessing.
    pub async fn init(&self, checksum: &str) -> Result<usize, StoreError> {
        // G2.5: installing the same artifact again does nothing, and a schema
        // installed from another artifact is refused before any statement runs.
        let mut conn = self.maintenance_conn().await?;
        if let Some(installed) = self.installed_checksum_in(&mut conn).await? {
            if installed == checksum {
                self.search_ready_in(&mut conn).await?;
                return Ok(0);
            }
            return Err(StoreError::Other(format!(
                "schema {} was installed from a different map (checksum {installed}); refusing",
                self.map.schema
            )));
        }
        let statements = fhir_mariadb_map::ddl::ddl(&self.map);
        let mut applied = 0usize;
        for s in &statements {
            if let Err(e) = s.as_str().ignore(&mut conn).await {
                return Err(StoreError::Other(format!(
                    "installing schema: {e}\n\
                     {applied} of {} statement(s) had already been applied and remain \
                     — MySQL commits DDL implicitly, so this schema is partial (spec M14.22)\n\
                     statement was:\n{s}",
                    statements.len()
                )));
            }
            applied += 1;
        }
        let schema = quote_ident(&self.map.schema);
        // The map asset itself, gzipped and hex-coded, is what makes `upgrade`
        // possible: an upgrade diffs the installed map against the current one,
        // and a checksum says only *that* something changed, never *what*
        // (`M14.33`). Hex rather than base64 so the encoding matches every other
        // port's byte for byte.
        let asset_hex = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        conn.exec_drop(
            format!(
                "INSERT INTO {schema}.`fhir_mariadb_meta` (`key`, `value`) \
                 VALUES ('map_checksum', ?), ('fhir_version', ?), ('map_asset', ?), \
                        ('{META_FOLD_VERSION}', ?)"
            ),
            (
                checksum,
                self.map.fhir_version.as_str(),
                &asset_hex,
                FOLD_VERSION.to_string(),
            ),
        )
        .await
        .map_err(db_err)?;
        Ok(applied)
    }

    /// The map the installed schema was generated from (`M14.30`), or `None` when
    /// nothing is installed or the schema records none. A caller compares it with
    /// the map it is about to serve.
    ///
    /// # Errors
    /// If the stored map cannot be read, or on a database failure.
    pub async fn installed_map(&self) -> Result<Option<RelMap>, StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        if self.installed_checksum_in(&mut conn).await?.is_none() {
            return Ok(None);
        }
        let hex = self.meta(&mut conn, "map_asset").await?;
        hex.map(|hex| stored_map(&hex)).transpose()
    }

    /// The checksum of the installed schema, or `None` if none is installed.
    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        self.installed_checksum_in(&mut conn).await
    }

    async fn installed_checksum_in(&self, conn: &mut Conn) -> Result<Option<String>, StoreError> {
        let present: Option<i64> = conn
            .exec_first(
                "SELECT 1 FROM information_schema.tables \
                 WHERE table_schema = ? AND table_name = 'fhir_mariadb_meta'",
                (&self.map.schema,),
            )
            .await
            .map_err(db_err)?;
        if present.is_none() {
            return Ok(None);
        }
        self.meta(conn, "map_checksum").await
    }

    /// One value from the meta table, which must exist.
    async fn meta(&self, conn: &mut Conn, key: &str) -> Result<Option<String>, StoreError> {
        let schema = quote_ident(&self.map.schema);
        conn.exec_first(
            format!("SELECT `value` FROM {schema}.`fhir_mariadb_meta` WHERE `key` = ?"),
            (key,),
        )
        .await
        .map_err(db_err)
    }

    /// The fold that wrote the installed `_norm` values; absent means 1 (`L12`).
    async fn installed_fold_version(&self, conn: &mut Conn) -> Result<u32, StoreError> {
        match self.meta(conn, META_FOLD_VERSION).await? {
            None => Ok(1),
            Some(v) => v.parse().map_err(|_| {
                StoreError::Other(format!(
                    "schema {}: the recorded fold version is not a number",
                    self.map.schema
                ))
            }),
        }
    }

    /// Can string searches be trusted to find every stored name (`L13`)?
    ///
    /// `Ok` only when the stored folded values were written by this build's fold
    /// and no backfill is outstanding. Otherwise a search would silently miss
    /// rows, so a server MUST NOT mount the schema.
    ///
    /// # Errors
    /// If the schema is not installed or not ready, naming the remedy, or on a
    /// database failure.
    pub async fn search_ready(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        if self.installed_checksum_in(&mut conn).await?.is_none() {
            return Err(StoreError::Other(format!(
                "schema {} is not installed; run init",
                self.map.schema
            )));
        }
        self.search_ready_in(&mut conn).await
    }

    async fn search_ready_in(&self, conn: &mut Conn) -> Result<(), StoreError> {
        let schema = &self.map.schema;
        let version = self.installed_fold_version(conn).await?;
        let stale = stale_fold_marker(version)
            .map_err(|e| StoreError::Other(format!("schema {schema}: {e}")))?;
        if stale.is_some() {
            return Err(StoreError::Other(format!(
                "schema {schema}: its search values were folded under fold version {version} and \
                 this build uses {FOLD_VERSION}, so searches would miss names; run upgrade (L13)"
            )));
        }
        if self.meta(conn, META_BACKFILL_PENDING).await?.is_some() {
            return Err(StoreError::Other(format!(
                "schema {schema}: an upgrade has not finished filling the search values, so \
                 searches would miss names; run upgrade again (L13)"
            )));
        }
        Ok(())
    }

    /// Upgrade an installed schema to this store's map: additive changes (new
    /// tables, columns, indexes) apply automatically; destructive ones require
    /// `allow_destructive`. Column type changes always refuse (`O10.4a`, `L12`).
    ///
    /// Closes this port's share of audit **F-15**. Two differences from
    /// `fhir-sqlite`'s, both mariadb's doing:
    ///
    /// 1. **There is no transaction.** MariaDB commits DDL implicitly, so an
    ///    upgrade that fails partway leaves a schema that is neither the old one
    ///    nor the new one. That cannot be prevented here, so it is *reported*:
    ///    the error names how many statements had already been applied and that
    ///    they remain (`M14.22`, `M14.35`). SQLite's "it either lands or it does
    ///    not" is not available.
    /// 2. **The access-log indexes are not idempotent.** MariaDB has no
    ///    `CREATE INDEX IF NOT EXISTS`, so reconciling `schema_wide_objects`
    ///    wholesale fails on the second run with `Duplicate key name`. They are
    ///    filtered against `information_schema.statistics` (**F-28**).
    ///
    /// The audit envelope is likewise filtered, against
    /// `information_schema.columns`, exactly as `ddl::history_audit_columns`
    /// tells its caller to do.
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
    /// under the new one, `version_id` and `last_updated` preserved, no history
    /// entry (a representation change is not a new version), verified
    /// byte-identical before anything is dropped.
    ///
    /// **MariaDB's failure story is reported-partial** (`M14.38`), because
    /// `M14.22` already is: this engine commits DDL implicitly, so an upgrade
    /// cannot be one transaction and a failure leaves a schema that is neither
    /// the old one nor the new one. The re-shred inherits that and adds a
    /// guarantee of its own — each *resource* moves inside an InnoDB
    /// transaction, so no resource is ever half-carried, and the drops run only
    /// after every moved source is verified empty. A failure part-way is
    /// reported with what had been applied, and rerunning resumes: the plan is
    /// made against the live catalogue, so what an earlier run already did is
    /// not repeated.
    ///
    /// The upgrade also refolds values written under an older fold (`L13`), even
    /// when the checksum is already the current one. No older build may write
    /// to the schema afterwards: it would store values folded the old way.
    ///
    /// One upgrade of a schema runs at a time. A rerun waits for a statement the
    /// interrupted run left executing on the server.
    pub async fn upgrade_with(
        &self,
        checksum: &str,
        opts: crate::UpgradeOpts,
    ) -> Result<UpgradeReport, StoreError> {
        let held = NamedLock::acquire(
            self.maintenance_conn().await?,
            &[&self.map.schema],
            "another upgrade of this schema is still running (M14.38)",
        )
        .await;
        let mut held = held.map_err(TxError::into_inner)?;
        let done = self.upgrade_in(&mut held.conn, checksum, opts).await;
        held.release().await;
        done
    }

    async fn upgrade_in(
        &self,
        conn: &mut Conn,
        checksum: &str,
        opts: crate::UpgradeOpts,
    ) -> Result<UpgradeReport, StoreError> {
        let s = self.map.schema.clone();
        // Two forms, deliberately. `ddl::` functions add their own backticks, so
        // they take the raw name; hand-written SQL below takes the quoted one.
        // Passing the quoted name to `ddl::` yields ``` ``schema`` ``` and a
        // syntax error, which is how this was caught against a live server.
        let esc = quote_ident(&s);
        let raw = s.as_str();

        // Distinguish "never installed" from "installed before the asset was
        // recorded": the remedies differ, `init` versus a reload.
        let meta_exists: Option<i64> = conn
            .exec_first(
                "SELECT COUNT(*) FROM information_schema.tables \
                 WHERE table_schema = ? AND table_name = ?",
                (&s, "fhir_mariadb_meta"),
            )
            .await
            .map_err(db_err)?;
        if count_of(meta_exists, "information_schema.tables count")? == 0 {
            return Err(StoreError::Other(format!("schema {s} is not installed")));
        }
        let old_hex: String = conn
            .exec_first(
                format!("SELECT `value` FROM {esc}.`fhir_mariadb_meta` WHERE `key` = 'map_asset'"),
                (),
            )
            .await
            .map_err(db_err)?
            .ok_or_else(|| {
                StoreError::Other(
                    "installed schema predates upgrade support (no stored map asset); \
                     reinstall with `init` to make later upgrades possible"
                        .into(),
                )
            })?;
        let old_map = stored_map(&old_hex)?;

        // Before anything changes: a fold this build does not know is refused.
        let stale = stale_fold_marker(self.installed_fold_version(&mut *conn).await?)
            .map_err(|e| StoreError::Other(format!("schema {s}: {e}")))?;

        let live = Catalogue::read(&mut *conn, &s).await?;
        let (adds, destructive) = self.diff_maps(&old_map, raw, &esc, &live)?;
        // O10.4b: a moved column is not a drop. A map change that relocates
        // an element between tables (G2.6a's force-split, F-90) reaches the
        // diff as an ADD plus a DROP, and `allow_destructive` was defined
        // for abandoning data, not relocating it. Refuse a data-bearing
        // move by name, independent of the flag; an empty source proceeds.
        // Checked before the destructive gate: "rerun with
        // --allow-destructive" is the wrong advice for a relocation.
        let mut moved = old_map.moved_columns(&self.map);
        // Columns are dropped only once verified empty, so a source that is
        // gone was carried by an earlier run.
        moved.retain(|(t, col, _)| live.has_column(t, col));
        if !moved.is_empty() && !opts.reshred_moved {
            let mut data_bearing: Vec<String> = Vec::new();
            for (t, col, nt) in &moved {
                let has: Option<i64> = conn
                    .exec_first(
                        format!(
                            "SELECT EXISTS(SELECT 1 FROM {esc}.`{t}` WHERE `{col}` IS NOT NULL)"
                        ),
                        (),
                    )
                    .await
                    .map_err(db_err)?;
                if count_of(has, "EXISTS probe")? != 0 {
                    data_bearing.push(format!("{t}.{col} → {nt}"));
                }
            }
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

        let (n_add, n_drop) = (adds.len(), destructive.len());
        let mut applied = 0usize;

        // Adds first: a resource type new in this artifact has no tables until
        // `adds` creates them, and reconciliation would otherwise alter a table
        // that does not exist.
        //
        // The reconcile set is then computed **against the database as the adds
        // left it**, not as it was before. A history table created a moment ago
        // by `create_table` already carries the audit envelope, so building the
        // filter beforehand would emit an `ADD COLUMN` for every envelope column
        // it was about to gain and fail with `Duplicate column name 'actor'` —
        // which is exactly what a live server said when this was written the
        // other way round.
        let apply = async |stmts: &[String], applied: &mut usize, conn: &mut mysql_async::Conn| {
            for stmt in stmts {
                if let Err(e) = stmt.as_str().ignore(&mut *conn).await {
                    return Err(StoreError::Other(format!(
                        "upgrade: {e}\n\
                         {applied} statement(s) had already been applied and remain \
                         — MariaDB commits DDL implicitly, so this schema is partial \
                         (spec M14.22, M14.35)\n\
                         statement was:\n{stmt}"
                    )));
                }
                *applied += 1;
            }
            Ok(())
        };
        apply(&adds, &mut applied, &mut *conn).await?;

        // Reconciliation: objects the per-resource diff cannot see. The two
        // tables carry IF NOT EXISTS; the indexes do not, so they are filtered.
        let after_adds = Catalogue::read(&mut *conn, &s).await?;
        let mut reconcile: Vec<String> = fhir_mariadb_map::ddl::schema_wide_objects(raw)
            .into_iter()
            .filter(|stmt| !after_adds.has_index_of(stmt))
            .collect();
        for rm in self.map.resources.values() {
            // Like the indexes, the types can change while the map does not.
            reconcile.extend(rm.tables.iter().filter_map(|t| {
                let create = fhir_mariadb_map::ddl::create_table(raw, rm, t);
                after_adds.widening(raw, &t.name, &create)
            }));
            if let Some((_, hist)) = rm.find_table(fhir_mariadb_map::model::TableKind::History) {
                reconcile.extend(
                    fhir_mariadb_map::ddl::history_audit_columns(raw, &hist.name)
                        .into_iter()
                        .filter(|stmt| match added_column_name(stmt) {
                            Some(c) => !after_adds.has_column(&hist.name, &c),
                            None => true,
                        }),
                );
                // DROP … IF EXISTS then CREATE, so genuinely idempotent.
                reconcile.extend(fhir_mariadb_map::ddl::append_only_triggers(raw, &hist.name));
            }
            // Their replacements are among the adds, so no search is without one.
            reconcile.extend(
                fhir_mariadb_map::ddl::superseded_indexes(rm)
                    .into_iter()
                    .filter(|target| after_adds.indexes.contains(target))
                    .map(|(table, index)| format!("DROP INDEX `{index}` ON {esc}.`{table}`")),
            );
        }
        apply(&reconcile, &mut applied, &mut *conn).await?;

        // O10.4c: carry data across relocated columns by re-shredding each
        // affected resource. Placed after the additive DDL (the new tables must
        // exist) and before the destructive DDL (the old columns must still be
        // readable).
        //
        // One InnoDB transaction per resource. MariaDB cannot put the *schema*
        // change in a transaction at all (M14.22), so this port cannot offer
        // SQLite's all-or-nothing (fhir-sqlite M14.31); what it can offer is
        // that no single resource is ever half-carried, and that nothing is
        // dropped until every moved source is verified empty. M14.38 states
        // both halves.
        let mut reshredded = 0usize;
        if opts.reshred_moved && !moved.is_empty() {
            let mut rtypes: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for (t, _, _) in &moved {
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
                    .exec(format!("SELECT `id` FROM {esc}.{base_q} ORDER BY `id`"), ())
                    .await
                    .map_err(db_err)?;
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
                            "SELECT COUNT(*) FROM {esc}.{} WHERE {} = ? AND {} IS NOT NULL",
                            quote_ident(t),
                            quote_ident(key),
                            quote_ident(c)
                        )
                    })
                    .collect();
                for id in ids {
                    let mut attempt: u32 = 0;
                    let carried = loop {
                        let res: Result<bool, TxError> = async {
                            let mut tx = conn
                                .start_transaction(repeatable_read())
                                .await
                                .map_err(tx_db_err)?;
                            // Lock the row **before** reading the resource (O10.4d). A writer
                            // landing between the read and the delete would have its change
                            // overwritten by what was read before it.
                            let row: Option<(i64, String)> = tx
                                .exec_first(
                                    format!(
                                        // DATE_FORMAT, as every other reader of this
                                        // column does: the driver hands back a temporal
                                        // value otherwise, and the re-shred has to write
                                        // the timestamp back in the same text form `put`
                                        // used.
                                        "SELECT `version_id`, \
                                         DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f') \
                                         FROM {esc}.{base_q} WHERE `id` = ? FOR UPDATE"
                                    ),
                                    (&id,),
                                )
                                .await
                                .map_err(tx_db_err)?;
                            let Some((version_id, ts)) = row else {
                                tx.rollback().await.map_err(tx_db_err)?;
                                return Ok(false);
                            };
                            // O10.4e: nothing in a moved source, nothing to carry. This resource may
                            // already be in the new shape, and rewriting it from the old shape would
                            // drop what was relocated.
                            let mut holds = false;
                            for sql in &sources {
                                let n: Option<i64> =
                                    tx.exec_first(sql, (&id,)).await.map_err(tx_db_err)?;
                                if count_of(n, "moved source count")? > 0 {
                                    holds = true;
                                    break;
                                }
                            }
                            if !holds {
                                tx.rollback().await.map_err(tx_db_err)?;
                                return Ok(false);
                            }
                            // The snapshot dates from the first plain read, which
                            // came after the lock. An earlier run may have dropped
                            // part of the old shape, hence `live`.
                            let Some(value) =
                                recon_in(&mut tx, &esc, old_rm, &id, Some(&live)).await?
                            else {
                                tx.rollback().await.map_err(tx_db_err)?;
                                return Ok(false);
                            };
                            tx.exec_drop(
                                format!("DELETE FROM {esc}.{base_q} WHERE `id` = ?"),
                                (&id,),
                            )
                            .await
                            .map_err(tx_db_err)?;
                            let out = fhir_mariadb_map::shred::shred_stored(new_rm, &value)
                                .map_err(|e| TxError::Fatal(e.into()))?;
                            write_shredded(
                                &mut tx, &esc, &base_q, new_rm, &id, version_id, &ts, &out,
                            )
                            .await?;

                            // Verified before the commit, while the row is still
                            // locked: afterwards an ordinary write would read as a
                            // re-shred gone wrong.
                            let back = recon_in(&mut tx, &esc, new_rm, &id, None).await?;
                            if back.as_ref().map(fhir_mariadb_map::canon::canonicalize)
                                != Some(fhir_mariadb_map::canon::canonicalize(&value))
                            {
                                tx.rollback().await.map_err(tx_db_err)?;
                                return Err(TxError::Fatal(StoreError::Other(format!(
                                    "re-shred verification failed for {rtype}/{id}: the \
                                     new-shape reconstruction is not byte-identical. This \
                                     resource was rolled back; {reshredded} resource(s) \
                                     carried before it remain carried; no column has been \
                                     dropped (M14.38)"
                                ))));
                            }
                            tx.commit().await.map_err(tx_db_err)?;
                            Ok(true)
                        }
                        .await;
                        match res {
                            Ok(v) => break v,
                            Err(TxError::Fatal(e)) => return Err(e),
                            Err(TxError::Deadlock(e)) => {
                                attempt = deadlock_backoff(attempt, e).await?;
                            }
                        }
                    };
                    if carried {
                        reshredded += 1;
                    }
                }
            }
            // Every moved source must now be empty, checked before the drops so
            // a miss aborts with the data still in place.
            for (t, col, nt) in &moved {
                let has: Option<i64> = conn
                    .exec_first(
                        format!(
                            "SELECT EXISTS(SELECT 1 FROM {esc}.`{t}` WHERE `{col}` IS NOT NULL)"
                        ),
                        (),
                    )
                    .await
                    .map_err(db_err)?;
                if count_of(has, "EXISTS probe")? != 0 {
                    return Err(StoreError::Other(format!(
                        "re-shred left data behind in {t}.{col} (destined for {nt}); \
                         nothing has been dropped — rerun to resume"
                    )));
                }
            }
        }

        apply(&destructive, &mut applied, &mut *conn).await?;

        // The new checksum, the fold version and the outstanding backfill are
        // recorded together, so no interruption leaves a schema that looks
        // current while its search values are not (L13).
        let mut attempt = 0;
        loop {
            match self.record_upgrade(&mut *conn, checksum, stale).await {
                Ok(()) => break,
                Err(TxError::Fatal(e)) => return Err(e),
                Err(TxError::Deadlock(e)) => attempt = deadlock_backoff(attempt, e).await?,
            }
        }
        let folded = self.backfill_in(&mut *conn).await?;
        conn.exec_drop(
            format!("DELETE FROM {esc}.`fhir_mariadb_meta` WHERE `key` = ?"),
            (META_BACKFILL_PENDING,),
        )
        .await
        .map_err(db_err)?;
        Ok(UpgradeReport {
            reshredded,
            additive: n_add,
            destructive: n_drop,
            folded,
        })
    }

    /// Record this store's map as the installed one, with the backfill still
    /// outstanding, and empty the folded values the installed fold left stale.
    ///
    /// Only the `_norm` columns hold folded text here: this dialect has no
    /// bounded adjuncts (`U9`, `ddl::TEXT_ADJUNCTS`).
    async fn record_upgrade(
        &self,
        conn: &mut Conn,
        checksum: &str,
        stale: Option<&str>,
    ) -> Result<(), TxError> {
        let esc = quote_ident(&self.map.schema);
        let asset = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(tx_db_err)?;
        if let Some(marker) = stale {
            for (table, _, dst) in self.norm_columns() {
                tx.exec_drop(
                    format!("UPDATE {esc}.`{table}` SET `{dst}` = NULL WHERE `{dst}` LIKE ?"),
                    (format!("%{marker}%"),),
                )
                .await
                .map_err(tx_db_err)?;
            }
        }
        let fold_version = FOLD_VERSION.to_string();
        for (k, v) in [
            ("map_checksum", checksum),
            ("fhir_version", self.map.fhir_version.as_str()),
            ("map_asset", asset.as_str()),
            (META_FOLD_VERSION, fold_version.as_str()),
            (META_BACKFILL_PENDING, "1"),
        ] {
            tx.exec_drop(
                format!("REPLACE INTO {esc}.`fhir_mariadb_meta` (`key`, `value`) VALUES (?, ?)"),
                (k, v),
            )
            .await
            .map_err(tx_db_err)?;
        }
        tx.commit().await.map_err(tx_db_err)
    }

    /// Every `(table, source column, folded column)` of this store's map.
    fn norm_columns(&self) -> Vec<(&str, &str, &str)> {
        let tables = self.map.resources.values().flat_map(|rm| &rm.tables);
        tables
            .flat_map(|t| {
                let pairs = t.norm_cols.iter();
                pairs.map(|(src, dst)| (t.name.as_str(), src.as_str(), dst.as_str()))
            })
            .collect()
    }

    /// Diff the installed map against this store's, by name, across all
    /// resources. A column whose *type* changed is neither additive nor
    /// destructive: it is an error, because a type change means the shred writes
    /// a different value shape and rewriting stored data is a migration somebody
    /// must design (`L12`).
    ///
    /// What `live` shows an interrupted upgrade already did is left out, so the
    /// upgrade can be run again (`M14.38`).
    fn diff_maps(
        &self,
        old_map: &RelMap,
        raw: &str,
        esc: &str,
        live: &Catalogue,
    ) -> Result<(Vec<String>, Vec<String>), StoreError> {
        use std::collections::{HashMap, HashSet};
        let (mut adds, mut destructive) = (Vec::new(), Vec::new());
        let mut old_tables: HashMap<&str, &fhir_mariadb_map::model::Table> = HashMap::new();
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
                    let create = fhir_mariadb_map::ddl::create_table(raw, rm, t);
                    // A table of that name with another shape is not ours: the
                    // CREATE then fails and is reported.
                    if !live.has_table_of(&t.name, &create) {
                        adds.push(create);
                    }
                    continue;
                };
                let old_cols: HashMap<&str, ColTy> =
                    old_t.cols.iter().map(|c| (c.name.as_str(), c.ty)).collect();
                let new_cols: HashSet<&str> = t.cols.iter().map(|c| c.name.as_str()).collect();
                for c in &t.cols {
                    match old_cols.get(c.name.as_str()) {
                        None => {
                            let def = fhir_mariadb_map::ddl::col_sql(c.ty);
                            match live.column(&t.name, &c.name) {
                                None => adds.push(format!(
                                    "ALTER TABLE {esc}.`{}` ADD COLUMN `{}` {def}",
                                    t.name, c.name
                                )),
                                Some(found) if !found.is(def) => {
                                    return Err(StoreError::Other(format!(
                                        "column {}.{} already exists as {}, not {def}; manual \
                                         migration required",
                                        t.name, c.name, found.data_type
                                    )));
                                }
                                Some(_) => {}
                            }
                        }
                        Some(old_ty) if *old_ty != c.ty => {
                            return Err(StoreError::Other(format!(
                                "column {}.{} changed type {:?} → {:?}; manual migration required",
                                t.name, c.name, old_ty, c.ty
                            )));
                        }
                        Some(_) => {}
                    }
                }
                // In the old map's order, not the hash map's, so the plan is
                // the same on every run.
                for c in &old_t.cols {
                    if !new_cols.contains(c.name.as_str()) && live.has_column(&t.name, &c.name) {
                        destructive.push(format!(
                            "ALTER TABLE {esc}.`{}` DROP COLUMN `{}`",
                            t.name, c.name
                        ));
                    }
                }
            }
        }
        // Every foreign key points from a child table to its resource's base
        // table, so base tables are dropped last; otherwise by name.
        let mut dropped: Vec<(bool, &str)> = old_tables
            .iter()
            .filter(|(name, _)| !new_names.contains(*name) && live.tables.contains_key(**name))
            .map(|(name, t)| (t.kind == fhir_mariadb_map::model::TableKind::Base, *name))
            .collect();
        dropped.sort_unstable();
        for (_, name) in dropped {
            destructive.push(format!("DROP TABLE {esc}.`{name}`"));
        }
        // Compared with the catalogue, not with the old map's: a release can
        // change the indexes while the map stays the same (M14.40).
        for rm in self.map.resources.values() {
            for stmt in fhir_mariadb_map::ddl::search_indexes(raw, rm) {
                if !live.has_index_of(&stmt) {
                    adds.push(stmt);
                }
            }
        }
        Ok((adds, destructive))
    }

    /// Populate folded search columns (P6.6) for rows written before the column
    /// existed, returning how many distinct values were folded.
    ///
    /// An upgrade that added the column would otherwise leave it NULL on every
    /// existing row, and every non-`:exact` string search compares that column —
    /// so those resources would silently stop matching their own values. **Silent
    /// under-return is the one failure mode a clinical search must not have**,
    /// which is why this runs as part of the upgrade rather than as a step an
    /// operator can forget (`L13`, `L14`).
    ///
    /// Folds distinct *values* rather than rows — a surname repeats across
    /// patients — in bounded batches, and is **resumable**: each pass looks only
    /// at rows still NULL, so an interrupted run resumes where it stopped.
    pub async fn backfill_norm(&self) -> Result<usize, StoreError> {
        let mut conn = self.maintenance_conn().await?;
        self.backfill_in(&mut conn).await
    }

    async fn backfill_in(&self, conn: &mut Conn) -> Result<usize, StoreError> {
        const BATCH: usize = 1000;
        let esc = quote_ident(&self.map.schema);
        let mut total = 0usize;
        for (tn, src, dst) in self.norm_columns() {
            loop {
                let vals: Vec<String> = conn
                    .exec(
                        format!(
                            "SELECT DISTINCT CAST(`{src}` AS BINARY) FROM {esc}.`{tn}` \
                             WHERE `{dst}` IS NULL AND `{src}` IS NOT NULL LIMIT {BATCH}"
                        ),
                        (),
                    )
                    .await
                    .map_err(db_err)?;
                if vals.is_empty() {
                    break;
                }
                // Byte for byte as well (see `eq_exact` in the search builder):
                // the column's collation calls "Smith" and "Smith " equal, and
                // they do not fold alike. No early exit on a short batch,
                // because `DISTINCT` over a long value may compare only a prefix.
                let sql = format!(
                    "UPDATE {esc}.`{tn}` SET `{dst}` = ? WHERE `{src}` = ? \
                     AND CAST(`{src}` AS BINARY) = CAST(? AS BINARY) AND `{dst}` IS NULL"
                );
                for v in &vals {
                    conn.exec_drop(&sql, (fhir_mariadb_map::fold::fold(v), v, v))
                        .await
                        .map_err(db_err)?;
                }
                total += vals.len();
            }
        }
        Ok(total)
    }

    /// How many tables the installed schema has, for tests and diagnostics.
    pub async fn table_count(&self) -> Result<usize, StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let n: Option<i64> = conn
            .exec_first(
                "SELECT count(*) FROM information_schema.tables WHERE table_schema = ?",
                (&self.map.schema,),
            )
            .await
            .map_err(db_err)?;
        count_usize(n, "information_schema count")
    }

    /// How many append-only triggers the installed schema has.
    ///
    /// Worth being able to count separately from tables: the triggers are the
    /// enforcement behind M3.17, and a schema that installed its tables but not
    /// its triggers would look healthy while guaranteeing nothing.
    pub async fn trigger_count(&self) -> Result<usize, StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let n: Option<i64> = conn
            .exec_first(
                "SELECT count(*) FROM information_schema.triggers WHERE trigger_schema = ?",
                (&self.map.schema,),
            )
            .await
            .map_err(db_err)?;
        count_usize(n, "information_schema count")
    }

    /// Drop the schema and everything in it.
    pub async fn drop_schema(&self) -> Result<(), StoreError> {
        let mut conn = self.maintenance_conn().await?;
        format!("DROP SCHEMA IF EXISTS {}", quote_ident(&self.map.schema))
            .ignore(&mut conn)
            .await
            .map_err(db_err)
    }

    /// Run a statement directly.
    ///
    /// For tests and operator tooling only: nothing in the store's own paths
    /// interpolates SQL like this, and the fuzz invariant that attacker values
    /// reach the database as parameters applies to those paths, not to a
    /// deliberate escape hatch.
    pub async fn exec_raw(&self, sql: &str) -> Result<(), StoreError> {
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        sql.ignore(&mut conn).await.map_err(db_err)
    }

    /// Close the pool. Not required — dropping the store is enough — but useful
    /// in tests, which otherwise race the pool's background cleanup.
    pub async fn close(self) -> Result<(), StoreError> {
        self.pool.disconnect().await.map_err(db_err)
    }
}

/// The surrogate primary key for an `Ext` or `Deep` row (M14.12).
///
/// Those tables' natural keys include unbounded text, which MySQL cannot key on,
/// and a prefix index is not a substitute: it cannot enforce uniqueness over the
/// full value, so two rows differing only past the prefix would collide and
/// silently lose data.
///
/// The components are joined with a delimiter that cannot occur in any of them,
/// rather than concatenated. Concatenation would make `("ab", "c")` and
/// `("a", "bc")` hash identically — a collision that would look exactly like
/// data loss and be very hard to trace back to here.
#[must_use]
pub fn surrogate_key(parts: &[&str]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0x00]);
    }
    h.finalize().into()
}

/// Backquote an identifier, doubling any embedded backquote.
///
/// Schema and table names come from the generator rather than from a request,
/// so this is belt-and-braces — but an interpolated identifier is exactly the
/// shape that becomes an injection the day someone makes it configurable.
fn quote_ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

/// A map from its stored form.
fn stored_map(hex: &str) -> Result<RelMap, StoreError> {
    let bytes =
        crate::chain::hex_decode(hex).map_err(|_| StoreError::Other("bad hex asset".into()))?;
    RelMap::from_gz_bytes(&bytes)
        .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))
}

fn db_err(e: mysql_async::Error) -> StoreError {
    if is_away(&e) {
        StoreError::Pool(e.to_string())
    } else {
        StoreError::Db(e.to_string())
    }
}

/// Whether the server cannot be reached, is closing, or has no room: the same
/// request can succeed later. A query ended by the statement limit is not here,
/// because it would take as long again.
fn is_away(e: &mysql_async::Error) -> bool {
    use mysql_async::{DriverError, Error};
    match e {
        Error::Io(_)
        | Error::Driver(DriverError::ConnectionClosed | DriverError::PoolDisconnected) => true,
        // Too many connections, shutdown in progress, and the two limits per user.
        Error::Server(e) => matches!(e.code, 1040 | 1053 | 1203 | 1226),
        _ => false,
    }
}

const MAX_DEADLOCK_RETRIES: u32 = 4;

enum TxError {
    Deadlock(StoreError),
    Fatal(StoreError),
}

impl TxError {
    fn into_inner(self) -> StoreError {
        match self {
            Self::Deadlock(e) | Self::Fatal(e) => e,
        }
    }
}

impl From<StoreError> for TxError {
    fn from(e: StoreError) -> Self {
        Self::Fatal(e)
    }
}

fn is_deadlock(e: &mysql_async::Error) -> bool {
    matches!(
        e,
        mysql_async::Error::Server(s) if s.code == 1213 || s.state == "40001"
    )
}

fn tx_db_err(e: mysql_async::Error) -> TxError {
    if is_deadlock(&e) {
        TxError::Deadlock(db_err(e))
    } else {
        TxError::Fatal(db_err(e))
    }
}

async fn deadlock_backoff(attempt: u32, err: StoreError) -> Result<u32, StoreError> {
    if attempt >= MAX_DEADLOCK_RETRIES {
        return Err(err);
    }
    let ms = 5_u64.checked_shl(attempt).unwrap_or(80);
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    Ok(attempt.checked_add(1).unwrap_or(MAX_DEADLOCK_RETRIES))
}

async fn retry_deadlock<T, F, Fut>(mut op: F) -> Result<T, StoreError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, TxError>>,
{
    let mut attempt = 0;
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(TxError::Fatal(e)) => return Err(e),
            Err(TxError::Deadlock(e)) => attempt = deadlock_backoff(attempt, e).await?,
        }
    }
}

/// The stored map asset is gzip and the meta table's `value` is text, so it
/// travels as hex — the same encoding every other port uses, so an asset can be
/// lifted from one port's meta table into another's.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the live schema holds. An upgrade is planned against this as well as
/// against the last recorded map, which an interrupted upgrade leaves behind
/// (`M14.38`).
struct Catalogue {
    tables: HashMap<String, HashMap<String, LiveColumn>>,
    /// `(table, index)`.
    indexes: HashSet<(String, String)>,
}

struct LiveColumn {
    data_type: String,
    collation: Option<String>,
}

impl LiveColumn {
    /// Is this the column that the definition `def` would create, or the one an
    /// older version would have, which `Catalogue::widening` turns into it?
    fn is(&self, def: &str) -> bool {
        let word = |s: &str| -> String {
            s.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect()
        };
        let collation = def.split_once(" COLLATE ").map(|(_, rest)| word(rest));
        let wanted = word(def);
        let narrow = wanted == "LONGTEXT" && self.data_type.eq_ignore_ascii_case("text");
        (narrow || self.data_type.eq_ignore_ascii_case(&wanted))
            && collation.is_none_or(|c| self.collation.as_deref() == Some(c.as_str()))
    }
}

impl Catalogue {
    async fn read(conn: &mut Conn, schema: &str) -> Result<Self, StoreError> {
        let rows: Vec<mysql_async::Row> = conn
            .exec(
                "SELECT table_name, column_name, data_type, collation_name \
                 FROM information_schema.columns WHERE table_schema = ?",
                (schema,),
            )
            .await
            .map_err(db_err)?;
        let mut tables: HashMap<String, HashMap<String, LiveColumn>> = HashMap::new();
        for r in rows {
            tables.entry(col(&r, 0, "table_name")?).or_default().insert(
                col(&r, 1, "column_name")?,
                LiveColumn {
                    data_type: col(&r, 2, "data_type")?,
                    collation: col(&r, 3, "collation_name")?,
                },
            );
        }
        let indexes: Vec<(String, String)> = conn
            .exec(
                "SELECT DISTINCT table_name, index_name FROM information_schema.statistics \
                 WHERE table_schema = ?",
                (schema,),
            )
            .await
            .map_err(db_err)?;
        Ok(Self {
            tables,
            indexes: indexes.into_iter().collect(),
        })
    }

    fn column(&self, table: &str, column: &str) -> Option<&LiveColumn> {
        self.tables.get(table)?.get(column)
    }

    fn has_column(&self, table: &str, column: &str) -> bool {
        self.column(table, column).is_some()
    }

    /// Does `table` exist with every column that `create` gives it? The server
    /// creates a table whole or not at all.
    fn has_table_of(&self, table: &str, create: &str) -> bool {
        created_columns(create)
            .iter()
            .all(|(name, def)| self.column(table, name).is_some_and(|c| c.is(def)))
    }

    /// The statement that gives `table` the text columns `create` would, where
    /// an older schema has `TEXT`, which ends at 65,535 bytes (`M14.41`).
    fn widening(&self, schema: &str, table: &str, create: &str) -> Option<String> {
        let columns: Vec<String> = created_columns(create)
            .into_iter()
            .filter(|(name, def)| {
                def.starts_with("LONGTEXT")
                    && self
                        .column(table, name)
                        .is_some_and(|c| c.data_type.eq_ignore_ascii_case("text"))
            })
            .map(|(name, def)| format!("MODIFY `{name}` {}", def.trim_end_matches(',')))
            .collect();
        (!columns.is_empty())
            .then(|| format!("ALTER TABLE `{schema}`.`{table}` {}", columns.join(", ")))
    }

    /// Does the index that `stmt` creates exist (**F-28**)? A statement of any
    /// other kind is never "already there": applying it twice fails loudly,
    /// and skipping it wrongly would not.
    fn has_index_of(&self, stmt: &str) -> bool {
        index_target(stmt).is_some_and(|target| self.indexes.contains(&target))
    }
}

/// The `(name, definition)` of each column in a `create_table` statement, which
/// puts every column on its own line and starts no other line with a backquote.
fn created_columns(create: &str) -> Vec<(&str, &str)> {
    create
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix('`')?.split_once("` "))
        .collect()
}

/// The `(table, index)` of a `CREATE INDEX \`name\` ON \`schema\`.\`table\` …`
/// statement, or `None` for a statement of another shape.
fn index_target(stmt: &str) -> Option<(String, String)> {
    let rest = stmt.strip_prefix("CREATE INDEX `")?;
    let (index, rest) = rest.split_once("` ON `")?;
    let (_, rest) = rest.split_once("`.`")?;
    let (table, _) = rest.split_once('`')?;
    Some((table.to_string(), index.to_string()))
}

/// The column name in an `ALTER TABLE … ADD COLUMN \`name\` …` statement.
fn added_column_name(stmt: &str) -> Option<String> {
    let rest = stmt.split_once(" ADD COLUMN `")?.1;
    rest.split_once('`').map(|(name, _)| name.to_string())
}

/// `REPEATABLE READ` by name, not left to the server's default.
fn repeatable_read() -> mysql_async::TxOpts {
    let mut options = mysql_async::TxOpts::default();
    options.with_isolation_level(mysql_async::IsolationLevel::RepeatableRead);
    options
}

/// Lifts the time limit from a session (`M14.39`).
const NO_STATEMENT_LIMIT: &str = "SET SESSION max_statement_time = 0";

/// The session setting that ends a statement after `limit` (`M14.39`).
///
/// MariaDB takes seconds and applies it to statements of every kind, writes and
/// the waits inside them included.
fn statement_limit_sql(limit: Duration) -> Result<String, StoreError> {
    match u32::try_from(limit.as_millis()) {
        Ok(ms) if ms > 0 => Ok(format!(
            "SET SESSION max_statement_time = {}.{:03}",
            ms / 1000,
            ms % 1000
        )),
        _ => Err(StoreError::Other(
            "the statement timeout must be from 1 ms to 4294967295 ms".into(),
        )),
    }
}

const STATEMENT_TIMEOUT_MS: &str = "FHIR_MARIADB_STATEMENT_TIMEOUT_MS";

/// The limit from the value of [`STATEMENT_TIMEOUT_MS`], or the default when it is
/// unset or empty. An unusable value is an error (`O10.8a`).
fn statement_timeout(raw: Option<std::ffi::OsString>) -> Result<Duration, StoreError> {
    match raw.filter(|v| !v.is_empty()) {
        None => Ok(DEFAULT_STATEMENT_TIMEOUT),
        Some(raw) => parse_timeout_ms(raw.to_str()).ok_or_else(|| {
            StoreError::Other(format!(
                "{STATEMENT_TIMEOUT_MS} must be a whole number from 1"
            ))
        }),
    }
}

fn parse_timeout_ms(raw: Option<&str>) -> Option<Duration> {
    let ms: std::num::NonZeroU32 = raw?.parse().ok()?;
    Some(Duration::from_millis(u64::from(ms.get())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form in which the driver hands over a number or a time is read as
    /// the text JSON needs. A form left out was a panic once (F-20).
    #[test]
    fn each_driver_value_has_a_text_image() {
        use mysql_async::Value as V;
        for (ty, value, want) in [
            (ColTy::Bool, V::UInt(0), "false"),
            (ColTy::Bool, V::UInt(1), "true"),
            (ColTy::Numeric, V::UInt(u64::MAX), "18446744073709551615"),
            (ColTy::Numeric, V::Float(0.5), "0.5"),
            (ColTy::Numeric, V::Double(-0.25), "-0.25"),
            (
                ColTy::Timestamptz,
                V::Date(2026, 1, 2, 3, 4, 5, 60),
                "2026-01-02T03:04:05.000060",
            ),
            (
                ColTy::Text,
                V::Time(true, 1, 2, 3, 4, 5),
                "-26:03:04.000005",
            ),
        ] {
            let got = cell_text(&value, ty, "c").expect("rendered");
            assert_eq!(got.as_deref(), Some(want), "{value:?}");
        }
    }

    /// `O10.2`: a store in a log line must not carry the DSN's password.
    #[tokio::test]
    async fn debug_shows_the_schema_and_never_the_password() {
        let opts = Opts::from_url("mysql://svc:Zzyzx-secret@db.example:3306").expect("dsn");
        let store = MariaDbStore {
            pool: Pool::new(opts),
            map: Arc::new(RelMap::bundled("r5").expect("bundled r5")),
            keys: crate::chain::KeyRing::default(),
        };
        let shown = format!("{store:?} {store:#?}");
        assert!(shown.contains("r5"), "{shown}");
        for private in ["Zzyzx-secret", "svc", "db.example"] {
            assert!(!shown.contains(private), "{shown}");
        }
    }

    #[test]
    fn an_unusable_statement_timeout_is_refused() {
        assert_eq!(
            parse_timeout_ms(Some("200")),
            Some(Duration::from_millis(200))
        );
        for bad in [Some("30s"), Some("0"), Some("-1"), Some("4294967296"), None] {
            assert_eq!(parse_timeout_ms(bad), None, "{bad:?}");
        }
        let limit = |raw: Option<&str>| statement_timeout(raw.map(Into::into));
        assert_eq!(limit(None).expect("unset"), DEFAULT_STATEMENT_TIMEOUT);
        assert_eq!(limit(Some("")).expect("empty"), DEFAULT_STATEMENT_TIMEOUT);
        let e = limit(Some("30s")).expect_err("not a number").to_string();
        assert!(e.contains(STATEMENT_TIMEOUT_MS), "{e}");
        assert!(statement_limit_sql(Duration::ZERO).is_err());
        assert!(statement_limit_sql(Duration::from_micros(999)).is_err());
        assert!(statement_limit_sql(Duration::MAX).is_err());
        assert_eq!(
            statement_limit_sql(DEFAULT_STATEMENT_TIMEOUT).expect("default"),
            "SET SESSION max_statement_time = 30.000"
        );
    }

    /// The upgrade's plan rests on reading its own statements back, so every
    /// one the generator emits must parse (`M14.38`).
    #[test]
    fn every_generated_table_and_index_can_be_looked_up() {
        let map = RelMap::bundled("r5").expect("bundled r5");
        let mut names = HashSet::new();
        for rm in map.resources.values() {
            for t in &rm.tables {
                let sql = fhir_mariadb_map::ddl::create_table("r5", rm, t);
                let made = created_columns(&sql);
                let has = |name: &str| made.iter().any(|(n, _)| *n == name);
                assert!(t.cols.iter().all(|c| has(&c.name)), "{sql}");
                assert!(has("rid") || has("id"), "{sql}");
                assert!(made.iter().all(|(_, def)| !def.starts_with("(")), "{sql}");
            }
            for sql in fhir_mariadb_map::ddl::search_indexes("r5", rm) {
                let (table, index) = index_target(&sql).expect(&sql);
                assert!(rm.tables.iter().any(|t| t.name == table), "{sql}");
                assert!(names.insert((table, index)), "{sql}");
            }
        }
        assert_eq!(index_target("DROP TABLE `r5`.`patient`"), None);
    }

    #[test]
    fn a_left_over_column_is_matched_on_type_and_collation() {
        let live = |data_type: &str, collation: Option<&str>| LiveColumn {
            data_type: data_type.into(),
            collation: collation.map(String::from),
        };
        let exact = fhir_mariadb_map::ddl::col_sql(ColTy::TextC);
        let (_, bin) = exact.split_once(" COLLATE ").expect("a collation");
        assert!(live("text", Some(bin)).is(exact));
        assert!(!live("text", Some("utf8mb4_general_ci")).is(exact));
        assert!(live("longtext", Some(bin)).is(exact));
        assert!(!live("varchar", Some(bin)).is(exact));
        let number = fhir_mariadb_map::ddl::col_sql(ColTy::Numeric);
        assert!(!live("longtext", None).is(number));
        let boolean = fhir_mariadb_map::ddl::col_sql(ColTy::Bool);
        assert!(live("tinyint", None).is(boolean));
        assert!(!live("int", None).is(boolean));
    }

    /// F-197: versions of one resource never go back in time, whatever the
    /// clock does.
    #[test]
    fn a_version_is_never_older_than_the_one_before_it() {
        let (early, late) = ("2026-01-01 00:00:00.000001", "2026-01-01 00:00:00.000002");
        assert_eq!(not_before(late.into(), Some(early)), late);
        assert_eq!(not_before(early.into(), Some(late)), late);
        assert_eq!(not_before(early.into(), None), early);
    }

    #[test]
    fn only_a_server_that_is_away_is_worth_asking_again() {
        let refused = |code| {
            mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: String::new(),
                state: String::new(),
            })
        };
        let gone = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        for away in [
            refused(1040),
            refused(1053),
            mysql_async::Error::from(gone),
            mysql_async::DriverError::ConnectionClosed.into(),
        ] {
            assert!(matches!(db_err(away), StoreError::Pool(_)));
        }
        // A wrong password, an ended query, a missing table.
        for lasting in [1045, 1969, 3024, 1146] {
            assert!(matches!(db_err(refused(lasting)), StoreError::Db(_)));
        }
    }

    #[test]
    fn identifiers_are_quoted_and_escapes_are_doubled() {
        assert_eq!(quote_ident("r5"), "`r5`");
        assert_eq!(quote_ident("we`ird"), "`we``ird`");
    }

    #[test]
    fn surrogate_key_is_delimited_not_concatenated() {
        // Without a delimiter these two would hash identically, and the
        // collision would present as silent data loss.
        assert_ne!(surrogate_key(&["ab", "c"]), surrogate_key(&["a", "bc"]));
        // Same inputs, same key — it is a primary key, so it must be stable.
        assert_eq!(surrogate_key(&["a", "b"]), surrogate_key(&["a", "b"]));
        // An empty component is distinct from an absent one.
        assert_ne!(surrogate_key(&["a", ""]), surrogate_key(&["a"]));
    }

    #[tokio::test]
    async fn put_refuses_over_255_byte_ordinal_path_before_sql() {
        let mut map = RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|k, _| k == "QuestionnaireResponse");
        let pool = Pool::new(mysql_async::OptsBuilder::default());
        let store = MariaDbStore {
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

// ---------------------------------------------------------------- write & read

/// A write that is ready but for its version.
struct PreparedPut<'a> {
    rm: &'a fhir_mariadb_map::model::ResourceMap,
    rtype: String,
    id: String,
    out: fhir_mariadb_map::shred::ShredOut,
    canon: String,
    base: String,
    hist: String,
}

/// What a `put` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutKind {
    Created,
    Updated,
}

/// Outcome of a `put`.
#[derive(Debug, Clone)]
pub struct Put {
    pub id: String,
    pub version_id: i64,
    pub kind: PutKind,
}

/// The `ords` image: `{1,2}`, `{}`, `{-1,3}`.
///
/// The same text PostgreSQL wrote for its `smallint[]` column. The database
/// never orders, subscripts, or unnests this — it stores it and enforces
/// uniqueness — which is why a bounded `VARBINARY` is sufficient (M14.9).
pub(crate) fn fmt_ords(ords: &[i16]) -> String {
    let inner: Vec<String> = ords.iter().map(ToString::to_string).collect();
    format!("{{{}}}", inner.join(","))
}

pub(crate) fn parse_ords(s: &str) -> Result<Vec<i16>, StoreError> {
    let t = s.trim_start_matches('{').trim_end_matches('}');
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

/// `YYYY-MM-DD HH:MM:SS.ffffff`, UTC — MySQL's `DATETIME(6)` literal form.
///
/// Rendered here rather than by the server: `NOW()` follows the session time
/// zone, so a verifier connecting from elsewhere would recompute different bytes
/// and report every history row as broken.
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

fn sqlval(v: &fhir_mariadb_map::shred::SqlVal) -> mysql_async::Value {
    use fhir_mariadb_map::shred::SqlVal as S;
    use mysql_async::Value as V;
    match v {
        S::Bool(b) => V::Int(i64::from(*b)),
        S::Int(i) => V::Int(*i),
        // Numeric, date, timestamp, and JSON all cross as text: the columns are
        // TEXT (M14.14) and the lexical form is what M3.6 requires to survive.
        // MariaDB `DATETIME(6)` rejects trailing `Z` and `±HH:MM` offsets;
        // normalize to UTC `YYYY-MM-DD HH:MM:SS.ffffff`.
        S::Ts(s) => V::Bytes(
            fhir_store::search::normalize_fhir_ts(s, fhir_store::search::UtcFormat::Space)
                .unwrap_or_else(|| s.clone())
                .into(),
        ),
        S::Num(s) | S::Text(s) | S::Date(s) | S::Jsonb(s) => V::Bytes(s.clone().into()),
        // U4a: the checksum adjunct is already bytes. It shares the driver's
        // Bytes representation with text above, but reaches a BINARY(32)
        // column rather than a TEXT one, so no charset conversion applies.
        S::Bytes(b) => V::Bytes(b.clone()),
    }
}

fn opt_text(s: Option<&str>) -> mysql_async::Value {
    s.map_or(mysql_async::Value::NULL, |x| {
        mysql_async::Value::Bytes(x.to_string().into())
    })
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
            .any(|alternative| fhir_mariadb_map::fold::fold(alternative).is_empty())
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
    query: crate::mariadb_search::CompiledQuery,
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
        let query = crate::mariadb_search::build_search_sql(map, rm, criteria, 2, 0, &[], None)?;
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

const ID_BUSY: &str = "timed out waiting for another write of the same resource (H5.4b)";

/// A connection holding named locks. The pool resets it on return, so work
/// abandoned part-way gives the lock up too (`M14.24`).
struct NamedLock {
    conn: Conn,
    names: Vec<String>,
}

impl NamedLock {
    /// Lock what `parts` name on `conn`, or fail with `busy` when another
    /// session still holds it after [`LOCK_WAIT_SECS`].
    async fn acquire(conn: Conn, parts: &[&str], busy: &str) -> Result<Self, TxError> {
        let names = Vec::new();
        Self { conn, names }.and(parts, busy).await
    }

    /// Lock what `parts` name as well. Whoever takes two takes the criteria's
    /// first, so that no two sessions wait for each other.
    async fn and(mut self, parts: &[&str], busy: &str) -> Result<Self, TxError> {
        // Lock names are global to the server and at most 64 characters.
        let digest = hex_encode(&surrogate_key(parts));
        let name: String = "fhir:".chars().chain(digest.chars()).take(61).collect();
        self.conn.reset_connection(true);
        let got: Option<Option<i64>> = self
            .conn
            .exec_first("SELECT GET_LOCK(?, ?)", (&name, LOCK_WAIT_SECS))
            .await
            .map_err(tx_db_err)?;
        match got.flatten() {
            Some(1) => {
                self.names.push(name);
                Ok(self)
            }
            Some(0) => Err(TxError::Fatal(StoreError::Db(busy.into()))),
            _ => Err(TxError::Fatal(StoreError::Db(
                "the server could not take a named lock (M14.24)".into(),
            ))),
        }
    }

    /// Give the locks up. The driver first rolls back a transaction that was
    /// dropped without a commit, so nothing is written after this.
    async fn release(mut self) {
        for name in &self.names {
            let released = self.conn.exec_drop("DO RELEASE_LOCK(?)", (name,)).await;
            if let Err(e) = released {
                // The work is already decided, and the lock ends with the session.
                tracing::warn!(error = %e, "could not release a named lock");
            }
        }
    }
}

/// The newest history row of `id`, read once the id is locked.
async fn chain_tip(
    tx: &mut mysql_async::Transaction<'_>,
    s: &str,
    hist: &str,
    id: &str,
) -> Result<Option<ChainTip>, TxError> {
    tx.exec_first(
        format!(
            "SELECT `version_id`, DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'), \
                    `row_hash`, `row_hash_sha3` FROM {s}.{hist} \
             WHERE `id` = ? ORDER BY `version_id` DESC LIMIT 1"
        ),
        (id,),
    )
    .await
    .map_err(tx_db_err)
}

/// The version after `tip`. Call it with the id locked: the time is taken here,
/// so a writer that waited does not stamp the moment it started waiting.
fn next_version(tip: Option<ChainTip>) -> Result<NextVersion, StoreError> {
    let now = utc_micros(std::time::SystemTime::now());
    Ok(match tip {
        Some((version_id, last_updated, prev_256, prev_3)) => NextVersion {
            version_id: version_id
                .checked_add(1)
                .ok_or_else(|| StoreError::Unsupported("version_id overflow".into()))?,
            last_updated: not_before(now, Some(&last_updated)),
            prev_256,
            prev_3,
        },
        None => NextVersion {
            version_id: 1,
            last_updated: now,
            prev_256: None,
            prev_3: None,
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

impl MariaDbStore {
    /// Serialise writes to one resource id, whether or not it has a current row
    /// (`H5.4b`, `M14.24`).
    ///
    /// A row lock cannot do this alone: for an id with no row, InnoDB grants the
    /// same gap lock to two transactions at once.
    async fn lock_id(
        &self,
        rtype: &str,
        id: &str,
        criteria: Option<&Criteria>,
    ) -> Result<NamedLock, TxError> {
        let conn = self.pool.get_conn().await.map_err(tx_db_err)?;
        let parts = [self.map.schema.as_str(), rtype, id];
        let Some(criteria) = criteria else {
            return NamedLock::acquire(conn, &parts, ID_BUSY).await;
        };
        NamedLock::acquire(
            conn,
            &[&criteria.lock],
            "timed out waiting for a conditional write with the same criteria (H5.4b)",
        )
        .await?
        .and(&parts, ID_BUSY)
        .await
    }

    /// Run the search of a conditional write in its transaction. It comes first,
    /// so the snapshot is taken with the locks already held.
    async fn settle(
        tx: &mut mysql_async::Transaction<'_>,
        criteria: Option<&Criteria>,
    ) -> Result<(), TxError> {
        let Some(criteria) = criteria else {
            return Ok(());
        };
        let binds = criteria.query.binds.iter();
        let binds = binds
            .map(|b| mysql_async::Value::Bytes(b.clone().into()))
            .collect();
        let found: Vec<String> = tx
            .exec(&criteria.query.sql, mysql_async::Params::Positional(binds))
            .await
            .map_err(tx_db_err)?;
        Ok(criteria.settle(found)?)
    }

    /// Store a resource, appending a history row with its hash chain.
    ///
    /// One transaction covers the whole operation. A rewrite deletes the base
    /// row and lets `ON DELETE CASCADE` clear the children; history has no
    /// foreign key to the base table, precisely so a deletion cannot erase its
    /// own evidence.
    pub async fn put(
        &self,
        resource: &serde_json::Value,
        audit: &crate::Audit,
    ) -> Result<Put, StoreError> {
        Ok(self.put_if(resource, None, None, audit).await?.0)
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
        let put = self.put_if(resource, expected_version, None, audit);
        put.await.map(outcome)
    }

    /// [`Self::put`] under a version precondition and search criteria, with the
    /// version's time.
    async fn put_if(
        &self,
        resource: &serde_json::Value,
        expected: Option<i64>,
        criteria: Option<&Criteria>,
        audit: &crate::Audit,
    ) -> Result<(Put, String), StoreError> {
        let write = self.prepare_put(resource)?;
        retry_deadlock(|| async {
            let mut held = self.lock_id(&write.rtype, &write.id, criteria).await?;
            let done: Result<(Put, String), TxError> = async {
                let mut tx = held
                    .conn
                    .start_transaction(repeatable_read())
                    .await
                    .map_err(tx_db_err)?;
                Self::settle(&mut tx, criteria).await?;
                let out = self.put_in(&mut tx, &write, expected, audit).await?;
                tx.commit().await.map_err(tx_db_err)?;
                Ok(out)
            }
            .await;
            held.release().await;
            done
        })
        .await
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
        // `?` rather than flattening to `Other`: `StoreError::Shred` exists so a
        // caller can tell a rejected *resource* from a failed *store*. Rendering
        // it as a string erases that, and every bad submission then looks like an
        // internal fault — a 500 where the truth is a 400 (audit F-23).
        let out = fhir_mariadb_map::shred::shred_in_map(&self.map, rm, resource)?;
        let id = out
            .id
            .clone()
            .ok_or_else(|| StoreError::Other("resource has no id".into()))?;

        // The bytes the chain commits to, computed here rather than by the
        // database (M14.19/M14.20): no two engines render JSON alike, so a chain
        // written by one could never be verified by another.
        let canon = fhir_mariadb_map::canon::canonicalize(resource);
        let base = quote_ident(&rm.base_table().name);
        let hist = quote_ident(
            &rm.find_table(fhir_mariadb_map::model::TableKind::History)
                .map(|(_, t)| t.name.clone())
                .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?,
        );
        Ok(PreparedPut {
            rm,
            rtype,
            id,
            out,
            canon,
            base,
            hist,
        })
    }

    /// One write inside the caller's transaction, with its id locked.
    async fn put_in(
        &self,
        tx: &mut mysql_async::Transaction<'_>,
        write: &PreparedPut<'_>,
        expected: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<(Put, String), TxError> {
        use mysql_async::Value as V;
        let PreparedPut {
            rm,
            id,
            out,
            canon,
            base,
            hist,
            ..
        } = write;
        let s = quote_ident(&self.map.schema);

        // H5.4: serialise writers for this resource id before reading the chain
        // tip.
        //
        // Under REPEATABLE READ the tip read below is a *consistent* read: it
        // takes no lock, so N concurrent writers all see the same tip, all
        // compute the same next version, and all try to insert it. Correctness
        // survives — the history primary key rejects the duplicates — but only
        // one writer makes progress and the other N-1 get a raw
        // `Duplicate entry … for key 'patient_history.PRIMARY'`, which a caller
        // cannot tell from a genuine conflict or a bug. Measured before this
        // lock existed: **1 of 8 concurrent writers succeeded** (audit F-24).
        //
        // `FOR UPDATE` on the base row makes them queue instead, which is what
        // the PostgreSQL store does and what H5.4 requires. The named lock taken
        // above covers an id with no base row (H5.4b); this one also excludes
        // the re-shred, which takes only the row.
        let live: Option<i64> = tx
            .exec_first(
                format!("SELECT `version_id` FROM {s}.{base} WHERE `id` = ? FOR UPDATE"),
                (id,),
            )
            .await
            .map_err(tx_db_err)?;

        let NextVersion {
            version_id,
            last_updated: ts,
            prev_256,
            prev_3,
        } = next_version(chain_tip(tx, &s, hist, id).await?)?;

        check_expected(live, version_id - 1, expected)?;

        let existed = live.is_some();
        if existed {
            tx.exec_drop(format!("DELETE FROM {s}.{base} WHERE `id` = ?"), (id,))
                .await
                .map_err(tx_db_err)?;
        }

        write_shredded(tx, &s, base, rm, id, version_id, &ts, out).await?;
        // 'C' and 'U' are distinct in the op column, and the op is part of the
        // hashed preimage, so it cannot be corrected later.
        let op = if existed { "U" } else { "C" };
        let pre = crate::chain::preimage(id, version_id, &ts, op, Some(canon), audit.into());
        let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
        let row_mac = self
            .keys
            .signing()
            .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

        tx.exec_drop(
            format!(
                "INSERT INTO {s}.{hist} \
               (`id`, `version_id`, `last_updated`, `op`, `resource`, `actor`, \
                `actor_source`, `client`, `request_id`, `reason`, `prev_hash`, \
                `row_hash`, `prev_hash_sha3`, `row_hash_sha3`, `row_mac`) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
            ),
            // Positional rather than a tuple: `Params: From<(..)>` stops at
            // twelve elements and this row has fifteen.
            mysql_async::Params::Positional(vec![
                V::Bytes(id.clone().into()),
                V::Int(version_id),
                V::Bytes(ts.clone().into()),
                V::Bytes(op.into()),
                // The canonical bytes are stored, so what is read back is
                // exactly what was signed.
                V::Bytes(canon.clone().into()),
                V::Bytes(audit.actor.clone().into()),
                opt_text(audit.actor_source.as_deref()),
                opt_text(audit.client.as_deref()),
                opt_text(audit.request_id.as_deref()),
                opt_text(audit.reason.as_deref()),
                prev_256.clone().map_or(V::NULL, V::Bytes),
                V::Bytes(row_hash.clone()),
                prev_3.clone().map_or(V::NULL, V::Bytes),
                V::Bytes(row_sha3.clone()),
                row_mac.map_or(V::NULL, |m| V::Bytes(m.into())),
            ]),
        )
        .await
        .map_err(tx_db_err)?;

        let put = Put {
            id: id.clone(),
            version_id,
            kind: if existed {
                PutKind::Updated
            } else {
                PutKind::Created
            },
        };
        Ok((put, ts))
    }
}

impl MariaDbStore {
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
            let rm = self
                .map
                .resources
                .get(rtype)
                .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
            let (_, ids) = wanted
                .entry(rtype.as_str())
                .or_insert_with(|| (rm, std::collections::BTreeSet::new()));
            ids.insert(id.as_str());
        }
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        // R4.5: one snapshot for the whole read.
        //
        // A read touches the base table and every child table as separate
        // statements. Outside a transaction each gets its own snapshot, so a
        // writer committing between them yields a resource that never existed.
        // REPEATABLE READ is the server default, but that is a property of a
        // *transaction*, and this code had none — a reader observed `name` from
        // one version beside `telecom` from the next (audit F-21).
        //
        // Read-only, so it is rolled back rather than committed. The level is
        // named: under a SERIALIZABLE server default these reads would lock.
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(db_err)?;
        let mut found = HashMap::new();
        for (rtype, (rm, ids)) in wanted {
            let ids: Vec<&str> = ids.into_iter().collect();
            let mut of_type = HashMap::new();
            for some in ids.chunks(READ_AT_ONCE) {
                of_type.extend(read_in(&mut tx, &s, rm, some, None).await?);
            }
            found.insert(rtype, of_type);
        }
        tx.rollback().await.map_err(db_err)?;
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
        use fhir_mariadb_map::model::TargetKind;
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
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let mut out = std::collections::BTreeSet::new();
        for (table, c_type, c_id, types, filters) in references {
            let key = if table == 0 { "id" } else { "rid" };
            let table = quote_ident(&rm.tables[fhir_mariadb_map::model::index(table)].name);
            let filter_clause: String = filters
                .iter()
                .map(|f| {
                    let fc = quote_ident(&f.col);
                    format!(" AND ({fc} = ? AND CAST({fc} AS BINARY) = CAST(? AS BINARY))")
                })
                .collect();
            for some in ids.chunks(READ_AT_ONCE) {
                let mut params: Vec<String> = some.to_vec();
                for f in filters {
                    params.push(f.value.clone());
                    params.push(f.value.clone());
                }
                let rows: Vec<(String, String)> = conn
                    .exec(
                        format!(
                            "SELECT DISTINCT `{c_type}`, `{c_id}` FROM {s}.{table} \
                             WHERE `{key}` IN ({}) \
                               AND `{c_type}` IS NOT NULL AND `{c_id}` IS NOT NULL{filter_clause}",
                            vec!["?"; some.len()].join(",")
                        ),
                        params,
                    )
                    .await
                    .map_err(db_err)?;
                out.extend(
                    rows.into_iter()
                        .filter(|(rt, _)| types.is_empty() || types.contains(rt)),
                );
            }
        }
        Ok(out.into_iter().collect())
    }
}

/// How many resources one statement reads at most (`P6.7`).
const READ_AT_ONCE: usize = 900;

/// The ordinal image in column `idx`. A NULL, missing or malformed one is
/// corrupt stored data (RCA-IN-6) and fails the read, never an empty list.
fn ords_col(row: &mysql_async::Row, idx: usize) -> Result<Vec<i16>, StoreError> {
    let image: String = row
        .get_opt(idx)
        .ok_or_else(|| StoreError::Other(format!("ords column {idx} is missing")))?
        .map_err(|e| StoreError::Other(format!("ords column {idx}: {e}")))?;
    parse_ords(&image)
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
    b: Option<i64>,
) -> Result<fhir_mariadb_map::value::LeafVal, StoreError> {
    use fhir_mariadb_map::value::LeafVal;
    let missing = |col: &str| StoreError::Other(format!("leaf kind {kind:?} without {col}"));
    Ok(match kind {
        "s" => LeafVal::Str(text.ok_or_else(|| missing("v_text"))?),
        "n" => LeafVal::Num(num.ok_or_else(|| missing("v_num"))?),
        "b" => LeafVal::Bool(match b.ok_or_else(|| missing("v_bool"))? {
            0 => false,
            1 => true,
            other => return Err(StoreError::Other(format!("bad v_bool {other}"))),
        }),
        "z" => LeafVal::Null,
        other => return Err(StoreError::Other(format!("unknown leaf kind {other:?}"))),
    })
}

/// Column `idx` decoded as `T`. A missing column or one that does not decode
/// is corrupt stored data (RCA-IN-6) and fails the read, never a default. Ask
/// for `Option<_>` only where the schema permits NULL: a NULL in a NOT NULL
/// column then fails to decode instead of becoming an empty value.
fn col<T: mysql_async::prelude::FromValue>(
    row: &mysql_async::Row,
    idx: usize,
    name: &str,
) -> Result<T, StoreError> {
    row.get_opt(idx)
        .ok_or_else(|| StoreError::Other(format!("column {name} ({idx}) is missing")))?
        .map_err(|e| StoreError::Other(format!("column {name} ({idx}): {e}")))
}

/// A `COUNT(*)` / `EXISTS` scalar. The query always yields a row, so `None`
/// means the engine returned nothing at all, which is not zero (RCA-IN-6).
fn count_of(n: Option<i64>, what: &str) -> Result<i64, StoreError> {
    n.ok_or_else(|| StoreError::Other(format!("{what}: no row returned")))
}

/// [`count_of`] as a `usize`; a negative count is corrupt, not zero.
fn count_usize(n: Option<i64>, what: &str) -> Result<usize, StoreError> {
    let n = count_of(n, what)?;
    usize::try_from(n).map_err(|_| StoreError::Other(format!("{what}: negative count {n}")))
}

/// What a resource is when its newest version came from `op`. An erasure
/// (`X`, `M3.18a`) leaves nothing to read, just as a delete does.
fn status_after(op: char, version: i64) -> Result<crate::ResourceStatus, StoreError> {
    match op {
        'C' | 'U' => Ok(crate::ResourceStatus::Active(version)),
        'D' | 'X' => Ok(crate::ResourceStatus::Deleted(version)),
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

/// One row of the access log, on the caller's connection or transaction. `s` is
/// the quoted schema name.
async fn insert_access<C: Queryable>(
    conn: &mut C,
    s: &str,
    rec: &crate::AccessRecord,
) -> Result<(), StoreError> {
    use mysql_async::Value as V;
    let ts = utc_micros(std::time::SystemTime::now());
    conn.exec_drop(
        format!(
            "INSERT INTO {s}.`fhir_mariadb_access_log` \
               (`ts`, `request_id`, `actor`, `actor_source`, `client`, `interaction`, \
                `rtype`, `id`, `version_id`, `outcome`, `result_count`, `reason`) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?)"
        ),
        mysql_async::Params::Positional(vec![
            V::Bytes(ts.into()),
            opt_text(rec.audit.request_id.as_deref()),
            V::Bytes(rec.audit.actor.clone().into()),
            opt_text(rec.audit.actor_source.as_deref()),
            opt_text(rec.audit.client.as_deref()),
            V::Bytes(rec.interaction.clone().into()),
            opt_text(rec.rtype.as_deref()),
            opt_text(rec.id.as_deref()),
            rec.version_id.map_or(V::NULL, V::Int),
            V::Bytes(rec.outcome.clone().into()),
            rec.result_count.map_or(V::NULL, V::Int),
            opt_text(rec.audit.reason.as_deref()),
        ]),
    )
    .await
    .map_err(db_err)
}

/// One multi-row `INSERT`, chunked under MySQL's 65,535-placeholder limit.
async fn insert_rows(
    tx: &mut mysql_async::Transaction<'_>,
    schema: &str,
    table: &str,
    cols: &[String],
    rows: &[Vec<mysql_async::Value>],
) -> Result<(), TxError> {
    if rows.is_empty() {
        return Ok(());
    }
    let per_row = cols.len().max(1);
    let chunk = (60_000 / per_row).max(1);
    let collist = cols.join(", ");
    for group in rows.chunks(chunk) {
        let marks = std::iter::repeat_n(
            format!("({})", vec!["?"; cols.len()].join(", ")),
            group.len(),
        )
        .collect::<Vec<_>>()
        .join(", ");
        let flat: Vec<mysql_async::Value> = group.iter().flatten().cloned().collect();
        tx.exec_drop(
            format!("INSERT INTO {schema}.{table} ({collist}) VALUES {marks}"),
            mysql_async::Params::Positional(flat),
        )
        .await
        .map_err(|e| {
            let store_err = StoreError::Other(format!("inserting into {table}: {e}"));
            if is_deadlock(&e) {
                TxError::Deadlock(store_err)
            } else {
                TxError::Fatal(store_err)
            }
        })?;
    }
    Ok(())
}

// -------------------------------------------------------- history and versions

impl MariaDbStore {
    /// `(schema, history table)` for a resource type, both already quoted.
    fn hist_target(&self, rtype: &str) -> Result<(String, String), StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let hist = rm
            .find_table(fhir_mariadb_map::model::TableKind::History)
            .map(|(_, t)| quote_ident(&t.name))
            .ok_or_else(|| StoreError::Other(format!("{rtype} has no history table")))?;
        Ok((quote_ident(&self.map.schema), hist))
    }

    /// Every stored version of a resource, newest first.
    ///
    /// A deletion appears with `op == 'D'` and no resource, which is how a
    /// reader tells "deleted" from "never existed": the base row is gone in both
    /// cases, so history is the only witness.
    pub async fn history(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<crate::HistEntry>, StoreError> {
        let (s, hist) = self.hist_target(rtype)?;
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let rows: Vec<mysql_async::Row> = conn
            .exec(
                format!(
                    "SELECT `version_id`, DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'), `op`, `resource` FROM {s}.{hist} \
                     WHERE `id` = ? ORDER BY `version_id` DESC"
                ),
                (id,),
            )
            .await
            .map_err(db_err)?;
        rows.iter().map(|r| hist_entry(r, "history")).collect()
    }

    /// One specific version, as it was stored.
    ///
    /// Returns a `HistEntry`, not a bare resource: a deleted version has no
    /// content, and a caller must be able to tell "version 3 was a deletion"
    /// (410) from "version 3 does not exist" (404).
    pub async fn vread(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<crate::HistEntry>, StoreError> {
        let (s, hist) = self.hist_target(rtype)?;
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let row: Option<mysql_async::Row> = conn
            .exec_first(
                format!(
                    "SELECT `version_id`, DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'), `op`, `resource` FROM {s}.{hist} \
                     WHERE `id` = ? AND `version_id` = ?"
                ),
                (id, version_id),
            )
            .await
            .map_err(db_err)?;
        row.as_ref().map(|r| hist_entry(r, "version")).transpose()
    }

    /// Delete a resource, leaving a tombstone in history.
    ///
    /// Returns the tombstone's version, or `None` if there was nothing to
    /// delete. The base row goes, cascading to its children; history does not,
    /// because it has no foreign key to the base table — a deletion that erased
    /// its own evidence would defeat the audit trail.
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
        // Refuse an unknown type before taking a lock.
        self.hist_target(rtype)?;
        retry_deadlock(|| async {
            let mut held = self.lock_id(rtype, id, criteria).await?;
            let done: Result<Option<i64>, TxError> = async {
                let mut tx = held
                    .conn
                    .start_transaction(repeatable_read())
                    .await
                    .map_err(tx_db_err)?;
                Self::settle(&mut tx, criteria).await?;
                let out = self.delete_in(&mut tx, rtype, id, expected, audit).await?;
                tx.commit().await.map_err(tx_db_err)?;
                Ok(out)
            }
            .await;
            held.release().await;
            done
        })
        .await
    }

    /// One delete inside the caller's transaction, with its id locked.
    async fn delete_in(
        &self,
        tx: &mut mysql_async::Transaction<'_>,
        rtype: &str,
        id: &str,
        expected: Option<i64>,
        audit: &crate::Audit,
    ) -> Result<Option<i64>, TxError> {
        use mysql_async::Value as V;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = quote_ident(&rm.base_table().name);
        let (s, hist) = self.hist_target(rtype)?;

        let live: Option<i64> = tx
            .exec_first(
                format!("SELECT `version_id` FROM {s}.{base} WHERE `id` = ? FOR UPDATE"),
                (id,),
            )
            .await
            .map_err(tx_db_err)?;
        if live.is_none() && expected.is_none_or(|v| v == 0) {
            return Ok(None);
        }

        let NextVersion {
            version_id,
            last_updated: ts,
            prev_256,
            prev_3,
        } = next_version(chain_tip(tx, &s, &hist, id).await?)?;
        check_expected(live, version_id - 1, expected)?;

        tx.exec_drop(format!("DELETE FROM {s}.{base} WHERE `id` = ?"), (id,))
            .await
            .map_err(tx_db_err)?;

        // No resource in the preimage: there is no content to commit to, but a
        // tombstone still extends the chain.
        let pre = crate::chain::preimage(id, version_id, &ts, "D", None, audit.into());
        let (row_hash, row_sha3) = crate::chain::link(prev_256.as_deref(), prev_3.as_deref(), &pre);
        let row_mac = self
            .keys
            .signing()
            .map(|k| crate::chain::mac(k, prev_256.as_deref(), &pre));

        tx.exec_drop(
            format!(
                "INSERT INTO {s}.{hist} \
               (`id`, `version_id`, `last_updated`, `op`, `resource`, `actor`, \
                `actor_source`, `client`, `request_id`, `reason`, `prev_hash`, \
                `row_hash`, `prev_hash_sha3`, `row_hash_sha3`, `row_mac`) \
             VALUES (?,?,?,'D',NULL,?,?,?,?,?,?,?,?,?,?)"
            ),
            mysql_async::Params::Positional(vec![
                V::Bytes(id.to_string().into()),
                V::Int(version_id),
                V::Bytes(ts.clone().into()),
                V::Bytes(audit.actor.clone().into()),
                opt_text(audit.actor_source.as_deref()),
                opt_text(audit.client.as_deref()),
                opt_text(audit.request_id.as_deref()),
                opt_text(audit.reason.as_deref()),
                prev_256.map_or(V::NULL, V::Bytes),
                V::Bytes(row_hash),
                prev_3.map_or(V::NULL, V::Bytes),
                V::Bytes(row_sha3),
                row_mac.map_or(V::NULL, |m| V::Bytes(m.into())),
            ]),
        )
        .await
        .map_err(tx_db_err)?;

        Ok(Some(version_id))
    }

    /// Recompute every history chain and report what does not match.
    ///
    /// An empty result is the claim "nothing in history has been altered since
    /// it was written". Rows predating the chain columns have no stored hash and
    /// are skipped rather than reported: calling them breaks would train an
    /// operator to ignore the report.
    pub async fn verify_audit(&self) -> Result<Vec<crate::ChainBreak>, StoreError> {
        let mut conn = self.maintenance_conn().await?;
        Ok(verify_audit_in(&mut conn, &self.map, &self.keys, None)
            .await?
            .breaks)
    }

    /// Single cryptographic summary of every resource chain tip (`M3.16c`).
    ///
    /// Commits nothing — reads inside a consistent `REPEATABLE READ` snapshot
    /// and hashes `(resource type, id, latest version, row_hash,
    /// row_hash_sha3)` sorted by resource type then `id`, formatted as
    /// `<chains>:<sha256-hex>`, or signed via [`crate::chain::mac`] when a
    /// signing key is configured.
    ///
    /// # Errors
    /// On a database failure or count overflow.
    pub async fn chain_witness(&self) -> Result<String, StoreError> {
        use fhir_mariadb_map::model::TableKind;
        use mysql_async::prelude::Queryable;
        use sha2::{Digest as _, Sha256};

        let s = quote_ident(&self.map.schema);
        let mut conn = self.maintenance_conn().await?;
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(db_err)?;

        let mut acc = Sha256::new();
        let mut chains = 0u64;
        for rm in self.map.resources.values() {
            let Some((_, hist)) = rm.find_table(TableKind::History) else {
                continue;
            };
            let table = quote_ident(&hist.name);
            let rows: Vec<mysql_async::Row> = tx
                .query(format!(
                    "SELECT h.`id`, h.`version_id`, h.`row_hash`, h.`row_hash_sha3` \
                     FROM {s}.{table} h \
                     WHERE h.`version_id` = ( \
                         SELECT MAX(h2.`version_id`) FROM {s}.{table} h2 WHERE h2.`id` = h.`id` \
                     ) \
                     ORDER BY h.`id` ASC"
                ))
                .await
                .map_err(db_err)?;
            for r in rows {
                let id: String = col(&r, 0, "id")?;
                let version: i64 = col(&r, 1, "version_id")?;
                let h256: Option<Vec<u8>> = col(&r, 2, "row_hash")?;
                let h3: Option<Vec<u8>> = col(&r, 3, "row_hash_sha3")?;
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
        tx.rollback().await.map_err(db_err)?;

        let digest = acc.finalize();
        let body = format!("{chains}:{}", hex_encode(&digest));
        Ok(match self.keys.signing() {
            Some(k) => crate::chain::mac(k, None, body.as_bytes()),
            None => body,
        })
    }

    /// Counter-sign every history row under the current signing key (`M3.16d`),
    /// returning how many rows were signed.
    ///
    /// Verification and counter-signing share one `REPEATABLE READ`
    /// transaction, and what is signed is the rows verification read: a row
    /// written meanwhile is neither checked nor signed. If any chain fails
    /// verification under this keyring, or `policy` does not cover the rows no
    /// held key vouches for, nothing is counter-signed, so unverified history
    /// never gets the new key's authority. Counter-signatures are written to
    /// `fhir_mariadb_countersign` without touching historical `row_mac` tags.
    ///
    /// Signing a history that was never keyed needs
    /// [`ResignPolicy::AcceptUnsigned`](crate::chain::ResignPolicy) with the
    /// exact counts, which a refusal reports.
    ///
    /// # Errors
    /// If no signing key is configured, if verification reports any break, if
    /// `policy` refuses the counts, or on a database error.
    pub async fn resign_history(
        &self,
        audit: &crate::Audit,
        reason: &str,
        policy: crate::chain::ResignPolicy,
    ) -> Result<u64, StoreError> {
        use mysql_async::Value as V;

        let Some(signing_key) = self.keys.signing().cloned() else {
            return Err(StoreError::Other("re-signing needs a signing key".into()));
        };

        let s = quote_ident(&self.map.schema);
        let mut conn = self.maintenance_conn().await?;
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(db_err)?;

        let Verified {
            breaks,
            counts,
            tags,
        } = verify_audit_in(&mut tx, &self.map, &self.keys, Some(&signing_key)).await?;
        if let Some(first) = breaks.first() {
            let refusal = StoreError::Other(format!(
                "refusing to re-sign: {} chain break(s) found, first {}/{} version {} [{}]: {}. \
                 Re-signing unverified history would give forged rows the new key's authority.",
                breaks.len(),
                first.rtype,
                first.id,
                first.version_id,
                first.algorithm,
                first.detail
            ));
            tx.rollback().await.map_err(db_err)?;
            return Err(refusal);
        }
        if let Err(refused) = policy.permit(&counts) {
            tx.rollback().await.map_err(db_err)?;
            return Err(StoreError::Other(refused.to_string()));
        }

        let mut total = 0u64;
        for tag in tags {
            tx.exec_drop(
                format!(
                    "INSERT INTO {s}.`fhir_mariadb_countersign` \
                       (`rtype`, `id`, `version_id`, `row_mac`, `actor`, `reason`) \
                     VALUES (?, ?, ?, ?, ?, ?) \
                     ON DUPLICATE KEY UPDATE `rtype` = `rtype`"
                ),
                mysql_async::Params::Positional(vec![
                    V::Bytes(tag.rtype.into()),
                    V::Bytes(tag.id.into()),
                    V::Int(tag.version_id),
                    V::Bytes(tag.mac.into()),
                    V::Bytes(audit.actor.clone().into()),
                    V::Bytes(reason.as_bytes().to_vec()),
                ]),
            )
            .await
            .map_err(db_err)?;
            total = total
                .checked_add(1)
                .ok_or_else(|| StoreError::Other("countersign row count overflow".into()))?;
        }
        tx.commit().await.map_err(db_err)?;
        // The checkpoint takes a connection of its own.
        drop(conn);

        tracing::warn!(
            key_id = signing_key.id(),
            actor = %audit.actor,
            %reason,
            rows = total,
            unsigned = counts.absent,
            unverifiable = counts.unverifiable,
            "counter-signed history under a new key"
        );
        self.emit_checkpoint("after-resign").await;
        Ok(total)
    }

    /// Log the witness over the chain heads without verifying history, and say
    /// that it was not verified (`M3.16c`). For the start of a server, which a full
    /// check of a large database would hold up.
    ///
    /// Never fatal, like [`Self::emit_checkpoint`].
    pub async fn emit_witness(&self, reason: &str) {
        self.log_witness(
            reason,
            "chain checkpoint: witness only, history not verified",
        )
        .await;
    }

    async fn log_witness(&self, reason: &str, message: &str) {
        match self.chain_witness().await {
            Ok(witness) => tracing::info!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                fhir_version = %self.map.fhir_version,
                keyed = self.keys.signing().is_some(),
                %reason,
                %witness,
                "{message}"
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

    /// Compute a checkpoint and log it on the `audit_checkpoint` target
    /// (`M3.16c`).
    ///
    /// Never fatal: a checkpoint that cannot be taken must not stop the server
    /// serving, but must be loud enough to notice.
    pub async fn emit_checkpoint(&self, reason: &str) {
        match self.verify_audit().await {
            Ok(breaks) if breaks.is_empty() => {
                self.log_witness(reason, "chain checkpoint: verified").await;
            }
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

/// What walking every history chain found.
struct Verified {
    breaks: Vec<crate::ChainBreak>,
    counts: crate::chain::MacCounts,
    /// The new tag for each row read, when a signing key was given.
    tags: Vec<CounterTag>,
}

struct CounterTag {
    rtype: String,
    id: String,
    version_id: i64,
    mac: String,
}

/// Verify every history chain. With `sign`, also compute the tag that key gives
/// each row, so that what is signed is exactly what was verified (`M3.16d`).
async fn verify_audit_in<Q: mysql_async::prelude::Queryable + Send>(
    conn: &mut Q,
    map: &fhir_mariadb_map::model::RelMap,
    keys: &crate::chain::KeyRing,
    sign: Option<&crate::chain::ChainKey>,
) -> Result<Verified, StoreError> {
    use fhir_mariadb_map::model::TableKind;
    let s = quote_ident(&map.schema);
    let mut breaks = Vec::new();
    let mut counts = crate::chain::MacCounts::default();
    let mut tags = Vec::new();

    // Counter-signatures up front: one small table for the whole schema, and
    // querying it per history row would make a linear walk quadratic.
    let mut countersigns: std::collections::HashMap<(String, String, i64), String> =
        std::collections::HashMap::new();
    let cs: Vec<mysql_async::Row> = conn
        .query(format!(
            "SELECT `rtype`, `id`, `version_id`, `row_mac` FROM {s}.`fhir_mariadb_countersign` ORDER BY `seq` ASC"
        ))
        .await
        .map_err(db_err)?;
    for r in cs {
        countersigns.insert(
            (
                col(&r, 0, "rtype")?,
                col(&r, 1, "id")?,
                col(&r, 2, "version_id")?,
            ),
            col(&r, 3, "row_mac")?,
        );
    }

    for rm in map.resources.values() {
        let Some((_, hist)) = rm.find_table(TableKind::History) else {
            continue;
        };
        let table = quote_ident(&hist.name);
        let rows: Vec<mysql_async::Row> = conn
            .query(format!(
                "SELECT `id`,`version_id`,DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'),`op`,`resource`,`actor`,\
                        `prev_hash`,`row_hash`,`prev_hash_sha3`,`row_hash_sha3`,`row_mac`,\
                        `actor_source`,`client`,`request_id`,`reason` \
                 FROM {s}.{table} ORDER BY `id`, `version_id`"
            ))
            .await
            .map_err(db_err)?;

        let mut verifier = crate::chain::ChainVerifier::new(keys);
        for r in rows {
            let id: String = col(&r, 0, "id")?;
            let version_id: i64 = col(&r, 1, "version_id")?;
            let ts: String = col(&r, 2, "last_updated")?;
            let op: String = col(&r, 3, "op")?;
            let resource: Option<String> = col(&r, 4, "resource")?;
            let actor: String = col(&r, 5, "actor")?;
            let prev_256: Option<Vec<u8>> = col(&r, 6, "prev_hash")?;
            let row_256: Option<Vec<u8>> = col(&r, 7, "row_hash")?;
            let prev_3: Option<Vec<u8>> = col(&r, 8, "prev_hash_sha3")?;
            let row_3: Option<Vec<u8>> = col(&r, 9, "row_hash_sha3")?;
            let row_mac: Option<String> = col(&r, 10, "row_mac")?;
            let actor_source: Option<String> = col(&r, 11, "actor_source")?;
            let client: Option<String> = col(&r, 12, "client")?;
            let request_id: Option<String> = col(&r, 13, "request_id")?;
            let reason: Option<String> = col(&r, 14, "reason")?;
            let by = crate::chain::Envelope {
                actor: &actor,
                actor_source: actor_source.as_deref(),
                client: client.as_deref(),
                request_id: request_id.as_deref(),
                reason: reason.as_deref(),
            };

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
                    by,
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
            if let Some(key) = sign {
                let pre =
                    crate::chain::preimage(&id, version_id, &ts, &op, resource.as_deref(), by);
                tags.push(CounterTag {
                    rtype: rm.name.clone(),
                    mac: crate::chain::mac(key, prev_256.as_deref(), &pre),
                    id,
                    version_id,
                });
            }
        }
    }
    Ok(Verified {
        breaks,
        counts,
        tags,
    })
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

// --------------------------------------------------------------------- search

/// One page of search results.
pub type Page = crate::SearchOutcome;

impl MariaDbStore {
    /// Just the ids.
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
    pub async fn search_full(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::mariadb_search::SortKey],
        want_total: bool,
    ) -> Result<Page, StoreError> {
        self.search_page(rtype, params, count, offset, sort, want_total, None)
            .await
    }

    /// A page, with an optional keyset cursor.
    ///
    /// `after_id` narrows only the page query, never the count: a `_total` that
    /// shrank as a caller paged would make paging impossible to drive.
    ///
    /// Values are bound, never interpolated — the invariant the fuzz target
    /// protects. MySQL binds strictly in order, so the builder's binds are
    /// handed over as a positional list exactly as emitted.
    ///
    /// The cursor is accepted only with no sort, `_id` or `-_id` (`P6.3a`).
    #[allow(clippy::too_many_arguments)]
    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[crate::mariadb_search::SortKey],
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<Page, StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let q = crate::mariadb_search::build_search_sql(
            &self.map, rm, params, count, offset, sort, after_id,
        )?;
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;

        // R4.5a: one snapshot for the count and the page. The level is named, not
        // left to the server's default. Read-only, so rolled back.
        let mut options = mysql_async::TxOpts::default();
        options.with_isolation_level(mysql_async::IsolationLevel::RepeatableRead);
        let mut tx = conn.start_transaction(options).await.map_err(db_err)?;

        let total = if want_total {
            let binds: Vec<mysql_async::Value> = q
                .binds
                .iter()
                .take(q.count_binds)
                .map(|b| mysql_async::Value::Bytes(b.clone().into()))
                .collect();
            let n: Option<i64> = tx
                .exec_first(&q.count_sql, mysql_async::Params::Positional(binds))
                .await
                .map_err(|e| StoreError::Other(format!("count: {e}\n{}", q.count_sql)))?;
            n
        } else {
            None
        };

        let binds: Vec<mysql_async::Value> = q
            .binds
            .iter()
            .map(|b| mysql_async::Value::Bytes(b.clone().into()))
            .collect();
        let ids: Vec<String> = tx
            .exec(&q.sql, mysql_async::Params::Positional(binds))
            .await
            .map_err(|e| StoreError::Other(format!("search: {e}\n{}", q.sql)))?;
        tx.rollback().await.map_err(db_err)?;
        Ok(crate::SearchOutcome { ids, total })
    }
}

/// The outcome of one write, as every port reports it.
fn outcome((put, last_updated): (Put, String)) -> crate::PutOutcome {
    crate::PutOutcome {
        id: put.id,
        version_id: put.version_id,
        last_updated,
        created: put.kind == PutKind::Created,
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
    fhir_store::search::history_since(v, fhir_store::search::UtcFormat::Space).ok_or_else(|| {
        StoreError::Unsupported(
            "history since must be an RFC 3339 instant with an offset".to_string(),
        )
    })
}

use fhir_store::search::history_shares as shares;

impl MariaDbStore {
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
            Delete(&'a str, &'a str),
        }
        let mut writes = Vec::with_capacity(ops.len());
        let mut ids = std::collections::BTreeSet::new();
        for op in ops {
            writes.push(match op {
                crate::TxOp::Put { resource, expected } => {
                    let write = self.prepare_put(resource)?;
                    ids.insert((write.rtype.clone(), write.id.clone()));
                    Write::Put(Box::new(write), *expected)
                }
                crate::TxOp::Delete { rtype, id } => {
                    self.hist_target(rtype)?;
                    ids.insert((rtype.clone(), id.clone()));
                    Write::Delete(rtype, id)
                }
            });
        }
        retry_deadlock(|| async {
            let mut held = NamedLock {
                conn: self.pool.get_conn().await.map_err(tx_db_err)?,
                names: Vec::new(),
            };
            for (rtype, id) in &ids {
                held = held.and(&[&self.map.schema, rtype, id], ID_BUSY).await?;
            }
            let done: Result<Vec<crate::TxOutcome>, TxError> = async {
                let mut tx = held
                    .conn
                    .start_transaction(repeatable_read())
                    .await
                    .map_err(tx_db_err)?;
                let mut outcomes = Vec::with_capacity(writes.len());
                for write in &writes {
                    outcomes.push(match write {
                        Write::Put(write, expected) => {
                            let put = self.put_in(&mut tx, write, *expected, audit).await?;
                            crate::TxOutcome::Put(outcome(put))
                        }
                        Write::Delete(rtype, id) => {
                            let gone = self.delete_in(&mut tx, rtype, id, None, audit).await?;
                            crate::TxOutcome::Delete(gone.is_some())
                        }
                    });
                }
                tx.commit().await.map_err(tx_db_err)?;
                Ok(outcomes)
            }
            .await;
            held.release().await;
            done
        })
        .await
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
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let newest: Option<(i64, String)> = conn
            .exec_first(
                format!(
                    "SELECT `version_id`, `op` FROM {s}.{hist} \
                     WHERE `id` = ? ORDER BY `version_id` DESC LIMIT 1"
                ),
                (id,),
            )
            .await
            .map_err(db_err)?;
        match newest {
            None => Ok(crate::ResourceStatus::Unknown),
            Some((version, op)) => status_after(op_char(&op)?, version),
        }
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
        let page = |hist: &str, bodies: &str, limit: i64| {
            let filter = since.as_ref().map_or("", |_| "WHERE `last_updated` >= ?");
            format!(
                "SELECT `version_id`, DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f'){bodies} \
                 FROM {s}.{hist} {filter} \
                 ORDER BY `last_updated` DESC, `version_id` DESC, `id` DESC LIMIT {limit}"
            )
        };
        let binds = || mysql_async::Params::from(since.iter().collect::<Vec<_>>());

        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(db_err)?;
        // With several tables, their indexes say first how many versions each
        // has on the page: the bodies of the others need not be read.
        let mut wanted = vec![count; targets.len()];
        if targets.len() > 1 {
            let mut newest = Vec::new();
            for (table, (_, hist)) in targets.iter().enumerate() {
                let rows: Vec<(i64, String)> = tx
                    .exec(page(hist, "", count), binds())
                    .await
                    .map_err(db_err)?;
                newest.extend(rows.into_iter().map(|(version, at)| (at, version, table)));
            }
            wanted = shares(newest, targets.len(), count);
        }
        let mut out = Vec::new();
        for ((rtype, hist), limit) in targets.iter().zip(wanted) {
            if limit == 0 {
                continue;
            }
            let rows: Vec<mysql_async::Row> = tx
                .exec(page(hist, ", `op`, `resource`, `id`", limit), binds())
                .await
                .map_err(db_err)?;
            for r in rows {
                let id: String = col(&r, 4, "id")?;
                let entry = hist_entry(&r, "history")
                    .map_err(|e| StoreError::Other(format!("{rtype}/{id}: {e}")))?;
                out.push(((*rtype).to_string(), id, entry));
            }
        }
        tx.rollback().await.map_err(db_err)?;
        out.sort_by(|a, b| {
            (&b.2.last_updated, b.2.version_id).cmp(&(&a.2.last_updated, a.2.version_id))
        });
        Ok(out)
    }
}

/// One history row: version, time, operation and resource, in that order.
fn hist_entry(r: &mysql_async::Row, what: &str) -> Result<crate::HistEntry, StoreError> {
    let version_id: i64 = col(r, 0, "version_id")?;
    let raw: Option<String> = col(r, 3, "resource")?;
    let resource = raw
        .map(|t| serde_json::from_str(&t))
        .transpose()
        .map_err(|e| StoreError::Other(format!("{what} {version_id}: {e}")))?;
    Ok(crate::HistEntry {
        version_id,
        last_updated: col(r, 1, "last_updated")?,
        op: op_char(&col::<String>(r, 2, "op")?)?,
        resource,
    })
}

// ------------------------------------------------------- conditional writes

impl MariaDbStore {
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
                Ok(put) => return Ok(crate::CondCreate::Created(outcome(put))),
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

// ------------------------------------------------------- access log & erasure

impl MariaDbStore {
    /// Record one disclosure (PR12.5).
    ///
    /// A store that logs only mutations cannot answer "who looked at this
    /// patient", which is the question an audit usually opens with. This is a
    /// read-path obligation, and the read path is where it is easiest to forget.
    pub async fn log_access(&self, rec: &crate::AccessRecord) -> Result<(), StoreError> {
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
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
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        // Dropped without a commit, it is rolled back.
        let mut tx = conn
            .start_transaction(repeatable_read())
            .await
            .map_err(db_err)?;
        for rec in recs {
            insert_access(&mut tx, &s, rec).await?;
        }
        tx.commit().await.map_err(db_err)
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
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let rows: Vec<mysql_async::Row> = conn
            .exec(
                format!(
                    "SELECT `request_id`, `actor`, `actor_source`, `client`, `interaction`, \
                            `rtype`, `id`, `version_id`, `outcome`, `result_count`, `reason` \
                     FROM {s}.`fhir_mariadb_access_log` \
                     WHERE `rtype` = ? AND `id` = ? ORDER BY `seq` DESC"
                ),
                (rtype, id),
            )
            .await
            .map_err(db_err)?;
        rows.iter()
            .map(|r| {
                Ok(crate::AccessRecord {
                    audit: crate::Audit {
                        request_id: col(r, 0, "request_id")?,
                        actor: col(r, 1, "actor")?,
                        actor_source: col(r, 2, "actor_source")?,
                        client: col(r, 3, "client")?,
                        reason: col(r, 10, "reason")?,
                    },
                    interaction: col(r, 4, "interaction")?,
                    rtype: col(r, 5, "rtype")?,
                    id: col(r, 6, "id")?,
                    version_id: col(r, 7, "version_id")?,
                    outcome: col(r, 8, "outcome")?,
                    result_count: col(r, 9, "result_count")?,
                })
            })
            .collect()
    }

    /// How many disclosures have been recorded.
    pub async fn access_log_len(&self) -> Result<i64, StoreError> {
        let s = quote_ident(&self.map.schema);
        let mut conn = self.pool.get_conn().await.map_err(db_err)?;
        let n: Option<i64> = conn
            .query_first(format!(
                "SELECT count(*) FROM {s}.`fhir_mariadb_access_log`"
            ))
            .await
            .map_err(db_err)?;
        count_of(n, "access log count")
    }

    /// Erase one resource and its history (GDPR Art. 17, spec M3.18).
    ///
    /// The one sanctioned exception to append-only history, and deliberately
    /// noisy: the history rows go and a tombstone takes their place recording
    /// who erased it, when, why, and the hash the chain ended on. What is left is
    /// a *verifiable hole* — `verify_audit` can still see that a chain existed
    /// and was deliberately terminated — rather than something indistinguishable
    /// from a chain that never happened.
    ///
    /// The append-only trigger permits the delete only while
    /// `@fhir_mariadb_erasure` is set. That variable is per-connection, so every
    /// statement here runs on **one** connection held for the whole operation:
    /// setting it on a pooled connection and then deleting on another would
    /// leave the trigger firing and the erasure failing, in a way that would
    /// look like the trigger was broken.
    ///
    /// An erasure is followed by a chain checkpoint on the log (`M3.16c`),
    /// which is the witness alone: it does not verify the rest of history.
    ///
    /// What this cannot do is un-say the data: backups, replicas, and binlogs
    /// still hold it until they age out.
    pub async fn purge(
        &self,
        rtype: &str,
        id: &str,
        audit: &crate::Audit,
    ) -> Result<crate::PurgeReport, StoreError> {
        use mysql_async::Value as V;
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let base = quote_ident(&rm.base_table().name);
        let (s, hist) = self.hist_target(rtype)?;

        let report = retry_deadlock(|| async {
            let mut held = self.lock_id(rtype, id, None).await?;
            let done: Result<crate::PurgeReport, TxError> = async {
                // Open the escape hatch on this connection only.
                "SET @fhir_mariadb_erasure = 'on'"
                    .ignore(&mut held.conn)
                    .await
                    .map_err(tx_db_err)?;
                let mut tx = held
                    .conn
                    .start_transaction(repeatable_read())
                    .await
                    .map_err(tx_db_err)?;

                let _: Option<i64> = tx
                    .exec_first(
                        format!("SELECT 1 FROM {s}.{base} WHERE `id` = ? FOR UPDATE"),
                        (id,),
                    )
                    .await
                    .map_err(tx_db_err)?;

                let Some(tip) = chain_tip(&mut tx, &s, &hist, id).await? else {
                    tx.rollback().await.map_err(tx_db_err)?;
                    return Ok(crate::PurgeReport {
                        versions_erased: 0,
                        existed: false,
                    });
                };

                tx.exec_drop(format!("DELETE FROM {s}.{base} WHERE `id` = ?"), (id,))
                    .await
                    .map_err(tx_db_err)?;
                tx.exec_drop(
                    format!("DELETE FROM {s}.{hist} WHERE `id` = ? AND `op` <> 'X'"),
                    (id,),
                )
                .await
                .map_err(tx_db_err)?;
                let erased = tx.affected_rows();
                // M3.18a: earlier tombstones stay. Nothing else left means nothing
                // to erase, so nothing is written.
                if erased == 0 {
                    tx.rollback().await.map_err(tx_db_err)?;
                    return Ok(crate::PurgeReport {
                        versions_erased: 0,
                        existed: false,
                    });
                }

                let NextVersion {
                    version_id: tomb_version,
                    last_updated: ts,
                    prev_256: tip_256,
                    prev_3: tip_3,
                } = next_version(Some(tip))?;
                let pre = crate::chain::preimage(id, tomb_version, &ts, "X", None, audit.into());
                let (row_hash, row_sha3) =
                    crate::chain::link(tip_256.as_deref(), tip_3.as_deref(), &pre);
                let row_mac = self
                    .keys
                    .signing()
                    .map(|k| crate::chain::mac(k, tip_256.as_deref(), &pre));

                // `prev_hash` records the tip of the chain that was erased. Those
                // rows are gone, so the link cannot be re-derived — that is the
                // point. It is evidence that something was there.
                tx.exec_drop(
                    format!(
                        "INSERT INTO {s}.{hist} \
                       (`id`, `version_id`, `last_updated`, `op`, `resource`, `actor`, \
                        `actor_source`, `client`, `request_id`, `reason`, `prev_hash`, \
                        `row_hash`, `prev_hash_sha3`, `row_hash_sha3`, `row_mac`) \
                     VALUES (?,?,?,'X',NULL,?,?,?,?,?,?,?,?,?,?)"
                    ),
                    mysql_async::Params::Positional(vec![
                        V::Bytes(id.to_string().into()),
                        V::Int(tomb_version),
                        V::Bytes(ts.clone().into()),
                        V::Bytes(audit.actor.clone().into()),
                        opt_text(audit.actor_source.as_deref()),
                        opt_text(audit.client.as_deref()),
                        opt_text(audit.request_id.as_deref()),
                        opt_text(audit.reason.as_deref()),
                        tip_256.clone().map_or(V::NULL, V::Bytes),
                        V::Bytes(row_hash),
                        tip_3.clone().map_or(V::NULL, V::Bytes),
                        V::Bytes(row_sha3),
                        row_mac.map_or(V::NULL, |m| V::Bytes(m.into())),
                    ]),
                )
                .await
                .map_err(tx_db_err)?;
                tx.commit().await.map_err(tx_db_err)?;
                Ok(crate::PurgeReport {
                    versions_erased: erased,
                    existed: true,
                })
            }
            .await;

            // Close the hatch whatever happened. The pool resets this connection
            // too, so a failure here cannot leave it open for another request.
            if let Err(e) = "SET @fhir_mariadb_erasure = NULL"
                .ignore(&mut held.conn)
                .await
            {
                tracing::warn!(error = %e, "could not clear the erasure flag");
            }
            held.release().await;
            done
        })
        .await?;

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

/// Write one shredded resource's rows: the base row, the element tables, and
/// the ext / deep / contained spill.
///
/// Factored out of `put` for the `O10.4c` re-shred, which must write through a
/// map that is **not** this store's — the resource is reconstructed under the
/// installed old map and written under the new one. Sharing the code means the
/// migration writes rows the same way every ordinary write does, rather than
/// through a second implementation that would have to be trusted separately.
#[allow(clippy::too_many_arguments)]
async fn write_shredded(
    tx: &mut mysql_async::Transaction<'_>,
    s: &str,
    base: &str,
    rm: &fhir_mariadb_map::model::ResourceMap,
    id: &str,
    version_id: i64,
    ts: &str,
    out: &fhir_mariadb_map::shred::ShredOut,
) -> Result<(), TxError> {
    use mysql_async::Value as V;

    // Base row first: every child has a foreign key to it.
    let mut cols = vec![
        "`id`".to_string(),
        "`version_id`".to_string(),
        "`last_updated`".to_string(),
    ];
    let mut vals: Vec<V> = vec![
        V::Bytes(id.to_string().into()),
        V::Int(version_id),
        V::Bytes(ts.to_string().into()),
    ];
    for r in out.rows.iter().filter(|r| r.table == 0) {
        for (name, v) in &r.cols {
            cols.push(format!("`{name}`"));
            vals.push(sqlval(v));
        }
    }
    insert_rows(&mut *tx, s, base, &cols, &[vals]).await?;

    // Element tables, grouped so each is one multi-row insert.
    let mut by_table: std::collections::BTreeMap<u32, Vec<&fhir_mariadb_map::shred::Row>> =
        std::collections::BTreeMap::new();
    for r in out.rows.iter().filter(|r| r.table != 0) {
        by_table.entry(r.table).or_default().push(r);
    }
    for (ti, rows) in by_table {
        let t = &rm.tables[fhir_mariadb_map::model::index(ti)];
        let mut names: Vec<String> = Vec::new();
        for r in &rows {
            for (n, _) in &r.cols {
                if !names.contains(n) {
                    names.push(n.clone());
                }
            }
        }
        let mut cols = vec!["`rid`".to_string(), "`ords`".to_string()];
        cols.extend(names.iter().map(|n| format!("`{n}`")));
        let batch: Vec<Vec<V>> = rows
            .iter()
            .map(|r| {
                let mut row = vec![
                    V::Bytes(id.to_string().into()),
                    V::Bytes(fmt_ords(&r.ords).into()),
                ];
                for n in &names {
                    row.push(
                        r.cols
                            .iter()
                            .find(|(c, _)| c == n)
                            .map_or(V::NULL, |(_, v)| sqlval(v)),
                    );
                }
                row
            })
            .collect();
        insert_rows(&mut *tx, s, &quote_ident(&t.name), &cols, &batch).await?;
    }

    // Extensions and spill carry the surrogate primary key (M14.12): their
    // natural keys hold unbounded text, which MySQL cannot key on.
    if let Some((_, t)) = rm.find_table(fhir_mariadb_map::model::TableKind::Ext)
        && !out.ext.is_empty()
    {
        let cols: Vec<String> = [
            "key_hash", "rid", "path", "ords", "modifier", "ext_ord", "url", "leaf", "v_kind",
            "v_text", "v_num", "v_bool",
        ]
        .iter()
        .map(|c| format!("`{c}`"))
        .collect();
        let batch: Vec<Vec<V>> = out
            .ext
            .iter()
            .map(|e| {
                let (kind, text, num, b) = e.val.cols();
                let ords = fmt_ords(&e.ords);
                let ext_ord = e.ext_ord.to_string();
                let modifier = u8::from(e.modifier).to_string();
                let key = surrogate_key(&[id, &e.path, &ords, &modifier, &ext_ord, &e.leaf]);
                vec![
                    V::Bytes(key.to_vec()),
                    V::Bytes(id.to_string().into()),
                    V::Bytes(e.path.clone().into()),
                    V::Bytes(ords.into()),
                    V::Int(i64::from(e.modifier)),
                    V::Int(i64::from(e.ext_ord)),
                    opt_text(e.url.as_deref()),
                    V::Bytes(e.leaf.clone().into()),
                    V::Bytes(kind.to_string().into()),
                    opt_text(text),
                    opt_text(num),
                    b.map_or(V::NULL, |x| V::Int(i64::from(x))),
                ]
            })
            .collect();
        insert_rows(&mut *tx, s, &quote_ident(&t.name), &cols, &batch).await?;
    }

    if let Some((_, t)) = rm.find_table(fhir_mariadb_map::model::TableKind::Deep)
        && !out.deep.is_empty()
    {
        let cols: Vec<String> = [
            "key_hash", "rid", "path", "ords", "leaf", "v_kind", "v_text", "v_num", "v_bool",
        ]
        .iter()
        .map(|c| format!("`{c}`"))
        .collect();
        let batch: Vec<Vec<V>> = out
            .deep
            .iter()
            .map(|d| {
                let (kind, text, num, b) = d.val.cols();
                let ords = fmt_ords(&d.ords);
                let key = surrogate_key(&[id, &d.path, &ords, &d.leaf]);
                vec![
                    V::Bytes(key.to_vec()),
                    V::Bytes(id.to_string().into()),
                    V::Bytes(d.path.clone().into()),
                    V::Bytes(ords.into()),
                    V::Bytes(d.leaf.clone().into()),
                    V::Bytes(kind.to_string().into()),
                    opt_text(text),
                    opt_text(num),
                    b.map_or(V::NULL, |x| V::Int(i64::from(x))),
                ]
            })
            .collect();
        insert_rows(&mut *tx, s, &quote_ident(&t.name), &cols, &batch).await?;
    }

    if let Some((_, t)) = rm.find_table(fhir_mariadb_map::model::TableKind::Contained)
        && !out.contained.is_empty()
    {
        let cols = ["`rid`", "`ord`", "`resource`"].map(String::from).to_vec();
        let batch: Vec<Vec<V>> = out
            .contained
            .iter()
            .map(|(ord, v)| {
                vec![
                    V::Bytes(id.to_string().into()),
                    V::Int(i64::from(*ord)),
                    V::Bytes(v.to_string().into()),
                ]
            })
            .collect();
        insert_rows(&mut *tx, s, &quote_ident(&t.name), &cols, &batch).await?;
    }

    Ok(())
}

/// Reconstruct one resource under an **explicitly supplied** map, inside a
/// transaction the caller holds.
///
/// Every other read takes the map from this store's artifact. The `O10.4c`
/// re-shred cannot: it has to read rows laid out by the map that is still installed
/// (`G2.5`'s stored asset) while the store already carries the new one. It reads
/// through [`read_in`] like all of them, rather than a second implementation trusted
/// on its own.
async fn recon_in(
    tx: &mut mysql_async::Transaction<'_>,
    s: &str,
    rm: &fhir_mariadb_map::model::ResourceMap,
    id: &str,
    live: Option<&Catalogue>,
) -> Result<Option<serde_json::Value>, StoreError> {
    let mut found = read_in(tx, s, rm, &[id], live).await?;
    Ok(found.remove(id).map(|got| got.resource))
}

/// The current resources of one type among `ids`, by id; an id with none is left
/// out. The caller's transaction must give all these reads one snapshot (R4.5).
///
/// `live` leaves out the tables and columns the schema no longer has. Only the
/// re-shred passes it, to read through an old map part of which an interrupted
/// upgrade has already dropped (`M14.38`).
async fn read_in(
    tx: &mut mysql_async::Transaction<'_>,
    s: &str,
    rm: &fhir_mariadb_map::model::ResourceMap,
    ids: &[&str],
    live: Option<&Catalogue>,
) -> Result<HashMap<String, crate::Got>, StoreError> {
    use fhir_mariadb_map::model::TableKind;
    use fhir_mariadb_map::reconstruct::{InRow, ReconIn};

    let base = quote_ident(&rm.base_table().name);
    let marks = vec!["?"; ids.len()].join(",");
    let versions: Vec<(String, i64, String)> = tx
        .exec(
            format!(
                "SELECT `id`, `version_id`, \
                        DATE_FORMAT(`last_updated`, '%Y-%m-%d %H:%i:%s.%f') \
                 FROM {s}.{base} WHERE `id` IN ({marks})"
            ),
            ids.to_vec(),
        )
        .await
        .map_err(db_err)?;
    if versions.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<&str> = versions.iter().map(|(id, ..)| id.as_str()).collect();
    let marks = vec!["?"; ids.len()].join(",");
    let mut inputs: HashMap<String, ReconIn> = ids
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
        if live.is_some_and(|l| !l.tables.contains_key(&t.name)) {
            continue;
        }
        let table = quote_ident(&t.name);
        match t.kind {
            TableKind::Base | TableKind::Elem => {
                // Carry each column's declared type, not just its name:
                // rendering a cell back to its text image needs it (see
                // `cell_text`).
                let names: Vec<(String, ColTy)> = t
                    .cols
                    .iter()
                    .filter(|c| live.is_none_or(|l| l.has_column(&t.name, &c.name)))
                    .map(|c| (c.name.clone(), c.ty))
                    .collect();
                let key = if t.kind == TableKind::Base {
                    "id"
                } else {
                    "rid"
                };
                let mut sel: Vec<String> = Vec::new();
                if t.kind == TableKind::Elem {
                    sel.push("`ords`".to_string());
                }
                sel.extend(names.iter().map(|(n, _)| format!("`{n}`")));
                let owner = sel.len();
                sel.push(format!("`{key}`"));
                let rows: Vec<mysql_async::Row> = tx
                    .exec(
                        format!(
                            "SELECT {} FROM {s}.{table} WHERE `{key}` IN ({marks})",
                            sel.join(", ")
                        ),
                        ids.clone(),
                    )
                    .await
                    .map_err(db_err)?;
                for row in rows {
                    let mut ords = Vec::new();
                    let mut off = 0usize;
                    if t.kind == TableKind::Elem {
                        ords = ords_col(&row, 0)?;
                        off = 1;
                    }
                    let mut cols = std::collections::HashMap::new();
                    for (i, (n, ty)) in names.iter().enumerate() {
                        // `as_ref` on the raw Value, never `get::<String>`:
                        // that panics on a typed column (F-20).
                        let Some(raw) = row.as_ref(i + off) else {
                            continue;
                        };
                        if let Some(v) = cell_text(raw, *ty, n)? {
                            cols.insert(n.clone(), v);
                        }
                    }
                    input_of(&mut inputs, &row, owner)?.tables[ti].push(InRow { ords, cols });
                }
            }
            TableKind::Ext => {
                let rows: Vec<mysql_async::Row> = tx
                    .exec(
                        format!(
                            "SELECT `path`,`ords`,`modifier`,`ext_ord`,`url`,`leaf`,\
                                    `v_kind`,`v_text`,`v_num`,`v_bool`,`rid` \
                             FROM {s}.{table} WHERE `rid` IN ({marks})"
                        ),
                        ids.clone(),
                    )
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    input_of(&mut inputs, &r, 10)?
                        .ext
                        .push(fhir_mariadb_map::shred::ExtRow {
                            path: col(&r, 0, "path")?,
                            ords: ords_col(&r, 1)?,
                            modifier: match col::<i64>(&r, 2, "modifier")? {
                                0 => false,
                                1 => true,
                                other => {
                                    return Err(StoreError::Other(format!("bad modifier {other}")));
                                }
                            },
                            ext_ord: col(&r, 3, "ext_ord")?,
                            url: col(&r, 4, "url")?,
                            leaf: col(&r, 5, "leaf")?,
                            val: leaf_from_cols(
                                &col::<String>(&r, 6, "v_kind")?,
                                col(&r, 7, "v_text")?,
                                col(&r, 8, "v_num")?,
                                col(&r, 9, "v_bool")?,
                            )?,
                        });
                }
            }
            TableKind::Deep => {
                let rows: Vec<mysql_async::Row> = tx
                    .exec(
                        format!(
                            "SELECT `path`,`ords`,`leaf`,`v_kind`,`v_text`,`v_num`,`v_bool`,`rid` \
                             FROM {s}.{table} WHERE `rid` IN ({marks})"
                        ),
                        ids.clone(),
                    )
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    input_of(&mut inputs, &r, 7)?
                        .deep
                        .push(fhir_mariadb_map::shred::DeepRow {
                            path: col(&r, 0, "path")?,
                            ords: ords_col(&r, 1)?,
                            leaf: col(&r, 2, "leaf")?,
                            val: leaf_from_cols(
                                &col::<String>(&r, 3, "v_kind")?,
                                col(&r, 4, "v_text")?,
                                col(&r, 5, "v_num")?,
                                col(&r, 6, "v_bool")?,
                            )?,
                        });
                }
            }
            TableKind::Contained => {
                let rows: Vec<mysql_async::Row> = tx
                    .exec(
                        format!(
                            "SELECT `ord`,`resource`,`rid` FROM {s}.{table} \
                             WHERE `rid` IN ({marks})"
                        ),
                        ids.clone(),
                    )
                    .await
                    .map_err(db_err)?;
                for r in rows {
                    let raw: String = col(&r, 1, "resource")?;
                    let v = serde_json::from_str(&raw)
                        .map_err(|e| StoreError::Other(format!("contained: {e}")))?;
                    input_of(&mut inputs, &r, 2)?
                        .contained
                        .push((col(&r, 0, "ord")?, v));
                }
            }
            TableKind::History => {}
        }
    }

    let mut out = HashMap::with_capacity(versions.len());
    for (id, version_id, last_updated) in versions {
        let input = inputs.remove(&id).ok_or_else(unread_owner)?;
        // `?` rather than flattening to `Other`: reconstruction audits row
        // consumption and reports a residue as an integrity error (R4.7). That
        // is the signal saying stored data went unread — exactly what F-20 was
        // doing — and an untyped string makes it look like an I/O hiccup
        // (audit F-23).
        let resource = fhir_mariadb_map::reconstruct::reconstruct(rm, &input, Some(&id))?;
        let got = crate::Got {
            resource,
            version_id,
            last_updated,
        };
        out.insert(id, got);
    }
    Ok(out)
}

/// The input of the resource that `row` belongs to, named in its column `owner`.
fn input_of<'a>(
    inputs: &'a mut HashMap<String, fhir_mariadb_map::reconstruct::ReconIn>,
    row: &mysql_async::Row,
    owner: usize,
) -> Result<&'a mut fhir_mariadb_map::reconstruct::ReconIn, StoreError> {
    let id: String = col(row, owner, "owner")?;
    inputs.get_mut(&id).ok_or_else(unread_owner)
}

fn unread_owner() -> StoreError {
    StoreError::Other("a stored row belongs to a resource that was not asked for".into())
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
            ('X', Deleted(3)),
        ] {
            assert_eq!(status_after(op, 3).expect("known"), want, "{op}");
        }
        for op in ['?', 'c', 'P'] {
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
    fn an_unknown_or_malformed_leaf_is_rejected() {
        assert!(leaf_from_cols("q", None, None, None).is_err());
        assert!(leaf_from_cols("b", None, None, Some(2)).is_err());
    }

    #[test]
    fn a_well_formed_leaf_round_trips() {
        use fhir_mariadb_map::value::LeafVal;
        assert_eq!(
            leaf_from_cols("s", Some("".into()), None, None).unwrap(),
            LeafVal::Str(String::new())
        );
        assert_eq!(
            leaf_from_cols("n", None, Some("1.50".into()), None).unwrap(),
            LeafVal::Num("1.50".into())
        );
        assert_eq!(
            leaf_from_cols("b", None, None, Some(0)).unwrap(),
            LeafVal::Bool(false)
        );
        assert_eq!(
            leaf_from_cols("z", None, None, None).unwrap(),
            LeafVal::Null
        );
    }

    #[test]
    fn a_missing_count_is_an_error_not_zero() {
        assert!(count_of(None, "x").is_err());
        assert!(count_usize(Some(-1), "x").is_err());
        assert_eq!(count_usize(Some(3), "x").unwrap(), 3);
    }

    #[test]
    fn an_op_code_must_be_exactly_one_character() {
        assert_eq!(op_char("U").unwrap(), 'U');
        assert!(op_char("").is_err());
        assert!(op_char("UP").is_err());
    }

    #[test]
    fn is_deadlock_matches_1213_and_sqlstate_40001() {
        let code_1213 = mysql_async::Error::Server(mysql_async::ServerError {
            code: 1213,
            state: "HY000".into(),
            message: "Deadlock found".into(),
        });
        let state_40001 = mysql_async::Error::Server(mysql_async::ServerError {
            code: 9999,
            state: "40001".into(),
            message: "Deadlock found".into(),
        });
        let dup_entry = mysql_async::Error::Server(mysql_async::ServerError {
            code: 1062,
            state: "23000".into(),
            message: "Duplicate entry".into(),
        });
        assert!(is_deadlock(&code_1213));
        assert!(is_deadlock(&state_40001));
        assert!(!is_deadlock(&dup_entry));
    }

    #[tokio::test]
    async fn retry_deadlock_retries_transient_deadlocks_and_stops_on_fatal_or_exhaustion() {
        let mut calls = 0;
        let ok = retry_deadlock(|| {
            calls += 1;
            async move {
                if calls < 3 {
                    Err(TxError::Deadlock(StoreError::Db("deadlock".into())))
                } else {
                    Ok("ok")
                }
            }
        })
        .await
        .expect("recovers on 3rd attempt");
        assert_eq!(ok, "ok");
        assert_eq!(calls, 3);

        let mut fatal_calls = 0;
        let err = retry_deadlock(|| {
            fatal_calls += 1;
            async move { Err::<(), _>(TxError::Fatal(StoreError::Db("fatal".into()))) }
        })
        .await
        .unwrap_err();
        assert_eq!(fatal_calls, 1);
        assert!(err.to_string().contains("fatal"));

        let mut exhausted = 0;
        let err = retry_deadlock(|| {
            exhausted += 1;
            async move { Err::<(), _>(TxError::Deadlock(StoreError::Db("still".into()))) }
        })
        .await
        .unwrap_err();
        assert_eq!(u32::try_from(exhausted).unwrap(), MAX_DEADLOCK_RETRIES + 1);
        assert!(err.to_string().contains("still"));
    }
}

#[cfg(test)]
mod since_tests {
    use super::{shares, since_cutoff};

    #[test]
    fn a_since_instant_becomes_the_stored_form() {
        for (since, want) in [
            ("2026-12-25T07:00:00Z", "2026-12-25 07:00:00.000000"),
            ("2026-12-25T07:00:00.5+02:00", "2026-12-25 05:00:00.500000"),
            (
                "2026-12-25t00:30:00.123456-01:00",
                "2026-12-25 01:30:00.123456",
            ),
            // Rounded up: a version from before the instant must not appear.
            ("2026-12-31T23:59:59.9999991Z", "2027-01-01 00:00:00.000000"),
            ("2026-12-25T07:00:00.1234560Z", "2026-12-25 07:00:00.123456"),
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
