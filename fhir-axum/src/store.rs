//! The FHIR store this service puts an HTTP surface on.
//!
//! The storage crates in this monorepo are libraries by design — each port
//! removed its own server and CLI so that embedding stays cheap. This project
//! is the HTTP surface they deliberately do not carry, which is why the wiring
//! lives here rather than there.
//!
//! Backends are selected by configuration rather than by feature flag, so a
//! deployment can change engine without a rebuild: `FHIR_AXUM_BACKEND` is
//! `sqlite` (the default), `postgresql`, `mysql`, `mariadb`, `mssql` or
//! `oracle`. One backend per process — the stores are opened once at boot and
//! never replaced.
//!
//! [`AnyStore`] is an enum, not a trait object: the stores' surfaces are
//! call-compatible but not identical types, the set of backends is closed and
//! small, and an enum keeps every forwarded call monomorphic and every
//! signature honest. The value types the wrapper returns (`HistEntry`,
//! `SearchOutcome`, `PutOutcome`, …) are `fhir-store`'s, which every port
//! re-exports — one struct, six paths — so nothing is converted on the way
//! through. The one genuinely shared piece of *map* data is handled at mount
//! time: the relational map's model is token-identical across ports
//! (`X15.1`), so any port's map bytes parse as `fhir_sqlite_map`'s
//! `RelMap` too, and [`AnyStore::map`] serves that copy for the controllers
//! that introspect search parameters.

use std::sync::Arc;
use std::sync::OnceLock;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::{
    AccessRecord, Audit, CondCreate, CondDelete, Got, HistEntry, PutOutcome, ResourceStatus,
    SearchOutcome,
};
use serde_json::Value;

/// Every FHIR version this process serves, keyed by schema name (`r3`/`r4`/`r5`).
///
/// A `OnceLock` rather than Loco's shared state: the stores are opened once at
/// boot and never replaced, and threading a handle through every controller
/// signature buys nothing when the value is immutable for the process
/// lifetime. (The old "revisit when a second backend is mounted" note is
/// resolved by *when* the choice happens: the backend is picked at boot, so
/// one immutable map of versions still describes the whole process.)
static STORES: OnceLock<Versions> = OnceLock::new();

/// What a store call failed with, in the only distinctions the HTTP layer
/// acts on. Every port's `StoreError` maps into this — `Unsupported` and
/// `Conflict` keep their meaning, everything else is `Other` and stays out of
/// response bodies.
#[derive(Debug)]
pub enum StoreFailure {
    Unsupported(String),
    Conflict {
        expected: i64,
        found: i64,
    },
    /// The resource itself is invalid against the map — a missing required
    /// element (`V9.1`), an unknown element, a malformed value. `path` and
    /// `msg` describe the caller's own input, so both may be returned.
    Invalid {
        path: String,
        msg: String,
    },
    /// The backing store is temporarily unreachable (`SV2.4` -> 503, retryable).
    Unavailable(String),
    Other(String),
}

impl std::fmt::Display for StoreFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::Conflict { expected, found } => {
                write!(f, "version conflict: expected {expected}, found {found}")
            }
            Self::Invalid { path, msg } => write!(f, "{path}: {msg}"),
            Self::Unavailable(m) => write!(f, "store unavailable: {m}"),
            Self::Other(m) => write!(f, "{m}"),
        }
    }
}

impl From<fhir_sqlite_store::StoreError> for StoreFailure {
    fn from(e: fhir_sqlite_store::StoreError) -> Self {
        use fhir_sqlite_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_sqlite_map::ShredError::At { path, msg }) => Self::Invalid { path, msg },
            // Another handle held the file past `busy_timeout` (SV2.4).
            E::Busy(m) => Self::Unavailable(m),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<fhir_postgresql_store::StoreError> for StoreFailure {
    fn from(e: fhir_postgresql_store::StoreError) -> Self {
        use fhir_postgresql_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_postgresql_map::ShredError::At { path, msg }) => {
                Self::Invalid { path, msg }
            }
            E::Pool(p) => Self::Unavailable(p.to_string()),
            E::Pg(e) if postgres_is_away(&e) => Self::Unavailable(e.to_string()),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<fhir_mysql_store::StoreError> for StoreFailure {
    fn from(e: fhir_mysql_store::StoreError) -> Self {
        use fhir_mysql_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_mysql_map::ShredError::At { path, msg }) => Self::Invalid { path, msg },
            // The store says so when its server is away, closing or full (SV2.4).
            E::Pool(m) => Self::Unavailable(m),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<fhir_mariadb_store::StoreError> for StoreFailure {
    fn from(e: fhir_mariadb_store::StoreError) -> Self {
        use fhir_mariadb_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_mariadb_map::ShredError::At { path, msg }) => Self::Invalid { path, msg },
            // The store says so when its server is away, closing or full (SV2.4).
            E::Pool(m) => Self::Unavailable(m),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<fhir_mssql_store::StoreError> for StoreFailure {
    fn from(e: fhir_mssql_store::StoreError) -> Self {
        use fhir_mssql_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_mssql_map::ShredError::At { path, msg }) => Self::Invalid { path, msg },
            // The store says so when its server is away, closing or full (SV2.4).
            E::Pool(m) => Self::Unavailable(m),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<fhir_oracle_store::StoreError> for StoreFailure {
    fn from(e: fhir_oracle_store::StoreError) -> Self {
        use fhir_oracle_store::StoreError as E;
        match e {
            E::Unsupported(m) => Self::Unsupported(m),
            E::Conflict { expected, found } => Self::Conflict { expected, found },
            E::Shred(fhir_oracle_map::ShredError::At { path, msg }) => Self::Invalid { path, msg },
            // The store says so when its server is away, closing or full (SV2.4).
            E::Pool(m) => Self::Unavailable(m),
            other => Self::Other(other.to_string()),
        }
    }
}

/// How long a request waits for another process's write to end: less than the
/// request timeout (SV4.2), so that the answer is `503` and not `408`/`504`.
const SQLITE_BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether the server is gone, closing, or refusing for load (SV2.4): the same
/// request can succeed later. A query ended by `statement_timeout` (57014) is
/// not here, because it would take as long again.
fn postgres_is_away(e: &tokio_postgres::Error) -> bool {
    e.is_closed()
        || e.code().is_some_and(|code| {
            let code = code.code();
            // 08: connection; 53: insufficient resources; 57P: shutting down.
            code.starts_with("08") || code.starts_with("53") || code.starts_with("57P")
        })
}

/// One mounted store, whatever engine backs it.
///
/// All but SQLite's carry the map re-parsed as `fhir_sqlite_map`'s `RelMap`
/// (same bytes, token-identical model), so [`Self::map`] has one return type.
#[derive(Clone)]
#[non_exhaustive]
pub enum AnyStore {
    Sqlite(Arc<SqliteStore>),
    Postgres(Arc<fhir_postgresql_store::Store>, Arc<RelMap>),
    MySql(Arc<fhir_mysql_store::mysql::MySqlStore>, Arc<RelMap>),
    MariaDb(Arc<fhir_mariadb_store::mariadb::MariaDbStore>, Arc<RelMap>),
    MsSql(Arc<fhir_mssql_store::mssql::MsSqlStore>, Arc<RelMap>),
    Oracle(Arc<fhir_oracle_store::oracle::OracleStore>, Arc<RelMap>),
}

macro_rules! forward {
    ($self:ident, $($call:tt)+) => {
        match $self {
            AnyStore::Sqlite(s) => s.$($call)+.await.map_err(StoreFailure::from),
            AnyStore::Postgres(s, _) => s.$($call)+.await.map_err(StoreFailure::from),
            AnyStore::MySql(s, _) => s.$($call)+.await.map_err(StoreFailure::from),
            AnyStore::MariaDb(s, _) => s.$($call)+.await.map_err(StoreFailure::from),
            AnyStore::MsSql(s, _) => s.$($call)+.await.map_err(StoreFailure::from),
            AnyStore::Oracle(s, _) => s.$($call)+.await.map_err(StoreFailure::from),
        }
    };
}

impl AnyStore {
    /// The relational map: the sqlite store's own, or the mount-time copy for
    /// the others.
    #[must_use]
    pub fn map(&self) -> &RelMap {
        match self {
            Self::Sqlite(s) => s.map(),
            Self::Postgres(_, m)
            | Self::MySql(_, m)
            | Self::MariaDb(_, m)
            | Self::MsSql(_, m)
            | Self::Oracle(_, m) => m,
        }
    }

    pub async fn status(&self, rtype: &str, id: &str) -> Result<ResourceStatus, StoreFailure> {
        forward!(self, status(rtype, id))
    }

    /// The current resource and the version it was read at, from one store
    /// call — so a caller never pairs a body with a version fetched
    /// separately, which a concurrent update between the two would make
    /// disagree (an older body under a newer ETag).
    ///
    /// Every backend reads the two in one snapshot.
    pub async fn get_versioned(&self, rtype: &str, id: &str) -> Result<Option<Got>, StoreFailure> {
        match self {
            Self::Sqlite(s) => s.get_versioned(rtype, id).await.map_err(StoreFailure::from),
            Self::Postgres(s, _) => s.get(rtype, id).await.map_err(StoreFailure::from),
            Self::MySql(s, _) => s.get_versioned(rtype, id).await.map_err(StoreFailure::from),
            Self::MariaDb(s, _) => s.get_versioned(rtype, id).await.map_err(StoreFailure::from),
            Self::MsSql(s, _) => s.get_versioned(rtype, id).await.map_err(StoreFailure::from),
            Self::Oracle(s, _) => s.get_versioned(rtype, id).await.map_err(StoreFailure::from),
        }
    }

    /// Several current resources with their versions, in the order asked for
    /// and `None` where there is none: one read of each table per type, in one
    /// snapshot (P6.7).
    pub async fn get_all(
        &self,
        items: &[(String, String)],
    ) -> Result<Vec<Option<Got>>, StoreFailure> {
        forward!(self, get_all(items))
    }

    /// Whether string searches can be trusted (L13).
    pub async fn search_ready(&self) -> Result<(), StoreFailure> {
        forward!(self, search_ready())
    }

    /// The id of the key that signs history, or `None` when it is unsigned.
    #[must_use]
    pub fn chain_key_id(&self) -> Option<String> {
        match self {
            Self::Sqlite(s) => s.chain_key_id(),
            Self::Postgres(s, _) => s.chain_key_id().map(str::to_string),
            Self::MySql(s, _) => s.chain_key_id(),
            Self::MariaDb(s, _) => s.chain_key_id(),
            Self::MsSql(s, _) => s.chain_key_id(),
            Self::Oracle(s, _) => s.chain_key_id(),
        }
    }

    /// Log a witness over the audit chain heads (M3.16c). It does not verify
    /// history, which would hold up the start of a large database.
    pub async fn emit_witness(&self, reason: &str) {
        match self {
            Self::Sqlite(s) => s.emit_witness(reason).await,
            Self::Postgres(s, _) => s.emit_checkpoint(reason).await,
            Self::MySql(s, _) => s.emit_witness(reason).await,
            Self::MariaDb(s, _) => s.emit_witness(reason).await,
            Self::MsSql(s, _) => s.emit_witness(reason).await,
            Self::Oracle(s, _) => s.emit_witness(reason).await,
        }
    }

    pub async fn vread(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<HistEntry>, StoreFailure> {
        forward!(self, vread(rtype, id, version_id))
    }

    pub async fn history(&self, rtype: &str, id: &str) -> Result<Vec<HistEntry>, StoreFailure> {
        forward!(self, history(rtype, id))
    }

    pub async fn history_page(
        &self,
        rtype: Option<&str>,
        count: i64,
        since: Option<&str>,
    ) -> Result<Vec<(String, String, HistEntry)>, StoreFailure> {
        forward!(self, history_page(rtype, count, since))
    }

    pub async fn search(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
    ) -> Result<Vec<String>, StoreFailure> {
        forward!(self, search(rtype, params, count, offset))
    }

    /// `search_full` without a sort argument: this layer never sorts, so the
    /// empty slice lives here.
    pub async fn search_full(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        want_total: bool,
    ) -> Result<SearchOutcome, StoreFailure> {
        forward!(
            self,
            search_full(rtype, params, count, offset, &[], want_total)
        )
    }

    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<SearchOutcome, StoreFailure> {
        forward!(
            self,
            search_page(rtype, params, count, offset, &[], want_total, after_id)
        )
    }

    pub async fn refs_of(
        &self,
        rtype: &str,
        ids: &[String],
        param: &str,
    ) -> Result<Vec<(String, String)>, StoreFailure> {
        forward!(self, refs_of(rtype, ids, param))
    }

    pub async fn put_audited(
        &self,
        resource: &Value,
        expected_version: Option<i64>,
        audit: &Audit,
    ) -> Result<PutOutcome, StoreFailure> {
        forward!(self, put_audited(resource, expected_version, audit))
    }

    pub async fn delete_audited(
        &self,
        rtype: &str,
        id: &str,
        audit: &Audit,
    ) -> Result<bool, StoreFailure> {
        forward!(self, delete_audited(rtype, id, audit))
    }

    /// Delete only if the current version is the expected one (`SV2.5a`);
    /// `None` is [`Self::delete_audited`].
    pub async fn delete_expected_audited(
        &self,
        rtype: &str,
        id: &str,
        expected_version: Option<i64>,
        audit: &Audit,
    ) -> Result<bool, StoreFailure> {
        forward!(
            self,
            delete_expected_audited(rtype, id, expected_version, audit)
        )
    }

    pub async fn conditional_create_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &Value,
        audit: &Audit,
    ) -> Result<CondCreate, StoreFailure> {
        forward!(
            self,
            conditional_create_audited(rtype, criteria, resource, audit)
        )
    }

    pub async fn conditional_delete_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        audit: &Audit,
    ) -> Result<CondDelete, StoreFailure> {
        forward!(self, conditional_delete_audited(rtype, criteria, audit))
    }

    pub async fn log_access(&self, rec: &AccessRecord) -> Result<(), StoreFailure> {
        forward!(self, log_access(rec))
    }

    pub async fn log_access_batch(&self, recs: &[AccessRecord]) -> Result<(), StoreFailure> {
        forward!(self, log_access_batch(recs))
    }

    async fn upgrade_with(
        &self,
        checksum: &str,
        opts: fhir_sqlite_store::UpgradeOpts,
    ) -> Result<fhir_sqlite_store::UpgradeReport, StoreFailure> {
        forward!(self, upgrade_with(checksum, opts))
    }

    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreFailure> {
        forward!(self, installed_checksum())
    }

    /// The map the installed schema records, as JSON so that any backend's
    /// type compares with the mounted one.
    async fn installed_map(&self) -> Result<Option<serde_json::Value>, String> {
        macro_rules! recorded {
            ($store:expr) => {
                $store
                    .installed_map()
                    .await
                    .map_err(|e| e.to_string())?
                    .map(|m| serde_json::to_value(&m))
            };
        }
        let value = match self {
            Self::Sqlite(s) => recorded!(s),
            Self::Postgres(s, _) => recorded!(s),
            Self::MySql(s, _) => recorded!(s),
            Self::MariaDb(s, _) => recorded!(s),
            Self::MsSql(s, _) => recorded!(s),
            Self::Oracle(s, _) => recorded!(s),
        };
        value.transpose().map_err(|e| e.to_string())
    }

    /// Lightweight database reachability probe for `/ready`.
    pub async fn ping(&self) -> Result<(), StoreFailure> {
        forward!(self, ping())
    }

    /// Disclosure-log length — test observability, every backend.
    pub async fn access_log_len(&self) -> Result<i64, StoreFailure> {
        forward!(self, access_log_len())
    }
}

pub struct Versions {
    inner: std::collections::BTreeMap<String, AnyStore>,
}

impl Versions {
    /// The store for one FHIR version, or `None` if it is not mounted.
    #[must_use]
    pub fn get(&self, version: &str) -> Option<&AnyStore> {
        self.inner.get(version)
    }

    /// Which versions are mounted, in order.
    #[must_use]
    pub fn mounted(&self) -> Vec<&str> {
        self.inner.keys().map(String::as_str).collect()
    }

    /// Iterate over every mounted `(version, store)` pair.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &AnyStore)> {
        self.inner.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// Which backend to open, resolved from configuration by the caller.
#[non_exhaustive]
pub enum BackendConfig<'a> {
    Sqlite {
        db_path: &'a str,
        assets_dir: &'a str,
    },
    Postgres {
        /// A `tokio_postgres` connection string (`host=… user=…` or a URL).
        /// TLS policy comes from `PGSSLMODE`, exactly as the store documents
        /// (`O10.7`).
        dsn: &'a str,
        assets_dir: &'a str,
    },
    MySql {
        /// `mysql://user:password@host/`. TLS policy comes from
        /// `FHIR_MYSQL_SSL_MODE` and is verifying by default (`O10.7`).
        dsn: &'a str,
        assets_dir: &'a str,
    },
    MariaDb {
        /// As for MySQL, with `FHIR_MARIADB_SSL_MODE`.
        dsn: &'a str,
        assets_dir: &'a str,
    },
    MsSql {
        /// An ADO connection string that names a database.
        dsn: &'a str,
        assets_dir: &'a str,
    },
    Oracle {
        /// `host:port/service`, or a TNS alias.
        connect: &'a str,
        /// The versions to serve, each with the password of the user that is its
        /// schema: `R3`, `R4`, `R5` (`M14.5`).
        passwords: &'a [(&'a str, String)],
        assets_dir: &'a str,
    },
}

impl BackendConfig<'_> {
    /// The engine as its port and its map assets are named.
    fn engine(&self) -> &'static str {
        match self {
            Self::Sqlite { .. } => "sqlite",
            Self::Postgres { .. } => "postgresql",
            Self::MySql { .. } => "mysql",
            Self::MariaDb { .. } => "mariadb",
            Self::MsSql { .. } => "mssql",
            Self::Oracle { .. } => "oracle",
        }
    }

    pub(crate) fn assets_dir(&self) -> &str {
        match self {
            Self::Sqlite { assets_dir, .. }
            | Self::Postgres { assets_dir, .. }
            | Self::MySql { assets_dir, .. }
            | Self::MariaDb { assets_dir, .. }
            | Self::MsSql { assets_dir, .. }
            | Self::Oracle { assets_dir, .. } => assets_dir,
        }
    }
}

/// `SV1.2a`: the file name picks the URL, so the map inside must be for that
/// release. Otherwise `/r4` serves whatever the file really describes.
fn check_release(map: &RelMap, version: &str, asset: &std::path::Path) -> Result<(), String> {
    let major = map.fhir_version.split('.').next().unwrap_or_default();
    if map.schema == version && version.strip_prefix('r') == Some(major) {
        return Ok(());
    }
    Err(format!(
        "{}: the file name says {version}, but it maps FHIR {} into schema {}",
        asset.display(),
        map.fhir_version,
        map.schema
    ))
}

/// Owned backend configuration resolved from environment variables or `*_FILE`
/// secret mounts, shared by `fhir_axum-cli` and `fhir_axum-init`.
#[derive(Debug, Clone)]
pub enum BackendSettings {
    Sqlite {
        db_path: String,
        assets_dir: String,
    },
    Postgres {
        dsn: String,
        assets_dir: String,
    },
    MySql {
        dsn: String,
        assets_dir: String,
    },
    MariaDb {
        dsn: String,
        assets_dir: String,
    },
    MsSql {
        dsn: String,
        assets_dir: String,
    },
    Oracle {
        connect: String,
        passwords: Vec<(&'static str, String)>,
        assets_dir: String,
    },
}

impl BackendSettings {
    /// Read backend settings from the environment and optional `*_FILE` mounts.
    ///
    /// # Errors
    ///
    /// Returns an error for unknown backends, missing required settings, or
    /// unreadable/permissive secret files.
    pub fn from_env() -> Result<Self, String> {
        let db = crate::config::env_or("FHIR_AXUM_DB", "fhir.sqlite")?;
        let assets = crate::config::env_or("FHIR_AXUM_ASSETS", "assets")?;
        let backend = crate::config::env_or("FHIR_AXUM_BACKEND", "sqlite")?;
        let needed = |name: &str, secret: bool| {
            crate::config::env_or_file(name, secret)?.ok_or_else(|| {
                if secret {
                    format!("FHIR_AXUM_BACKEND={backend} needs {name} (or {name}_FILE)")
                } else {
                    format!("FHIR_AXUM_BACKEND={backend} needs {name}")
                }
            })
        };
        match backend.as_str() {
            "sqlite" => Ok(Self::Sqlite {
                db_path: db,
                assets_dir: assets,
            }),
            "postgresql" => Ok(Self::Postgres {
                dsn: needed("FHIR_AXUM_PG_DSN", true)?,
                assets_dir: assets,
            }),
            "mysql" => Ok(Self::MySql {
                dsn: needed("FHIR_AXUM_MYSQL_DSN", true)?,
                assets_dir: assets,
            }),
            "mariadb" => Ok(Self::MariaDb {
                dsn: needed("FHIR_AXUM_MARIADB_DSN", true)?,
                assets_dir: assets,
            }),
            "mssql" => Ok(Self::MsSql {
                dsn: needed("FHIR_AXUM_MSSQL_DSN", true)?,
                assets_dir: assets,
            }),
            "oracle" => Ok(Self::Oracle {
                connect: needed("FHIR_AXUM_ORACLE_CONNECT", false)?,
                passwords: crate::config::oracle_passwords()?,
                assets_dir: assets,
            }),
            other => Err(format!(
                "unknown FHIR_AXUM_BACKEND {other:?} \
                 (sqlite | postgresql | mysql | mariadb | mssql | oracle)"
            )),
        }
    }

    /// Borrow as [`BackendConfig`].
    #[must_use]
    pub fn as_config(&self) -> BackendConfig<'_> {
        match self {
            Self::Sqlite {
                db_path,
                assets_dir,
            } => BackendConfig::Sqlite {
                db_path,
                assets_dir,
            },
            Self::Postgres { dsn, assets_dir } => BackendConfig::Postgres { dsn, assets_dir },
            Self::MySql { dsn, assets_dir } => BackendConfig::MySql { dsn, assets_dir },
            Self::MariaDb { dsn, assets_dir } => BackendConfig::MariaDb { dsn, assets_dir },
            Self::MsSql { dsn, assets_dir } => BackendConfig::MsSql { dsn, assets_dir },
            Self::Oracle {
                connect,
                passwords,
                assets_dir,
            } => BackendConfig::Oracle {
                connect,
                passwords,
                assets_dir,
            },
        }
    }

    /// The engine name as used by its port and map asset filenames.
    #[must_use]
    pub fn engine(&self) -> &'static str {
        self.as_config().engine()
    }
}

/// Deterministic SHA-256 hex digest of compressed relational map asset bytes,
/// used as the schema `map_checksum` when `fhir_axum-init` installs a schema.
fn map_bytes_checksum(bytes: &[u8]) -> String {
    let (digest, _) = fhir_sqlite_store::chain::link(None, None, bytes);
    fhir_sqlite_store::chain::hex_encode(&digest)
}

/// Initialize the requested FHIR version schemas (`r3`, `r4`, `r5`) idempotently.
///
/// For each requested version, loads `fhir-<engine>-relmap-<version>.json.gz`
/// from `cfg.assets_dir()`, verifies it matches the requested release (`SV1.2a`),
/// and either installs it or confirms an already-installed schema matches the
/// same checksum. Returns `(version, checksum, created)` per version.
///
/// # Errors
///
/// Returns an error if a version is unknown, its map asset is missing or
/// malformed, connection fails, or an existing schema carries a different
/// checksum.
pub async fn init_schemas(
    cfg: BackendConfig<'_>,
    requested: &[&str],
) -> Result<Vec<(String, String, bool)>, String> {
    let pg_cfg = match &cfg {
        BackendConfig::Postgres { dsn, .. } => dsn
            .parse::<tokio_postgres::Config>()
            .map_err(|e| format!("FHIR_AXUM_PG_DSN: {e}"))?,
        _ => tokio_postgres::Config::new(),
    };
    let mut results = Vec::with_capacity(requested.len());
    for &version in requested {
        if !matches!(version, "r3" | "r4" | "r5") {
            return Err(format!("unknown FHIR version {version:?} (r3 | r4 | r5)"));
        }
        let asset = std::path::Path::new(cfg.assets_dir())
            .join(format!("fhir-{}-relmap-{version}.json.gz", cfg.engine()));
        let unusable = |e| format!("{}: {e}", asset.display());
        let bytes =
            std::fs::read(&asset).map_err(|e| format!("reading {}: {e}", asset.display()))?;
        let mut map = RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
        check_release(&map, version, &asset)?;
        let checksum = map_bytes_checksum(&bytes);

        let created = match &cfg {
            BackendConfig::Sqlite { db_path, .. } => {
                let store = SqliteStore::open(db_path, Arc::new(map))
                    .await
                    .map_err(|e| format!("opening {db_path}: {e}"))?;
                store
                    .set_busy_timeout(SQLITE_BUSY_WAIT)
                    .await
                    .map_err(|e| format!("opening {db_path}: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
            BackendConfig::Postgres { .. } => {
                let own =
                    fhir_postgresql_map::model::RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
                let store = fhir_postgresql_store::Store::connect(pg_cfg.clone(), Arc::new(own))
                    .await
                    .map_err(|e| format!("connecting postgres: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
            BackendConfig::MySql { dsn, .. } => {
                let own = fhir_mysql_map::model::RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
                let store = fhir_mysql_store::mysql::MySqlStore::connect(dsn, Arc::new(own))
                    .await
                    .map_err(|e| format!("connecting mysql: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
            BackendConfig::MariaDb { dsn, .. } => {
                let own =
                    fhir_mariadb_map::model::RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
                let store = fhir_mariadb_store::mariadb::MariaDbStore::connect(dsn, Arc::new(own))
                    .await
                    .map_err(|e| format!("connecting mariadb: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
            BackendConfig::MsSql { dsn, .. } => {
                let own = fhir_mssql_map::model::RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
                let store = fhir_mssql_store::mssql::MsSqlStore::connect(dsn, Arc::new(own))
                    .await
                    .map_err(|e| format!("connecting mssql: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
            BackendConfig::Oracle {
                connect, passwords, ..
            } => {
                let Some((_, password)) = passwords.iter().find(|(v, _)| *v == version) else {
                    return Err(format!(
                        "FHIR_AXUM_ORACLE_{}_PASSWORD (or _FILE) is not set for {version}",
                        version.to_uppercase()
                    ));
                };
                let mut own =
                    fhir_oracle_map::model::RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
                own.schema = version.to_uppercase();
                map.schema.clone_from(&own.schema);
                let user = own.schema.clone();
                let store = fhir_oracle_store::oracle::OracleStore::connect(
                    &user,
                    password,
                    connect,
                    Arc::new(own),
                )
                .await
                .map_err(|e| format!("connecting oracle as {user}: {e}"))?;
                match store
                    .installed_checksum()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(existing) if existing == checksum => false,
                    Some(existing) => {
                        return Err(format!(
                            "{version}: installed schema checksum {existing} differs from asset checksum {checksum}; {HOW_TO_UPGRADE}"
                        ));
                    }
                    None => {
                        store
                            .init(&checksum)
                            .await
                            .map_err(|e| format!("initializing {version}: {e}"))?;
                        true
                    }
                }
            }
        };
        results.push((version.to_string(), checksum, created));
    }
    Ok(results)
}

/// Open `version`'s store with the map in `bytes`, or `None` for an Oracle
/// version that has no password.
async fn open_version(
    cfg: &BackendConfig<'_>,
    pg_cfg: &tokio_postgres::Config,
    version: &str,
    bytes: &[u8],
    mut map: RelMap,
) -> Result<Option<AnyStore>, String> {
    let unusable = |e| format!("version {version} map: {e}");
    // A chain key that cannot be used stops the boot (M3.16b). Both env vars
    // and `*_FILE` secret mounts are accepted for every backend.
    let store = match cfg {
        BackendConfig::Sqlite { db_path, .. } => {
            let keys = crate::config::chain_keys("FHIR_SQLITE")?;
            let store = SqliteStore::open(db_path, Arc::new(map))
                .await
                .map_err(|e| format!("opening {db_path}: {e}"))?
                .with_chain_keys(keys);
            store
                .set_busy_timeout(SQLITE_BUSY_WAIT)
                .await
                .map_err(|e| format!("opening {db_path}: {e}"))?;
            AnyStore::Sqlite(Arc::new(store))
        }
        BackendConfig::Postgres { .. } => {
            let keys = crate::config::chain_keys("FHIR_POSTGRESQL")?;
            let own = fhir_postgresql_map::model::RelMap::from_gz_bytes(bytes).map_err(unusable)?;
            let store = fhir_postgresql_store::Store::connect(pg_cfg.clone(), Arc::new(own))
                .await
                .map_err(|e| format!("connecting postgres: {e}"))?
                .with_chain_keys(keys);
            AnyStore::Postgres(Arc::new(store), Arc::new(map))
        }
        BackendConfig::MySql { dsn, .. } => {
            let keys = crate::config::chain_keys("FHIR_MYSQL")?;
            let own = fhir_mysql_map::model::RelMap::from_gz_bytes(bytes).map_err(unusable)?;
            let store = fhir_mysql_store::mysql::MySqlStore::connect(dsn, Arc::new(own))
                .await
                .map_err(|e| format!("connecting mysql: {e}"))?
                .with_chain_keys(keys);
            AnyStore::MySql(Arc::new(store), Arc::new(map))
        }
        BackendConfig::MariaDb { dsn, .. } => {
            let keys = crate::config::chain_keys("FHIR_MARIADB")?;
            let own = fhir_mariadb_map::model::RelMap::from_gz_bytes(bytes).map_err(unusable)?;
            let store = fhir_mariadb_store::mariadb::MariaDbStore::connect(dsn, Arc::new(own))
                .await
                .map_err(|e| format!("connecting mariadb: {e}"))?
                .with_chain_keys(keys);
            AnyStore::MariaDb(Arc::new(store), Arc::new(map))
        }
        BackendConfig::MsSql { dsn, .. } => {
            let keys = crate::config::chain_keys("FHIR_MSSQL")?;
            let own = fhir_mssql_map::model::RelMap::from_gz_bytes(bytes).map_err(unusable)?;
            let store = fhir_mssql_store::mssql::MsSqlStore::connect(dsn, Arc::new(own))
                .await
                .map_err(|e| format!("connecting mssql: {e}"))?
                .with_chain_keys(keys);
            AnyStore::MsSql(Arc::new(store), Arc::new(map))
        }
        BackendConfig::Oracle {
            connect, passwords, ..
        } => {
            tracing::warn!(
                version,
                "the Oracle connection is encrypted only if the connect string or \
                 sqlnet.ora says so (M14.22)"
            );
            let Some((_, password)) = passwords.iter().find(|(v, _)| *v == version) else {
                tracing::info!(version, "no Oracle password is set; not mounting");
                return Ok(None);
            };
            let keys = crate::config::chain_keys("FHIR_ORACLE")?;
            let mut own = fhir_oracle_map::model::RelMap::from_gz_bytes(bytes).map_err(unusable)?;
            // The schema is the user, and Oracle names users in capitals (M14.5).
            own.schema = version.to_uppercase();
            map.schema.clone_from(&own.schema);
            let user = own.schema.clone();
            let store = fhir_oracle_store::oracle::OracleStore::connect(
                &user,
                password,
                connect,
                Arc::new(own),
            )
            .await
            .map_err(|e| format!("connecting oracle as {user}: {e}"))?
            .with_chain_keys(keys);
            AnyStore::Oracle(Arc::new(store), Arc::new(map))
        }
    };
    Ok(Some(store))
}

/// What a schema made from another map needs (`SV1.2b`).
const HOW_TO_UPGRADE: &str = "back up the database, then run `fhir_axum-cli upgrade`";

/// Move installed schemas to the maps in the asset directory (`SV1.2b`), with
/// the store's `upgrade`: the versions in `requested`, or, when that is empty,
/// every installed version that has a map there. `done` is told of each as it
/// ends, so that a later failure does not hide what has already changed.
///
/// # Errors
///
/// A version that was asked for and cannot be upgraded, a change the store
/// refuses without the option that permits it, or nothing to upgrade.
pub async fn upgrade_schemas(
    cfg: BackendConfig<'_>,
    requested: &[&str],
    opts: fhir_sqlite_store::UpgradeOpts,
    mut done: impl FnMut(&str, &fhir_sqlite_store::UpgradeReport),
) -> Result<(), String> {
    let pg_cfg = match &cfg {
        BackendConfig::Postgres { dsn, .. } => dsn
            .parse::<tokio_postgres::Config>()
            .map_err(|e| format!("FHIR_AXUM_PG_DSN: {e}"))?,
        _ => tokio_postgres::Config::new(),
    };
    // Opening a SQLite file that is not there would make an empty one.
    if let BackendConfig::Sqlite { db_path, .. } = &cfg {
        if !std::path::Path::new(db_path).is_file() {
            return Err(format!("FHIR_AXUM_DB: there is no database at {db_path:?}"));
        }
    }
    let named = !requested.is_empty();
    let versions = if named {
        requested
    } else {
        &["r3", "r4", "r5"][..]
    };
    let mut upgraded = false;
    for &version in versions {
        if !matches!(version, "r3" | "r4" | "r5") {
            return Err(format!("unknown FHIR version {version:?} (r3 | r4 | r5)"));
        }
        let asset = std::path::Path::new(cfg.assets_dir())
            .join(format!("fhir-{}-relmap-{version}.json.gz", cfg.engine()));
        let bytes = match std::fs::read(&asset) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !named => continue,
            Err(e) => return Err(format!("reading {}: {e}", asset.display())),
        };
        let map = RelMap::from_gz_bytes(&bytes).map_err(|e| format!("{}: {e}", asset.display()))?;
        check_release(&map, version, &asset)?;
        let failed = |what: &str| format!("{version}: {what}");
        let store = open_version(&cfg, &pg_cfg, version, &bytes, map).await?;
        let installed = match &store {
            Some(store) => store
                .installed_checksum()
                .await
                .map_err(|e| failed(&e.to_string()))?
                .is_some(),
            None => false,
        };
        let Some(store) = store.filter(|_| installed) else {
            if named {
                return Err(failed(
                    "no installed schema can be opened, so nothing to upgrade",
                ));
            }
            continue;
        };
        let report = store
            .upgrade_with(&map_bytes_checksum(&bytes), opts)
            .await
            .map_err(|e| failed(&e.to_string()))?;
        upgraded = true;
        done(version, &report);
    }
    if upgraded {
        Ok(())
    } else {
        Err("no installed schema was found to upgrade".to_string())
    }
}

/// Open every installed version the configured backend holds.
///
/// A version is mounted only when its schema is actually installed
/// (`installed_checksum` returns `Some`). An empty database would otherwise
/// advertise a CapabilityStatement for resources that cannot be read — a
/// server lying about what it can do is worse than one that admits it serves
/// nothing.
pub async fn init(cfg: BackendConfig<'_>) -> Result<&'static Versions, String> {
    if let Some(v) = STORES.get() {
        return Ok(v);
    }
    // First, so that a DSN that cannot be used is refused with no map present too.
    let pg_cfg = match &cfg {
        BackendConfig::Postgres { dsn, .. } => dsn
            .parse::<tokio_postgres::Config>()
            .map_err(|e| format!("FHIR_AXUM_PG_DSN: {e}"))?,
        _ => tokio_postgres::Config::new(),
    };
    let mut inner = std::collections::BTreeMap::new();
    for version in ["r3", "r4", "r5"] {
        let asset = std::path::Path::new(cfg.assets_dir())
            .join(format!("fhir-{}-relmap-{version}.json.gz", cfg.engine()));
        let unusable = |e| format!("{}: {e}", asset.display());
        let bytes = match std::fs::read(&asset) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("reading {}: {e}", asset.display())),
        };
        // Any port's map parses as the sqlite one (X15.1): this is the copy
        // `AnyStore::map` serves.
        let map = RelMap::from_gz_bytes(&bytes).map_err(unusable)?;
        check_release(&map, version, &asset)?;
        let Some(store) = open_version(&cfg, &pg_cfg, version, &bytes, map).await? else {
            continue;
        };
        match store.installed_checksum().await {
            Ok(Some(_)) => {
                // `SV1.2a`: the schema must be the one this map describes.
                match store
                    .installed_map()
                    .await
                    .map_err(|e| format!("probing {version}: {e}"))?
                {
                    Some(installed) => {
                        let mounted = serde_json::to_value(store.map())
                            .map_err(|e| format!("probing {version}: {e}"))?;
                        if installed != mounted {
                            return Err(format!(
                                "{version}: the installed schema was generated from a different \
                                 map than the one in FHIR_AXUM_ASSETS; {HOW_TO_UPGRADE}, or point \
                                 at the assets it was installed from"
                            ));
                        }
                    }
                    None => tracing::warn!(
                        version,
                        "the installed schema records no map, so it cannot be checked"
                    ),
                }
                // L13: a stopped upgrade, or an older fold, hides rows from search.
                store
                    .search_ready()
                    .await
                    .map_err(|e| format!("{version}: {e}"))?;
                match store.chain_key_id() {
                    Some(key_id) => tracing::info!(version, %key_id, "history is signed"),
                    None => tracing::warn!(
                        version,
                        "no chain key is set: history is unsigned, so whoever can write the \
                         database can rewrite it unnoticed (M3.16b)"
                    ),
                }
                inner.insert(version.to_string(), store);
            }
            Ok(None) => tracing::info!(version, "schema not installed; not mounting"),
            Err(e) => return Err(format!("probing {version}: {e}")),
        }
    }
    Ok(STORES.get_or_init(|| Versions { inner }))
}

/// The mounted versions, or `None` before [`init`] has run.
#[must_use]
pub fn versions() -> Option<&'static Versions> {
    STORES.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_failure_display_and_conversions_cover_all_variants() {
        assert!(StoreFailure::Unsupported("x".into())
            .to_string()
            .contains("unsupported"));
        assert!(StoreFailure::Conflict {
            expected: 1,
            found: 2
        }
        .to_string()
        .contains("version conflict"));
        assert!(StoreFailure::Invalid {
            path: "a".into(),
            msg: "b".into()
        }
        .to_string()
        .contains("a: b"));
        assert!(StoreFailure::Unavailable("down".into())
            .to_string()
            .contains("store unavailable"));
        assert_eq!(StoreFailure::Other("oops".into()).to_string(), "oops");

        // SQLite StoreError -> StoreFailure
        assert!(matches!(
            StoreFailure::from(fhir_sqlite_store::StoreError::Unsupported("u".into())),
            StoreFailure::Unsupported(_)
        ));
        assert!(matches!(
            StoreFailure::from(fhir_sqlite_store::StoreError::Conflict {
                expected: 1,
                found: 2
            }),
            StoreFailure::Conflict { .. }
        ));
        assert!(matches!(
            StoreFailure::from(fhir_sqlite_store::StoreError::Shred(
                fhir_sqlite_map::ShredError::at("p", "m")
            )),
            StoreFailure::Invalid { .. }
        ));
        assert!(matches!(
            StoreFailure::from(fhir_sqlite_store::StoreError::Shred(
                fhir_sqlite_map::ShredError::integrity("bad")
            )),
            StoreFailure::Other(_)
        ));

        // The other ports, whose errors are alike.
        macro_rules! told_apart {
            ($store:ident, $map:ident) => {{
                use $store::StoreError as E;
                let of = |e: E| StoreFailure::from(e);
                assert!(matches!(
                    of(E::Unsupported("u".into())),
                    StoreFailure::Unsupported(_)
                ));
                assert!(matches!(
                    of(E::Conflict {
                        expected: 1,
                        found: 2
                    }),
                    StoreFailure::Conflict {
                        expected: 1,
                        found: 2
                    }
                ));
                assert!(matches!(
                    of(E::Shred($map::ShredError::at("p", "m"))),
                    StoreFailure::Invalid { .. }
                ));
                assert!(matches!(
                    of(E::Shred($map::ShredError::integrity("bad"))),
                    StoreFailure::Other(_)
                ));
            }};
        }
        told_apart!(fhir_postgresql_store, fhir_postgresql_map);
        told_apart!(fhir_mysql_store, fhir_mysql_map);
        told_apart!(fhir_mariadb_store, fhir_mariadb_map);
        told_apart!(fhir_mssql_store, fhir_mssql_map);
        told_apart!(fhir_oracle_store, fhir_oracle_map);

        // `SV2.4`: a server that is away is a `503`; one that refuses is not.
        macro_rules! away {
            ($store:ident) => {{
                use $store::StoreError as E;
                let of = |e: E| StoreFailure::from(e);
                assert!(matches!(
                    of(E::Pool("gone".into())),
                    StoreFailure::Unavailable(_)
                ));
                assert!(matches!(of(E::Db("no".into())), StoreFailure::Other(_)));
            }};
        }
        away!(fhir_mysql_store);
        away!(fhir_mariadb_store);
        away!(fhir_mssql_store);
        away!(fhir_oracle_store);
    }

    /// How a connection fails when the server answers its first message with this
    /// SQLSTATE, or closes it (`None`). A stand-in for a server in trouble.
    async fn refused_by_postgres(code: Option<&'static str>) -> StoreFailure {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().expect("accept");
            let mut start_message = [0u8; 1024];
            assert!(client.read(&mut start_message).expect("read") > 0);
            if let Some(code) = code {
                let fields = format!("SFATAL\0VFATAL\0C{code}\0Mrefused\0\0");
                let length = u32::try_from(fields.len() + 4).expect("short");
                client.write_all(b"E").expect("write");
                client.write_all(&length.to_be_bytes()).expect("write");
                client.write_all(fields.as_bytes()).expect("write");
            }
        });
        let dsn = format!("host=127.0.0.1 port={port} user=u dbname=d");
        let refused = tokio_postgres::connect(&dsn, tokio_postgres::NoTls).await;
        server.join().expect("server");
        let e = refused.err().expect("refused");
        assert_eq!(e.code().map(|c| c.code()), code);
        StoreFailure::from(fhir_postgresql_store::StoreError::Pg(e))
    }

    /// `SV2.4`: a server that is away, closing or full is a `503`, to be tried
    /// again; what a retry cannot cure is not.
    #[tokio::test]
    async fn postgres_being_away_is_told_from_postgres_refusing() {
        for away in [
            None,
            Some("08006"),
            Some("53300"),
            Some("57P01"),
            Some("57P03"),
        ] {
            let failure = refused_by_postgres(away).await;
            assert!(matches!(failure, StoreFailure::Unavailable(_)), "{away:?}");
        }
        for lasting in ["57014", "42P01", "28P01"] {
            let failure = refused_by_postgres(Some(lasting)).await;
            assert!(matches!(failure, StoreFailure::Other(_)), "{lasting}");
        }
    }

    /// An unusable PostgreSQL stops the start, and the password is not repeated.
    #[tokio::test]
    async fn an_unusable_postgres_stops_the_start() {
        let dir = std::env::temp_dir().join(format!("fhir-axum-pg-away-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let start = |dsn: String| {
            let assets_dir = dir.to_str().unwrap();
            async move {
                let cfg = BackendConfig::Postgres {
                    dsn: &dsn,
                    assets_dir,
                };
                let err = init(cfg).await.err().expect("refused");
                assert!(!err.contains("s3cret"), "{err}");
                err
            }
        };
        let err = start("port=none password=s3cret".into()).await;
        assert!(err.starts_with("FHIR_AXUM_PG_DSN: "), "{err}");

        let gz = dir.join("fhir-postgresql-relmap-r5.json.gz");
        std::fs::write(&gz, b"not-gzip-bytes").unwrap();
        let err = start("host=127.0.0.1".into()).await;
        assert!(err.contains("fhir-postgresql-relmap-r5.json.gz"), "{err}");

        let map = fhir_postgresql_map::model::RelMap::bundled("r5").unwrap();
        std::fs::write(&gz, map.to_gz_bytes().unwrap()).unwrap();
        // A port nothing listens on: bound once, and closed again.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let dsn = format!("host=127.0.0.1 port={port} user=u password=s3cret dbname=d");
        let err = start(dsn).await;
        assert!(err.starts_with("probing r5: store unavailable"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An engine that cannot be used stops the start, and the password is not
    /// repeated.
    #[tokio::test]
    async fn an_unusable_server_stops_the_start() {
        use BackendConfig as C;
        let dir = std::env::temp_dir().join(format!("fhir-axum-away-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut map = RelMap::bundled("r5").unwrap();
        map.resources.retain(|name, _| name == "Patient");
        let map = map.to_gz_bytes().unwrap();
        for engine in ["mysql", "mariadb", "mssql", "oracle"] {
            std::fs::write(dir.join(format!("fhir-{engine}-relmap-r5.json.gz")), &map).unwrap();
        }
        let assets_dir = dir.to_str().unwrap();
        // A port nothing listens on: bound once, and closed again.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let url = format!("mysql://u:s3cret@127.0.0.1:{port}/");
        let ado = format!("server=tcp:127.0.0.1,{port};user=u;password=s3cret;database=d");
        let mut refused = vec![
            (
                "connecting mysql: ",
                C::MySql {
                    dsn: &url,
                    assets_dir,
                },
            ),
            (
                "connecting mariadb: ",
                C::MariaDb {
                    dsn: &url,
                    assets_dir,
                },
            ),
            (
                "connecting mssql: ",
                C::MsSql {
                    dsn: &ado,
                    assets_dir,
                },
            ),
        ];
        for dsn in ["mysql://u:s3cret@h:none/", "s3cret"] {
            refused.push((
                "connecting mysql: mysql: bad DSN",
                C::MySql { dsn, assets_dir },
            ));
            refused.push((
                "connecting mariadb: mariadb: bad DSN",
                C::MariaDb { dsn, assets_dir },
            ));
        }
        let dsn = "server=tcp:127.0.0.1,none;password=s3cret";
        refused.push(("connecting mssql: bad DSN", C::MsSql { dsn, assets_dir }));
        // Without the Oracle client library this fails too, and as early.
        let passwords = [("r5", "s3cret".to_string())];
        let connect = format!("127.0.0.1:{port}/none");
        refused.push((
            "connecting oracle as R5: ",
            C::Oracle {
                connect: &connect,
                passwords: &passwords,
                assets_dir,
            },
        ));
        for (start, cfg) in refused {
            let err = init(cfg).await.err().expect("refused");
            assert!(err.starts_with(start), "{start}: {err}");
            assert!(!err.contains("s3cret"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_surfaces_corrupt_asset_and_unreadable_asset_errors() {
        let dir = std::env::temp_dir().join(format!("fhir-axum-store-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");

        // Corrupt gzip file -> decode error (does not populate STORES).
        let bad_gz = dir.join("fhir-sqlite-relmap-r5.json.gz");
        std::fs::write(&bad_gz, b"not-gzip-bytes").unwrap();
        let err = init(BackendConfig::Sqlite {
            db_path: db.to_str().unwrap(),
            assets_dir: dir.to_str().unwrap(),
        })
        .await
        .err()
        .expect("corrupt gz should fail");
        assert!(err.contains("fhir-sqlite-relmap-r5.json.gz"), "{err}");

        // Asset path is a directory -> read error (not NotFound).
        let _ = std::fs::remove_file(&bad_gz);
        std::fs::create_dir_all(&bad_gz).unwrap();
        let err = init(BackendConfig::Sqlite {
            db_path: db.to_str().unwrap(),
            assets_dir: dir.to_str().unwrap(),
        })
        .await
        .err()
        .expect("dir asset should fail");
        assert!(err.contains("reading "), "{err}");

        // Valid asset but unopenable db path (directory) -> opening error.
        let _ = std::fs::remove_dir_all(&bad_gz);
        let r5_gz = fhir_sqlite_map::model::RelMap::bundled("r5")
            .unwrap()
            .to_gz_bytes()
            .unwrap();
        std::fs::write(&bad_gz, r5_gz).unwrap();
        let db_dir = dir.join("is-a-dir");
        std::fs::create_dir_all(&db_dir).unwrap();
        let err = init(BackendConfig::Sqlite {
            db_path: db_dir.to_str().unwrap(),
            assets_dir: dir.to_str().unwrap(),
        })
        .await
        .err()
        .expect("db dir should fail");
        assert!(err.contains("opening "), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
