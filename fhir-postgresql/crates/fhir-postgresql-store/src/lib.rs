//! fhir-postgresql-store: the PostgreSQL layer. Applies generated DDL, writes
//! shredded resources transactionally with history, and reads rows back for
//! reconstruction.
//!
//! Values cross the wire as text with explicit casts (`($n::text)::numeric`),
//! which keeps the lexical fidelity `M3.6`/`R4.2` require — decimal scale and
//! partial dates — intact in both directions.
//!
//! # Trademarks
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.
// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]

/// The tamper-evident audit chain, shared by every port (`M3.16`).
pub use fhir_store::chain;

/// The engine-agnostic value types, shared by every port.
///
/// Re-exported rather than redefined: these were duplicated in all six ports
/// until **F-45**, and a re-export means a caller written against one port
/// compiles against another without a conversion.
pub use fhir_store::{
    AccessRecord, Audit, ChainBreak, CondCreate, CondDelete, Got, HistEntry, PurgeReport,
    PutOutcome, ResourceStatus, SearchOutcome, TxOp, TxOutcome, UpgradeOpts, UpgradeReport,
};
pub mod search;
mod storable;

use std::collections::BTreeSet;
use std::sync::Arc;

use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use fhir_postgresql_map::fold::{FOLD_VERSION, fold, stale_fold_marker};
use fhir_postgresql_map::model::{ColTy, RelMap, ResourceMap, TableKind};
use fhir_postgresql_map::reconstruct::{InRow, ReconIn, reconstruct};
use fhir_postgresql_map::shred::{DeepRow, ExtRow, ShredOut, SqlVal};
use fhir_postgresql_map::value::LeafVal;
use serde_json::Value;
use thiserror::Error;
use tokio_postgres::NoTls;
use tokio_postgres::types::ToSql;

/// Spec P6.3: `_count` is at most 1000; a history page holds no more entries.
const MAX_HISTORY_PAGE: i64 = 1000;

#[derive(Debug, Error)]
pub enum StoreError {
    /// A database failure.
    ///
    /// Displayed through `pg_detail` rather than as `{0}`:
    /// `tokio_postgres::Error`'s own `Display` is the bare string
    /// `"db error"`, and everything an operator needs — the SQLSTATE, the
    /// message, the hint — hangs off `source()`. Logging the outer error
    /// alone throws away the entire diagnosis.
    #[error("postgres: {}", pg_detail(.0))]
    Pg(#[from] tokio_postgres::Error),
    #[error("pool: {0}")]
    Pool(String),
    #[error("shred: {0}")]
    Shred(#[from] fhir_postgresql_map::ShredError),
    /// Optimistic-concurrency failure: the caller's expected version does
    /// not match the stored one (HTTP 412 at the API layer).
    #[error("version conflict: expected {expected}, found {found}")]
    Conflict { expected: i64, found: i64 },
    /// A client-safe rejection: the request asked for something this server
    /// does not do, described in terms of the request itself (a parameter
    /// name, a modifier, a sort key). Safe to return verbatim — it names
    /// what the caller sent, never what is stored (spec A7.11).
    #[error("{0}")]
    Unsupported(String),
    /// An internal failure. The text is diagnostics for the operator and may
    /// mention schema or values, so it belongs in the log behind an incident
    /// id, never in a response body.
    #[error("{0}")]
    Other(String),
}

/// The useful half of a `tokio_postgres::Error`: SQLSTATE, message, and hint
/// from the `DbError` behind `source()`.
///
/// This text is for logs, never for a response body (spec A7.11) — it can
/// name schema objects and, in a constraint violation, values.
fn pg_detail(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => {
            let mut out = format!("[{}] {}", db.code().code(), db.message());
            if let Some(d) = db.detail() {
                out.push_str(&format!(" — {d}"));
            }
            if let Some(h) = db.hint() {
                out.push_str(&format!(" (hint: {h})"));
            }
            out
        }
        // Transport, TLS, and protocol failures have no DbError; walk the
        // chain so the cause is not lost either.
        None => {
            let mut out = e.to_string();
            let mut src = std::error::Error::source(e);
            while let Some(s) = src {
                out.push_str(&format!(": {s}"));
                src = s.source();
            }
            out
        }
    }
}

impl From<deadpool_postgres::PoolError> for StoreError {
    fn from(e: deadpool_postgres::PoolError) -> Self {
        StoreError::Pool(e.to_string())
    }
}

/// Open the read snapshot every multi-statement read runs in (spec R4.5).
///
/// `REPEATABLE READ` gives all statements in the transaction one snapshot;
/// `READ ONLY` lets PostgreSQL skip taking an xid and makes the intent
/// unmistakable to anyone reading a `pg_stat_activity` dump.
async fn snapshot(
    client: &mut deadpool_postgres::Client,
) -> Result<deadpool_postgres::Transaction<'_>, StoreError> {
    client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(StoreError::Pg)
}

/// Where a resource's chain ends, and the time its next version gets.
struct ChainTip {
    version: Option<i64>,
    sha256: Option<Vec<u8>>,
    sha3: Option<Vec<u8>>,
    /// UTC, as the pre-image spells it (`YYYY-MM-DD HH24:MI:SS.US`).
    ///
    /// Rendered with an explicit format rather than `::text`: the default
    /// follows the session's TimeZone, so a verifier in another zone would
    /// recompute different bytes and report every row as broken.
    stamp: String,
}

impl ChainTip {
    /// The stamp as input for a `timestamptz` column.
    fn stamp_input(&self) -> String {
        format!("{}+00", self.stamp)
    }
}

/// Read the tip of `id`'s chain. The caller holds the id's writer lock
/// (`Store::lock_current`, H5.4b), so no version can be appended in between.
///
/// The stamp is `clock_timestamp()` and never earlier than the previous
/// version's (M14.17). `now()` is the transaction's start, which precedes the
/// wait for the lock: a writer that waited would commit a later version with
/// an earlier time, and a client polling with `_since` would never see it.
async fn chain_tip(
    tx: &tokio_postgres::Transaction<'_>,
    schema: &str,
    hist: &str,
    id: &str,
) -> Result<ChainTip, StoreError> {
    let row = tx
        .query_one(
            &format!(
                "SELECT prev.\"version_id\", prev.\"row_hash\", prev.\"row_hash_sha3\", \
                        to_char(greatest(clock_timestamp(), prev.\"last_updated\") \
                                AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') \
                 FROM (SELECT 1) one \
                 LEFT JOIN LATERAL ( \
                     SELECT h.\"version_id\", h.\"row_hash\", h.\"row_hash_sha3\", \
                            h.\"last_updated\" \
                     FROM \"{schema}\".\"{hist}\" h \
                     WHERE h.\"id\" = $1::text ORDER BY h.\"version_id\" DESC LIMIT 1 \
                 ) prev ON true"
            ),
            &[&id],
        )
        .await?;
    Ok(ChainTip {
        version: row.get(0),
        sha256: row.get(1),
        sha3: row.get(2),
        stamp: row.get(3),
    })
}

/// Append one history row with its audit envelope, hash links, and keyed
/// tag (spec M3.15, M3.16, M3.16a, M3.16b).
///
/// Digests are computed **here, not in SQL**. They are unkeyed over a public
/// pre-image, so a database that computes them holds everything needed to
/// forge them — and, more decisively, a MAC can only be introduced where the
/// database is not. See [`crate::chain`] for what each layer does and does
/// not buy.
#[allow(clippy::too_many_arguments)]
async fn append_history(
    tx: &tokio_postgres::Transaction<'_>,
    schema: &str,
    hist: &str,
    id: &str,
    version: i64,
    op: &str,
    resource_json: Option<&String>,
    audit: &Audit,
    keys: &crate::chain::KeyRing,
    tip: &ChainTip,
) -> Result<(), StoreError> {
    // The *stored* normalized form, not the submitted text: jsonb reorders
    // keys and rewrites number spellings, so hashing the input would make
    // every chain fail the moment it was checked against what was saved.
    //
    // That stored form is then canonicalized **in Rust** (`X15.2`, `M14.12`),
    // which is what audit F-07 was about. Until then the bytes signed were
    // whatever `jsonb::text` rendered — a form defined by a PostgreSQL version
    // rather than by this specification, and unverifiable by any other port.
    //
    // Writer and verifier both canonicalize the same stored bytes, so they
    // agree by construction rather than by both happening to call the same SQL
    // cast. This is what `M14.13` means by fixing the pre-image making the
    // column type stop mattering.
    let canon: Option<String> = match resource_json {
        None => None,
        Some(json) => {
            let stored: String = tx
                .query_one("SELECT (($1::text)::jsonb)::text", &[json])
                .await?
                .get(0);
            Some(canon_of(&stored))
        }
    };

    let pre = crate::chain::preimage(id, version, &tip.stamp, op, canon.as_deref(), audit.into());
    let (row_hash, row_hash_sha3) =
        crate::chain::link(tip.sha256.as_deref(), tip.sha3.as_deref(), &pre);
    let row_mac = keys
        .signing()
        .map(|k| crate::chain::mac(k, tip.sha256.as_deref(), &pre));

    tx.execute(
        &format!(
            "INSERT INTO \"{schema}\".\"{hist}\" \
               (\"id\", \"version_id\", \"last_updated\", \"op\", \"resource\", \
                \"actor\", \"actor_source\", \"client\", \"request_id\", \"reason\", \
                \"prev_hash\", \"row_hash\", \"prev_hash_sha3\", \"row_hash_sha3\", \
                \"row_mac\") \
             VALUES ($1::text, $2::bigint, ($3::text)::timestamptz, $4::text, \
                     ($5::text)::jsonb, \
                     $6::text, $7::text, $8::text, $9::text, $10::text, \
                     $11::bytea, $12::bytea, $13::bytea, $14::bytea, $15::text)"
        ),
        &[
            &id,
            &version,
            &tip.stamp_input(),
            &op,
            &resource_json,
            &audit.actor,
            &audit.actor_source,
            &audit.client,
            &audit.request_id,
            &audit.reason,
            &tip.sha256,
            &row_hash,
            &tip.sha3,
            &row_hash_sha3,
            &row_mac,
        ],
    )
    .await?;
    Ok(())
}

/// The canonical bytes the chain commits to, computed in Rust (`X15.2`).
///
/// Takes the resource **as stored** — PostgreSQL's `jsonb` rendering — and puts
/// it through the shared `canon::canonicalize`, the same function the other five
/// ports use. One function, called by both the writer and `verify_audit`, so
/// the two cannot drift into disagreeing about what was signed.
///
/// Text that does not parse as JSON is passed through unchanged rather than
/// panicking: it cannot have come from a `jsonb` column, so the only way to see
/// it is a column that is not what this code believes it to be — and a chain
/// break is the right report for that, not a crash in a verifier.
fn canon_of(stored: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(stored) {
        Ok(v) => fhir_postgresql_map::canon::canonicalize(&v),
        Err(_) => stored.to_string(),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    crate::chain::hex_encode(bytes)
}

/// The advisory-lock key for one set of conditional criteria.
///
/// Criteria are order-insensitive as far as FHIR is concerned, so they are
/// sorted before hashing: `identifier=x&name=y` and `name=y&identifier=x`
/// select the same resources and must contend for the same lock.
fn criteria_lock_key(schema: &str, rtype: &str, criteria: &[(String, String)]) -> i64 {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&(String, String)> = criteria.iter().collect();
    sorted.sort();
    let mut h = Sha256::new();
    h.update(schema.as_bytes());
    h.update([0]);
    h.update(rtype.as_bytes());
    for (k, v) in sorted {
        h.update([0]);
        h.update(k.as_bytes());
        h.update([1]);
        h.update(v.as_bytes());
    }
    let d = h.finalize();
    i64::from_be_bytes(d[..8].try_into().expect("32-byte digest"))
}

/// How many advisory-lock stripes resource ids are spread over. Bounded so that
/// a large transaction Bundle cannot fill the server's shared lock table; two
/// ids that share a stripe merely wait for each other.
const ID_LOCK_STRIPES: u32 = 1024;

/// The two-part advisory-lock key serializing writers of one resource id
/// (`H5.4b`). The two-integer key space is distinct from the single-`bigint`
/// one [`criteria_lock_key`] uses, so the two cannot collide.
fn id_lock_key(schema: &str, rtype: &str, id: &str) -> (i32, i32) {
    use sha2::{Digest, Sha256};
    let class = Sha256::digest(schema.as_bytes());
    let mut h = Sha256::new();
    h.update(rtype.as_bytes());
    h.update([0]);
    h.update(id.as_bytes());
    let d = h.finalize();
    let stripe = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % ID_LOCK_STRIPES;
    (
        i32::from_be_bytes([class[0], class[1], class[2], class[3]]),
        i32::try_from(stripe).expect("below the stripe count"),
    )
}

/// The advisory-lock key that admits one upgrade of a schema at a time.
fn upgrade_lock_key(schema: &str) -> i64 {
    criteria_lock_key(schema, "upgrade", &[])
}

fn add_column(schema: &str, table: &str, c: &fhir_postgresql_map::model::Column) -> String {
    format!(
        "ALTER TABLE \"{schema}\".\"{table}\" ADD COLUMN \"{}\" {}",
        c.name,
        fhir_postgresql_map::ddl::col_sql(c.ty)
    )
}

/// Hold the writer lock for `key` until the transaction ends.
async fn lock_key(tx: &tokio_postgres::Transaction<'_>, key: (i32, i32)) -> Result<(), StoreError> {
    tx.execute("SELECT pg_advisory_xact_lock($1, $2)", &[&key.0, &key.1])
        .await?;
    Ok(())
}

fn hist_entry(row: tokio_postgres::Row) -> Result<HistEntry, StoreError> {
    let op: String = row.get(2);
    let resource: Option<String> = row.get(3);
    Ok(HistEntry {
        version_id: row.get(0),
        last_updated: row.get(1),
        op: op.chars().next().unwrap_or('?'),
        resource: resource
            .map(|t| serde_json::from_str(&t).map_err(|e| StoreError::Other(e.to_string())))
            .transpose()?,
    })
}

/// What [`Store::check_history`] found.
struct CheckedHistory<'a> {
    breaks: Vec<ChainBreak>,
    counts: crate::chain::MacCounts,
    signatures: Vec<Signature<'a>>,
}

/// A counter-signature to append (M3.16d).
struct Signature<'a> {
    rtype: &'a str,
    id: String,
    version_id: i64,
    tag: String,
}

/// See [`Store::fold_state`].
struct FoldState {
    /// The marker that stale folded values contain, when there can be any.
    stale: Option<&'static str>,
    /// An upgrade recorded its map but has not finished filling `_norm`.
    pending: bool,
}

/// The tables, columns and indexes a schema really has. An interrupted upgrade
/// leaves it between two maps, so neither map says what exists (M14.29).
#[derive(Default)]
struct Catalogue {
    relations: std::collections::HashSet<String>,
    columns: std::collections::HashSet<(String, String)>,
}

impl Catalogue {
    async fn read(client: &tokio_postgres::Client, schema: &str) -> Result<Self, StoreError> {
        let mut found = Self::default();
        for row in client
            .query(
                "SELECT c.relname::text, a.attname::text \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_catalog.pg_attribute a \
                   ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'i')",
                &[&schema],
            )
            .await?
        {
            let relation: String = row.get(0);
            if let Some(column) = row.get::<_, Option<String>>(1) {
                found.columns.insert((relation.clone(), column));
            }
            found.relations.insert(relation);
        }
        Ok(found)
    }

    fn has(&self, relation: &str) -> bool {
        self.relations.contains(relation)
    }

    fn has_column(&self, table: &str, column: &str) -> bool {
        self.columns
            .contains(&(table.to_string(), column.to_string()))
    }
}

pub struct Store {
    pool: Pool,
    map: Arc<RelMap>,
    /// Keys for the tamper-evidence MAC (M3.16b). Loaded once, from the
    /// environment; never written to the database and never logged.
    keys: crate::chain::KeyRing,
}

/// How the connection to PostgreSQL is protected (spec O10.7).
///
/// The link between fhir-postgresql and its database carries whole resources — it is
/// exactly as sensitive as the link to the client, and until now it was
/// unconditionally plaintext.
///
/// fhir-postgresql deliberately deviates from libpq in one direction only: libpq's
/// `require` encrypts without validating the server certificate, which stops
/// a passive eavesdropper but not an active one. Here `require` validates.
/// `verify-ca` and `verify-full` are accepted as synonyms for it, because
/// rustls always checks the hostname — there is no "CA but not hostname"
/// mode to offer, and the stricter reading is the safe one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslPolicy {
    /// No TLS. Only appropriate for a loopback connection on a host where
    /// nothing else runs.
    Disable,
    /// Use TLS if the server offers it, and validate nothing. Does not survive
    /// an active attacker: a server that declines TLS gets a plaintext link,
    /// and one that offers a forged certificate gets an encrypted one to the
    /// attacker. This is libpq's default; it is **not** this port's.
    Prefer,
    /// Require TLS, and validate the server certificate and hostname.
    ///
    /// The default, because `O10.7` says a port MUST default to verifying and
    /// this connection carries PHI (**F-17**).
    ///
    /// It was `Prefer` until 2026-08-03, on the reasoning that changing it
    /// would break deployments relying on libpq-compatible behaviour. The
    /// database crates have never been published — `spec/publishing.md` records
    /// all eighteen names as still available — so there were no such
    /// deployments, and the objection was to a cost nobody was paying. Before a
    /// first release is the cheapest moment this could ever be changed.
    ///
    /// This is also stricter than libpq's `require`, which encrypts without
    /// validating anything; `verify-ca` and `verify-full` collapse into it
    /// too, erring toward the safe side (`M14.27`).
    #[default]
    Require,
}

impl SslPolicy {
    /// Parse a libpq `sslmode` value.
    ///
    /// # Errors
    /// Returns an error for a value libpq defines but fhir-postgresql does not
    /// implement, rather than silently choosing a weaker mode.
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "disable" => Ok(Self::Disable),
            "prefer" | "allow" => Ok(Self::Prefer),
            "require" | "verify-ca" | "verify-full" => Ok(Self::Require),
            other => Err(StoreError::Other(format!(
                "unknown sslmode {other:?}; expected disable, prefer, require, \
                 verify-ca, or verify-full"
            ))),
        }
    }

    /// The policy from `PGSSLMODE`, or the default.
    ///
    /// # Errors
    /// Propagates a malformed `PGSSLMODE`.
    pub fn from_env() -> Result<Self, StoreError> {
        match std::env::var("PGSSLMODE") {
            Ok(v) => Self::parse(&v),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()), // RCA-IN-3: absent only
            Err(std::env::VarError::NotUnicode(_)) => Err(StoreError::Other(
                "PGSSLMODE is set but is not valid UTF-8".into(),
            )),
        }
    }

    /// Whether this policy leaves PHI on the wire in the clear.
    #[must_use]
    pub fn is_encrypted(self) -> bool {
        self == Self::Require
    }
}

/// A string setting from the environment. Unset is `None` (`RCA-IN-3`); a
/// non-UTF-8 value is an error naming the variable (`RCA-IN-4`), never
/// treated as absent.
fn env_text(name: &str) -> Result<Option<String>, StoreError> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None), // RCA-IN-3: absent only
        Err(std::env::VarError::NotUnicode(_)) => Err(StoreError::Other(format!(
            "{name} is set but is not valid UTF-8"
        ))),
    }
}

/// A numeric setting from the environment. Unset or empty is `None`; anything
/// else must parse, so a typing mistake is not replaced by a default (M14.18a).
fn env_setting<T: std::str::FromStr>(name: &str) -> Result<Option<T>, StoreError> {
    let Some(raw) = std::env::var_os(name).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    raw.to_str()
        .and_then(|v| v.parse().ok())
        .map(Some)
        .ok_or_else(|| {
            StoreError::Other(format!(
                "{name}={} is not a usable value: expected a positive whole number in range",
                raw.display()
            ))
        })
}

/// Connection pool size, configurable rather than compiled in (spec O10.8).
///
/// An explicit value wins over `FHIR_POSTGRESQL_POOL_SIZE`, which wins over the
/// default: a flag the operator typed should not be silently overridden by an
/// environment variable they inherited.
fn pool_size(explicit: Option<usize>) -> Result<usize, StoreError> {
    if let Some(n) = explicit {
        return match n {
            0 => Err(StoreError::Other("a pool size of 0 serves nothing".into())),
            n => Ok(n),
        };
    }
    Ok(
        env_setting::<std::num::NonZeroUsize>("FHIR_POSTGRESQL_POOL_SIZE")?
            .map_or(16, std::num::NonZeroUsize::get),
    )
}

/// Trust anchors for the database connection: `PGSSLROOTCERT` when set,
/// otherwise the platform store.
fn root_store() -> Result<rustls::RootCertStore, StoreError> {
    let mut roots = rustls::RootCertStore::empty();
    if let Some(raw_path) = std::env::var_os("PGSSLROOTCERT") {
        let path = std::path::PathBuf::from(raw_path);
        let shown = path.display();
        // Parsed via rustls-pki-types rather than rustls-pemfile: the latter
        // is unmaintained (RUSTSEC-2025-0134) and was only ever a thin
        // wrapper over this same code.
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        let mut added = 0usize;
        for cert in CertificateDer::pem_file_iter(&path)
            .map_err(|e| StoreError::Other(format!("PGSSLROOTCERT {shown}: {e}")))?
        {
            let cert =
                cert.map_err(|e| StoreError::Other(format!("PGSSLROOTCERT {shown}: {e}")))?;
            roots
                .add(cert)
                .map_err(|e| StoreError::Other(format!("PGSSLROOTCERT {shown}: {e}")))?;
            added += 1;
        }
        if added == 0 {
            return Err(StoreError::Other(format!(
                "PGSSLROOTCERT {shown} contains no certificates"
            )));
        }
        return Ok(roots);
    }
    let native = rustls_native_certs::load_native_certs();
    if native.certs.is_empty() {
        let first = native.errors.first().map_or_else(
            || "no certificates found".to_string(),
            std::string::ToString::to_string,
        );
        return Err(StoreError::Other(format!(
            "no platform trust anchors for the database connection: {first}; \
             set PGSSLROOTCERT or sslmode=disable"
        )));
    }
    roots.add_parsable_certificates(native.certs);
    Ok(roots)
}

/// The TLS provider for the database connection: the one the application
/// installed process-wide, if any, and otherwise aws-lc-rs with its default
/// groups, whose first is the hybrid post-quantum `X25519MLKEM768`. No group
/// list is pinned here, and classical groups stay on offer, so an older server
/// still connects.
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
}

/// Build a tokio-postgres config from the standard PG* environment
/// variables, or parse an explicit DSN.
pub fn pg_config(dsn: Option<&str>) -> Result<tokio_postgres::Config, StoreError> {
    if let Some(dsn) = dsn {
        return dsn
            .parse::<tokio_postgres::Config>()
            .map_err(StoreError::Pg);
    }
    let mut cfg = tokio_postgres::Config::new();
    let user = match env_text("PGUSER")? {
        Some(u) => u,
        None => match env_text("USER")? {
            Some(u) => u,
            None => "postgres".to_string(), // RCA-IN-3: absent only (libpq default user)
        },
    };
    // RCA-IN-3: absent only (libpq default host and database)
    cfg.host(env_text("PGHOST")?.as_deref().unwrap_or("localhost"));
    cfg.port(
        env_setting::<std::num::NonZeroU16>("PGPORT")?.map_or(5432, std::num::NonZeroU16::get),
    );
    cfg.dbname(env_text("PGDATABASE")?.as_deref().unwrap_or(&user));
    if let Some(pw) = env_text("PGPASSWORD")? {
        cfg.password(&pw);
    }
    cfg.user(&user);
    cfg.options(statement_timeout_option()?);
    Ok(cfg)
}

/// The `statement_timeout` every connection starts with (M14.18), as a libpq
/// `options` string. Runaway statements must die server-side; overridable,
/// never unset. Zero is refused with the rest: to PostgreSQL it means no
/// timeout.
fn statement_timeout_option() -> Result<String, StoreError> {
    let stmt_ms = env_setting::<std::num::NonZeroU64>("FHIR_POSTGRESQL_STATEMENT_TIMEOUT_MS")?
        .map_or(30_000, std::num::NonZeroU64::get);
    Ok(format!("-c statement_timeout={stmt_ms}"))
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

/// A `since` cutoff to the microsecond, which is what a stored time has, and
/// whether digits beyond that were cut off. PostgreSQL would round them, down as
/// often as up, and a version before the cutoff would count as at or after it.
fn since_cutoff(v: &str) -> (String, bool) {
    let Some((whole, rest)) = v.split_once('.') else {
        return (v.to_string(), false);
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (fraction, zone) = rest.split_at(digits);
    let (kept, cut) = fraction.split_at(digits.min(6));
    let finer = cut.bytes().any(|d| d != b'0');
    (format!("{whole}.{kept}{zone}"), finer)
}

use fhir_store::search::history_shares as shares;

/// H5.4d: a conditional operation acts on "the one resource that matches", so
/// criteria that narrow nothing would pick whatever resource happens to be
/// alone. An empty value matches every value, as does one that folds to empty.
fn require_criteria(criteria: &[(String, String)]) -> Result<(), StoreError> {
    let vague = |value: &str| {
        fhir_store::search::split_or(value)
            .iter()
            .any(|alternative| fhir_postgresql_map::fold::fold(alternative).is_empty())
    };
    if criteria.is_empty() || criteria.iter().any(|(_, value)| vague(value)) {
        return Err(StoreError::Unsupported(
            "a conditional operation needs criteria, each with a value".into(),
        ));
    }
    Ok(())
}

impl Store {
    /// Connect using the SSL policy from `PGSSLMODE` (default `prefer`).
    pub async fn connect(
        cfg: tokio_postgres::Config,
        map: Arc<RelMap>,
    ) -> Result<Self, StoreError> {
        Self::connect_with(cfg, map, SslPolicy::from_env()?).await
    }

    /// Connect with an explicit SSL policy (spec O10.7).
    pub async fn connect_with(
        cfg: tokio_postgres::Config,
        map: Arc<RelMap>,
        ssl: SslPolicy,
    ) -> Result<Self, StoreError> {
        Self::connect_full(cfg, map, ssl, None).await
    }

    /// Connect with an explicit SSL policy and pool size (spec O10.7, O10.8).
    pub async fn connect_full(
        mut cfg: tokio_postgres::Config,
        map: Arc<RelMap>,
        ssl: SslPolicy,
        pool: Option<usize>,
    ) -> Result<Self, StoreError> {
        let mgr_cfg = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        // A configuration parsed from a DSN carries no limit (M14.18). First,
        // because PostgreSQL lets a later option win: the caller's own stands.
        let limit = statement_timeout_option()?;
        let options = match cfg.get_options() {
            Some(own) => format!("{limit} {own}"),
            None => limit,
        };
        cfg.options(options);
        let mgr = match ssl {
            SslPolicy::Disable => {
                cfg.ssl_mode(tokio_postgres::config::SslMode::Disable);
                Manager::from_config(cfg, NoTls, mgr_cfg)
            }
            SslPolicy::Prefer | SslPolicy::Require => {
                cfg.ssl_mode(if ssl == SslPolicy::Require {
                    tokio_postgres::config::SslMode::Require
                } else {
                    tokio_postgres::config::SslMode::Prefer
                });
                let tls_cfg = rustls::ClientConfig::builder_with_provider(tls_provider())
                    .with_safe_default_protocol_versions()
                    .map_err(|e| StoreError::Other(format!("TLS provider: {e}")))?
                    .with_root_certificates(root_store()?)
                    .with_no_client_auth();
                let connector = tokio_postgres_rustls::MakeRustlsConnect::new(tls_cfg);
                Manager::from_config(cfg, connector, mgr_cfg)
            }
        };
        // A bounded wait: exhaustion surfaces as 503 + Retry-After at the
        // API layer instead of queueing unboundedly (spec O10.3).
        let pool = Pool::builder(mgr)
            .max_size(pool_size(pool)?)
            .wait_timeout(Some(std::time::Duration::from_secs(2)))
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .build()
            .map_err(|e| StoreError::Pool(e.to_string()))?;
        let keys = crate::chain::KeyRing::from_env("FHIR_POSTGRESQL").map_err(StoreError::Other)?;
        Ok(Store { pool, map, keys })
    }

    /// Replace the chain key ring, rather than taking it from the process
    /// environment.
    ///
    /// The environment is a deployment concern; a caller that wants to hold
    /// keys another way — a secrets manager, a test — should not have to
    /// mutate process-global state to do it. Mutating `FHIR_POSTGRESQL_CHAIN_KEY` is
    /// also not thread-safe, so tests that did so raced whatever else was
    /// running.
    #[must_use]
    pub fn with_chain_keys(mut self, keys: crate::chain::KeyRing) -> Self {
        self.keys = keys;
        self
    }

    /// How the tamper-evidence chain is being kept: the signing key's id, or
    /// `None` when unkeyed. Never exposes the key itself.
    #[must_use]
    pub fn chain_key_id(&self) -> Option<&str> {
        self.keys.signing().map(crate::chain::ChainKey::id)
    }

    pub fn map(&self) -> &RelMap {
        &self.map
    }

    fn rm(&self, rtype: &str) -> Result<&ResourceMap, StoreError> {
        self.map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))
    }

    /// Apply the generated DDL. Refuses to touch a schema installed from a
    /// different map; a schema installed from the same map is a no-op, but is
    /// refused while [`search_ready`](Self::search_ready) says it needs an
    /// `upgrade`.
    pub async fn init(&self, checksum: &str) -> Result<bool, StoreError> {
        let mut client = self.pool.get().await?;
        let s = &self.map.schema;
        let existing = client
            .query_opt(
                &format!(
                    "SELECT \"value\" FROM \"{s}\".\"fhir_postgresql_meta\" WHERE \"key\" = 'map_checksum'"
                ),
                &[],
            )
            .await;
        // Only a missing schema or table means that nothing is installed yet.
        // Any other failure is reported, not answered with a new installation.
        let existing = match existing {
            Ok(row) => row,
            Err(e)
                if matches!(
                    e.code(),
                    Some(
                        &tokio_postgres::error::SqlState::UNDEFINED_TABLE
                            | &tokio_postgres::error::SqlState::INVALID_SCHEMA_NAME
                    )
                ) =>
            {
                None
            }
            Err(e) => return Err(StoreError::Pg(e)),
        };
        if let Some(row) = existing {
            let v: String = row.get(0);
            if v == checksum {
                self.ready_on(&client).await?;
                return Ok(false);
            }
            return Err(StoreError::Other(format!(
                "schema {s} was installed from a different map (checksum {v}); refusing"
            )));
        }
        // Creating thousands of tables in one transaction would exhaust the
        // server's lock table, so stage the install under a temporary schema
        // in chunked transactions and rename it into place atomically.
        let staging = format!("{s}__init");
        client
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{staging}\" CASCADE"))
            .await?;
        let statements = fhir_postgresql_map::ddl::ddl_in(&self.map, &staging);
        for chunk in statements.chunks(200) {
            let tx = client.transaction().await?;
            tx.batch_execute(&chunk.join(";\n")).await?;
            tx.commit().await?;
        }
        let asset_hex = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        client
            .execute(
                &format!(
                    "INSERT INTO \"{staging}\".\"fhir_postgresql_meta\" (\"key\", \"value\") \
                     VALUES ('map_checksum', $1), ('fhir_version', $2), ('map_asset', $3), \
                            ('fold_version', $4)"
                ),
                &[
                    &checksum,
                    &self.map.fhir_version.as_str(),
                    &asset_hex,
                    &FOLD_VERSION.to_string(),
                ],
            )
            .await?;
        client
            .batch_execute(&format!("ALTER SCHEMA \"{staging}\" RENAME TO \"{s}\""))
            .await?;
        Ok(true)
    }

    /// Whether string searches can be trusted (`L13`): the stored folded values
    /// were written by this build's fold, and no backfill is unfinished.
    ///
    /// A server checks this before it serves the schema. Searching without it
    /// raises no error; it returns too few resources.
    ///
    /// # Errors
    /// Names the remedy: run `upgrade`, or, for a fold version this build does
    /// not know, use a newer build.
    pub async fn search_ready(&self) -> Result<(), StoreError> {
        let client = self.pool.get().await?;
        self.ready_on(&client).await
    }

    async fn ready_on(&self, client: &tokio_postgres::Client) -> Result<(), StoreError> {
        let s = &self.map.schema;
        let state = self.fold_state(client).await?;
        if state.stale.is_some() {
            return Err(StoreError::Other(format!(
                "schema {s} holds search values folded by an older release, so string searches \
                 would miss resources (L13); run upgrade"
            )));
        }
        if state.pending {
            return Err(StoreError::Other(format!(
                "schema {s} has an unfinished search backfill, so string searches would miss \
                 resources (L13); run upgrade to finish it"
            )));
        }
        Ok(())
    }

    /// What the meta table says about the stored folded values.
    async fn fold_state(&self, client: &tokio_postgres::Client) -> Result<FoldState, StoreError> {
        let s = &self.map.schema;
        let rows = client
            .query(
                &format!(
                    "SELECT \"key\", \"value\" FROM \"{s}\".\"fhir_postgresql_meta\" \
                     WHERE \"key\" IN ('fold_version', 'backfill_pending')"
                ),
                &[],
            )
            .await
            .map_err(|e| match e.code() {
                Some(&tokio_postgres::error::SqlState::UNDEFINED_TABLE) => {
                    StoreError::Other(format!("schema {s} is not installed; run init"))
                }
                _ => StoreError::Pg(e),
            })?;
        // No record means version 1 (L12a).
        let mut version = 1u32;
        let mut pending = false;
        for row in rows {
            match row.get::<_, &str>(0) {
                "fold_version" => {
                    version = row.get::<_, &str>(1).parse().map_err(|_| {
                        StoreError::Other(format!("schema {s}: fold_version is not a number"))
                    })?;
                }
                _ => pending = true,
            }
        }
        let stale = stale_fold_marker(version).map_err(|e| {
            StoreError::Other(format!("schema {s}: {e}; use a release that knows it"))
        })?;
        Ok(FoldState { stale, pending })
    }

    /// Upgrade an installed schema to this store's map: additive changes
    /// (new tables, new columns, new indexes) apply automatically;
    /// destructive ones (dropped tables/columns/indexes) require
    /// `allow_destructive`. Column type changes always refuse — those need
    /// a manual migration.
    pub async fn upgrade(
        &self,
        checksum: &str,
        allow_destructive: bool,
    ) -> Result<UpgradeReport, StoreError> {
        self.upgrade_with(
            checksum,
            UpgradeOpts {
                allow_destructive,
                ..UpgradeOpts::default()
            },
        )
        .await
    }

    /// [`upgrade`](Self::upgrade) with the full option set: `reshred_moved`
    /// additionally carries data across relocated columns (`O10.4c`) — each
    /// affected resource reconstructed under the *stored* old map, shredded
    /// under the new one, `version_id` and `last_updated` preserved, no
    /// history entry (a representation change is not a new version), verified
    /// byte-identical before anything is dropped.
    ///
    /// **PostgreSQL's failure story is resumable, not atomic** (`M14.29`).
    /// This port already applies DDL in chunked transactions rather than one,
    /// and the re-shred follows suit: one transaction per resource. A failure
    /// part-way therefore leaves some resources in the new shape and some in
    /// the old, and **no data lost** — the drops run only after every moved
    /// source is verified empty, in the same call. Rerunning the upgrade
    /// resumes: every change is checked against what the schema really has, so
    /// what was already applied is skipped, and a resource already carried
    /// costs a read.
    ///
    /// The upgrade runs on a connection of its own with no
    /// `statement_timeout` (M14.18), because an index build on a large table
    /// outlasts any limit meant for a request. A second upgrade of the same
    /// schema waits for the first.
    ///
    /// Folded search values are brought up to date last (`L13`). Until that
    /// is done [`search_ready`](Self::search_ready) refuses, and an upgrade
    /// interrupted there finishes when it is run again. **Stop writers of an
    /// older release first**: what they fold after the refold stays stale.
    ///
    /// The window that costs something is visibility, not durability. Between
    /// the additive DDL and the last resource carried, a resource not yet
    /// re-shredded reconstructs under the *new* map, which no longer looks at
    /// the old column — so the relocated element reads as absent until its
    /// turn. On SQLite, where the whole upgrade is one transaction
    /// (`fhir-sqlite M14.31`), that window does not exist. Migrate off peak, or
    /// that reads of un-carried resources under-return the moved element
    /// while it runs.
    pub async fn upgrade_with(
        &self,
        checksum: &str,
        opts: UpgradeOpts,
    ) -> Result<UpgradeReport, StoreError> {
        let s = &self.map.schema;
        // Out of the pool for good, so that the settings and the lock below end
        // with it however this call ends, cancellation included.
        let mut client = deadpool_postgres::Object::take(self.pool.get().await?);
        client.batch_execute("SET statement_timeout = 0").await?;
        client
            .execute("SELECT pg_advisory_lock($1)", &[&upgrade_lock_key(s)])
            .await?;
        let old_hex: String = client
            .query_opt(
                &format!(
                    "SELECT \"value\" FROM \"{s}\".\"fhir_postgresql_meta\" WHERE \"key\" = 'map_asset'"
                ),
                &[],
            )
            .await
            .map_err(|e| match e.code() {
                Some(&tokio_postgres::error::SqlState::UNDEFINED_TABLE) => {
                    StoreError::Other(format!("schema {s} is not installed"))
                }
                _ => StoreError::Pg(e),
            })?
            .ok_or_else(|| {
                StoreError::Other(
                    "installed schema predates upgrade support (no stored map asset)".into(),
                )
            })?
            .get(0);
        let old_bytes = crate::chain::hex_decode(&old_hex)
            .map_err(|_| StoreError::Other("bad hex asset".into()))?;
        let old_map = RelMap::from_gz_bytes(&old_bytes)
            .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))?;

        let stale = self.fold_state(&client).await?.stale;
        let live = Catalogue::read(&client, s).await?;

        // Diff tables and columns by name across all resources, and keep only
        // what the schema still lacks (or, for a drop, still has).
        use std::collections::HashMap;
        let mut adds: Vec<String> = Vec::new();
        // Objects the per-resource diff cannot see, because they are not in
        // the relational map: the access log, the append-only guard, and the
        // history audit envelope. Every statement is idempotent, so these are
        // *reconciled* rather than diffed — applied every time, counted
        // never, which keeps "a re-upgrade is a no-op" true.
        let mut reconcile: Vec<String> = fhir_postgresql_map::ddl::schema_wide_objects(s);
        for rm in self.map.resources.values() {
            if let Some((_, hist)) = rm.find_table(TableKind::History) {
                reconcile.extend(fhir_postgresql_map::ddl::history_audit_columns(
                    s, &hist.name,
                ));
                reconcile.extend(fhir_postgresql_map::ddl::append_only_triggers(
                    s, &hist.name,
                ));
            }
        }
        let mut destructive: Vec<String> = Vec::new();
        let mut old_tables: HashMap<&str, &fhir_postgresql_map::model::Table> = HashMap::new();
        for rm in old_map.resources.values() {
            for t in &rm.tables {
                old_tables.insert(t.name.as_str(), t);
            }
        }
        let mut new_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for rm in self.map.resources.values() {
            for t in &rm.tables {
                new_names.insert(t.name.as_str());
                match old_tables.get(t.name.as_str()) {
                    None if !live.has(&t.name) => {
                        adds.push(fhir_postgresql_map::ddl::create_table(s, rm, t));
                    }
                    // Made by an upgrade that did not finish.
                    None => {
                        for c in t.cols.iter().filter(|c| !live.has_column(&t.name, &c.name)) {
                            adds.push(add_column(s, &t.name, c));
                        }
                    }
                    Some(old_t) => {
                        let old_cols: HashMap<&str, ColTy> =
                            old_t.cols.iter().map(|c| (c.name.as_str(), c.ty)).collect();
                        let new_col_names: std::collections::HashSet<&str> =
                            t.cols.iter().map(|c| c.name.as_str()).collect();
                        for c in &t.cols {
                            match old_cols.get(c.name.as_str()) {
                                None if live.has_column(&t.name, &c.name) => {}
                                None => adds.push(add_column(s, &t.name, c)),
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
                            if !new_col_names.contains(name) && live.has_column(&t.name, name) {
                                destructive.push(format!(
                                    "ALTER TABLE \"{s}\".\"{}\" DROP COLUMN \"{name}\"",
                                    t.name
                                ));
                            }
                        }
                    }
                }
            }
        }
        for name in old_tables.keys() {
            if !new_names.contains(name) && live.has(name) {
                destructive.push(format!("DROP TABLE \"{s}\".\"{name}\" CASCADE"));
            }
        }
        // O10.4b: a moved column is not a drop. A map change that relocates
        // an element between tables (G2.6a's force-split, F-90) reaches this
        // diff as an ADD plus a DROP, and `allow_destructive` was defined
        // for abandoning data, not relocating it. Refuse a data-bearing
        // move by name, independent of the flag; an empty source proceeds.
        // Checked before the destructive gate: "rerun with
        // --allow-destructive" is the wrong advice for a relocation.
        let mut moved = old_map.moved_columns(&self.map);
        // A source already dropped was verified empty first.
        moved.retain(|(t, c, _)| live.has_column(t, c));
        if !moved.is_empty() && !opts.reshred_moved {
            let mut data_bearing: Vec<String> = Vec::new();
            for (t, c, nt) in &moved {
                let row = client
                    .query_one(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM \"{s}\".\"{t}\" WHERE \"{c}\" IS NOT NULL)"
                        ),
                        &[],
                    )
                    .await?;
                if row.get::<_, bool>(0) {
                    data_bearing.push(format!("{t}.{c} → {nt}"));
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
        // Indexes by name, against the schema itself: the statements an older
        // release ran for the same map can differ from this one's.
        let mut reindexed: BTreeSet<String> = BTreeSet::new();
        let mut superseded: BTreeSet<String> = BTreeSet::new();
        for (rm, wanted) in old_map
            .resources
            .values()
            .map(|rm| (rm, false))
            .chain(self.map.resources.values().map(|rm| (rm, true)))
        {
            for ix in fhir_postgresql_map::ddl::search_index_defs(s, rm) {
                if wanted && !live.has(&ix.name) {
                    adds.push(ix.sql);
                    if ix.supersedes.is_some() {
                        reindexed.insert(ix.table);
                    }
                }
            }
            superseded.extend(
                fhir_postgresql_map::ddl::superseded_indexes(s, rm)
                    .into_iter()
                    .filter(|old| live.has(old)),
            );
        }

        if !destructive.is_empty() && !opts.allow_destructive {
            return Err(StoreError::Other(format!(
                "upgrade requires {} destructive change(s); rerun with --allow-destructive (first: {})",
                destructive.len(),
                destructive.first().expect("non-empty")
            )));
        }
        // Adds first: reconciliation touches history tables, and a resource
        // type new in this artifact has no tables until `adds` creates them.
        // Reconciling first would `ALTER TABLE` something that does not exist
        // yet. The drops are deliberately *not* in this pass — the O10.4c
        // re-shred has to read the old columns, so they run after it.
        let additive: Vec<&String> = adds.iter().chain(reconcile.iter()).collect();
        for chunk in additive.chunks(100) {
            let tx = client.transaction().await?;
            let joined: Vec<String> = chunk.iter().map(|x| x.to_string()).collect();
            tx.batch_execute(&joined.join(";\n")).await?;
            tx.commit().await?;
        }

        // M14.23a: an index over a whole text column refuses long values.
        for name in &superseded {
            client
                .batch_execute(&format!("DROP INDEX IF EXISTS \"{s}\".\"{name}\""))
                .await?;
        }
        // The planner has no statistics for an index expression until then.
        for table in &reindexed {
            client
                .batch_execute(&format!("ANALYZE \"{s}\".\"{table}\""))
                .await?;
        }

        // O10.4c: carry data across relocated columns. One transaction per
        // resource (M14.29) — this port cannot promise SQLite's all-or-nothing
        // (fhir-sqlite M14.31) without holding locks over the whole store, so it promises
        // resumability instead: every resource is atomically old-shape or
        // new-shape, and nothing is dropped until the check below passes.
        let mut reshredded = 0usize;
        if opts.reshred_moved && !moved.is_empty() {
            let mut rtypes: BTreeSet<&str> = BTreeSet::new();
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
                let base = &old_rm.base_table().name;
                if base != &new_rm.base_table().name {
                    return Err(StoreError::Other(format!(
                        "{rtype}: base table renamed {base} → {}; re-shred does not \
                         support that",
                        new_rm.base_table().name
                    )));
                }
                let ids: Vec<String> = client
                    .query(
                        &format!("SELECT \"id\" FROM \"{s}\".\"{base}\" ORDER BY \"id\""),
                        &[],
                    )
                    .await?
                    .iter()
                    .map(|r| r.get(0))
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
                        format!("SELECT COUNT(*) FROM \"{s}\".\"{t}\" WHERE \"{key}\" = $1 AND \"{c}\" IS NOT NULL")
                    })
                    .collect();
                for id in ids {
                    let tx = client.transaction().await?;
                    // The id's writer lock first, as every write takes it: the
                    // row lock alone does not hold off a writer (H5.4b).
                    lock_key(&tx, id_lock_key(s, rtype, &id)).await?;
                    // Lock the row for the duration: a concurrent writer
                    // would otherwise put a new version through the new map
                    // between the read and the delete, and the re-shred would
                    // write the old one back over it.
                    let Some(row) = tx
                        .query_opt(
                            &format!(
                                "SELECT \"version_id\", \"last_updated\"::text FROM \
                                 \"{s}\".\"{base}\" WHERE \"id\" = $1 FOR UPDATE"
                            ),
                            &[&id],
                        )
                        .await?
                    else {
                        // Deleted between the id list and here; its history
                        // is untouched and there is nothing to carry.
                        tx.commit().await?;
                        continue;
                    };
                    let version_id: i64 = row.get(0);
                    let ts: String = row.get(1);
                    // O10.4e: nothing in a moved source, nothing to carry. This resource may
                    // already be in the new shape, and rewriting it from the old shape would
                    // drop what was relocated.
                    let mut holds = false;
                    for sql in &sources {
                        let n: i64 = tx.query_one(sql, &[&id]).await?.get(0);
                        if n > 0 {
                            holds = true;
                            break;
                        }
                    }
                    if !holds {
                        tx.commit().await?;
                        continue;
                    }
                    let Some(got) = self.get_in_map(&tx, old_rm, &id).await? else {
                        tx.commit().await?;
                        continue;
                    };
                    let value = got.resource;
                    tx.execute(
                        &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = $1"),
                        &[&id],
                    )
                    .await?;
                    let out = fhir_postgresql_map::shred::shred_stored(new_rm, &value)?;
                    insert_shredded(&tx, &self.map, new_rm, &id, version_id, &out, &ts).await?;
                    let back = self.get_in_map(&tx, new_rm, &id).await?.ok_or_else(|| {
                        StoreError::Other(format!(
                            "re-shred wrote {rtype}/{id} but it did not read back; \
                                 the transaction is rolled back"
                        ))
                    })?;
                    if fhir_postgresql_map::canon::canonicalize(&back.resource)
                        != fhir_postgresql_map::canon::canonicalize(&value)
                    {
                        return Err(StoreError::Other(format!(
                            "re-shred verification failed for {rtype}/{id}: the new-shape \
                             reconstruction is not byte-identical; the transaction is \
                             rolled back and no column has been dropped"
                        )));
                    }
                    tx.commit().await?;
                    reshredded += 1;
                }
            }
            // Every moved source must now be empty. Checked before the drops
            // so a miss aborts with the data still in place, rather than
            // dropping a column that still held it.
            for (t, c, nt) in &moved {
                let row = client
                    .query_one(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM \"{s}\".\"{t}\" WHERE \"{c}\" IS NOT NULL)"
                        ),
                        &[],
                    )
                    .await?;
                if row.get::<_, bool>(0) {
                    return Err(StoreError::Other(format!(
                        "re-shred left data behind in {t}.{c} (destined for {nt}); \
                         nothing has been dropped — rerun to resume"
                    )));
                }
            }
        }

        for chunk in destructive.chunks(100) {
            let tx = client.transaction().await?;
            tx.batch_execute(&chunk.join(";\n")).await?;
            tx.commit().await?;
        }
        let new_hex = hex_encode(
            &self
                .map
                .to_gz_bytes()
                .map_err(|e| StoreError::Other(e.to_string()))?,
        );
        // L13: values an older fold wrote, before anything says they are current.
        let refolded = match stale {
            Some(marker) => {
                self.fold_norm(&client, |_, dst| {
                    (
                        dst.to_string(),
                        format!("strpos(t.\"{dst}\", '{marker}') > 0"),
                    )
                })
                .await?
            }
            None => 0,
        };
        // One statement, so the new map is never on record without the note
        // that its search columns are not filled yet.
        client
            .execute(
                &format!(
                    "INSERT INTO \"{s}\".\"fhir_postgresql_meta\" (\"key\", \"value\") \
                     VALUES ('map_checksum', $1), ('map_asset', $2), ('fhir_version', $3), \
                            ('fold_version', $4), ('backfill_pending', '1') \
                     ON CONFLICT (\"key\") DO UPDATE SET \"value\" = EXCLUDED.\"value\""
                ),
                &[
                    &checksum,
                    &new_hex,
                    &self.map.fhir_version.as_str(),
                    &FOLD_VERSION.to_string(),
                ],
            )
            .await?;
        let filled = self.backfill_norm(&client).await?;
        client
            .execute(
                &format!(
                    "DELETE FROM \"{s}\".\"fhir_postgresql_meta\" \
                     WHERE \"key\" = 'backfill_pending'"
                ),
                &[],
            )
            .await?;
        let folded = refolded
            .checked_add(filled)
            .ok_or_else(|| StoreError::Other("folded value count overflow".into()))?;
        Ok(UpgradeReport {
            reshredded,
            additive: adds.len(),
            destructive: destructive.len(),
            folded,
        })
    }

    /// Populate folded search columns (P6.6) for rows written before the
    /// column existed, returning how many values were folded.
    ///
    /// An upgrade that added the column would otherwise leave it NULL on every
    /// existing row, and a string search compares the folded column — so the
    /// resources would silently stop matching. Silent under-return is the one
    /// failure mode a clinical search must not have, so the backfill runs as
    /// part of the upgrade rather than as a step an operator can forget.
    ///
    /// Each pass only looks at rows still NULL, so an interrupted run resumes
    /// where it stopped.
    async fn backfill_norm(&self, client: &tokio_postgres::Client) -> Result<usize, StoreError> {
        self.fold_norm(client, |src, dst| {
            (
                src.to_string(),
                format!("t.\"{dst}\" IS NULL AND t.\"{src}\" IS NOT NULL"),
            )
        })
        .await
    }

    /// Set every folded column to the fold of a column of the same row, for the
    /// rows a condition selects. `pick` takes the source and folded column and
    /// gives the column to fold and that condition, which folding must make
    /// false. Returns how many values were folded.
    ///
    /// Folds distinct *values* rather than rows (a surname repeats across
    /// patients), in bounded batches (`L14`).
    async fn fold_norm(
        &self,
        client: &tokio_postgres::Client,
        pick: impl Fn(&str, &str) -> (String, String),
    ) -> Result<usize, StoreError> {
        const BATCH: usize = 1000;
        let s = &self.map.schema;
        let mut total = 0usize;
        for t in self.map.resources.values().flat_map(|rm| &rm.tables) {
            for (src, dst) in &t.norm_cols {
                let (from, stale) = pick(src, dst);
                let tn = &t.name;
                loop {
                    let vals: Vec<String> = client
                        .query(
                            &format!(
                                "SELECT DISTINCT t.\"{from}\" FROM \"{s}\".\"{tn}\" AS t \
                                 WHERE {stale} LIMIT {BATCH}"
                            ),
                            &[],
                        )
                        .await?
                        .iter()
                        .map(|r| r.get(0))
                        .collect();
                    if vals.is_empty() {
                        break;
                    }
                    let folded: Vec<String> = vals.iter().map(|v| fold(v)).collect();
                    client
                        .execute(
                            &format!(
                                "UPDATE \"{s}\".\"{tn}\" AS t SET \"{dst}\" = v.f \
                                 FROM (SELECT unnest($1::text[]) AS s, \
                                              unnest($2::text[]) AS f) v \
                                 WHERE t.\"{from}\" = v.s AND {stale}"
                            ),
                            &[&vals, &folded],
                        )
                        .await?;
                    total = total
                        .checked_add(vals.len())
                        .ok_or_else(|| StoreError::Other("folded value count overflow".into()))?;
                    if vals.len() < BATCH {
                        break;
                    }
                }
            }
        }
        Ok(total)
    }

    /// Remove this version's schema entirely (tables dropped in chunks to
    /// stay inside the server's lock budget). Destructive; caller confirms.
    pub async fn drop_schema(&self) -> Result<(), StoreError> {
        let client = self.pool.get().await?;
        for schema in [
            self.map.schema.clone(),
            format!("{}__init", self.map.schema),
        ] {
            let rows = client
                .query(
                    "SELECT tablename FROM pg_tables WHERE schemaname = $1",
                    &[&schema],
                )
                .await?;
            for chunk in rows.chunks(50) {
                let stmts: Vec<String> = chunk
                    .iter()
                    .map(|r| {
                        let t: String = r.get(0);
                        format!("DROP TABLE IF EXISTS \"{schema}\".\"{t}\" CASCADE")
                    })
                    .collect();
                client.batch_execute(&stmts.join(";\n")).await?;
            }
            client
                .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
                .await?;
        }
        Ok(())
    }

    /// Create-or-update one resource in a single transaction, appending
    /// history. The resource must carry an id.
    pub async fn put(&self, resource: &Value) -> Result<PutOutcome, StoreError> {
        self.put_if(resource, None).await
    }

    /// Like [`Store::put_if`], recording who is responsible (spec M3.15).
    pub async fn put_audited(
        &self,
        resource: &Value,
        expected_version: Option<i64>,
        audit: &Audit,
    ) -> Result<PutOutcome, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let out = self
            .put_in_audited(&tx, resource, expected_version, audit)
            .await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Like [`Store::delete`], recording who is responsible.
    pub async fn delete_audited(
        &self,
        rtype: &str,
        id: &str,
        audit: &Audit,
    ) -> Result<bool, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let existed = self.delete_in_audited(&tx, rtype, id, audit).await?;
        tx.commit().await?;
        Ok(existed)
    }

    /// Delete only if the current version is the one the caller expects
    /// (H5.4c), the delete counterpart of [`Store::put_audited`].
    ///
    /// `None` is [`Store::delete_audited`]. With `Some(expected)` the version is
    /// checked inside the deleting transaction, and the outcome is:
    ///
    /// - current version equals `expected`: deleted, `Ok(true)`;
    /// - current version differs: [`StoreError::Conflict`];
    /// - no current version (already deleted, or never existed): `Ok(false)`
    ///   for `Some(0)` ("must not exist"), otherwise `Conflict` with
    ///   `found: 0`.
    ///
    /// A conflict deletes nothing and appends no history row.
    pub async fn delete_expected_audited(
        &self,
        rtype: &str,
        id: &str,
        expected_version: Option<i64>,
        audit: &Audit,
    ) -> Result<bool, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        if let Some(expected) = expected_version {
            let found = self
                .lock_current(&tx, self.rm(rtype)?, id)
                .await?
                .unwrap_or(0);
            if found != expected {
                return Err(StoreError::Conflict { expected, found });
            }
        }
        let existed = self.delete_in_audited(&tx, rtype, id, audit).await?;
        tx.commit().await?;
        Ok(existed)
    }

    /// Like [`Store::put`], but honoring an If-Match expectation: the write
    /// only proceeds when the stored version equals `expected_version`
    /// (0 = "must not exist yet").
    pub async fn put_if(
        &self,
        resource: &Value,
        expected_version: Option<i64>,
    ) -> Result<PutOutcome, StoreError> {
        self.put_audited(resource, expected_version, &Audit::unattributed())
            .await
    }

    /// Run several writes as one all-or-nothing database transaction
    /// (FHIR transaction Bundles). Outcomes are returned in op order.
    pub async fn transact(&self, ops: &[TxOp]) -> Result<Vec<TxOutcome>, StoreError> {
        self.transact_audited(ops, &Audit::unattributed()).await
    }

    /// [`Store::transact`], attributing every entry in the bundle to one
    /// principal — a transaction is one act by one actor.
    pub async fn transact_audited(
        &self,
        ops: &[TxOp],
        audit: &Audit,
    ) -> Result<Vec<TxOutcome>, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        // Every id's writer lock, in one global order, before the first write:
        // two Bundles naming the same ids in opposite orders would otherwise
        // deadlock.
        let keys: BTreeSet<(i32, i32)> = ops
            .iter()
            .filter_map(|op| match op {
                TxOp::Put { resource, .. } => Some((
                    resource.get("resourceType")?.as_str()?,
                    resource.get("id")?.as_str()?,
                )),
                TxOp::Delete { rtype, id } => Some((rtype.as_str(), id.as_str())),
            })
            .map(|(rtype, id)| id_lock_key(&self.map.schema, rtype, id))
            .collect();
        for key in keys {
            lock_key(&tx, key).await?;
        }
        let mut outcomes = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                TxOp::Put { resource, expected } => {
                    outcomes.push(TxOutcome::Put(
                        self.put_in_audited(&tx, resource, *expected, audit).await?,
                    ));
                }
                TxOp::Delete { rtype, id } => {
                    outcomes.push(TxOutcome::Delete(
                        self.delete_in_audited(&tx, rtype, id, audit).await?,
                    ));
                }
            }
        }
        tx.commit().await?;
        Ok(outcomes)
    }

    /// One create-or-update inside a caller-managed transaction.
    async fn put_in_audited(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        resource: &Value,
        expected_version: Option<i64>,
        audit: &Audit,
    ) -> Result<PutOutcome, StoreError> {
        let rtype = resource
            .get("resourceType")
            .and_then(Value::as_str)
            .ok_or_else(|| StoreError::Other("missing resourceType".into()))?
            .to_string();
        let rm = self.rm(&rtype)?;
        // First: what this engine cannot hold is refused by the same path
        // wherever it stands, also inside a contained resource.
        storable::check(resource)?;
        let out = fhir_postgresql_map::shred::shred_in_map(&self.map, rm, resource)?;
        let id = out
            .id
            .clone()
            .ok_or_else(|| StoreError::Other("resource has no id".into()))?;
        let s = &self.map.schema;
        let base = &rm.base_table().name;
        let json = serde_json::to_string(resource).map_err(|e| StoreError::Other(e.to_string()))?;

        let old = self.lock_current(tx, rm, &id).await?;
        if let Some(expected) = expected_version {
            let found = old.unwrap_or(0);
            if found != expected {
                return Err(StoreError::Conflict { expected, found });
            }
        }
        if old.is_some() {
            tx.execute(
                &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = $1"),
                &[&id],
            )
            .await?;
        }
        let hist = rm
            .find_table(TableKind::History)
            .expect("history table")
            .1
            .name
            .clone();
        // Version numbers continue past deletes, so derive from history (a
        // deleted id keeps its history rows but has no base row). The
        // history primary key backstops any create/create race on a
        // deleted id.
        let tip = chain_tip(tx, s, &hist, &id).await?;
        let version = old
            .unwrap_or(0)
            .max(tip.version.unwrap_or(0))
            .checked_add(1)
            .ok_or_else(|| StoreError::Unsupported("version_id overflow".into()))?;
        insert_shredded(tx, &self.map, rm, &id, version, &out, &tip.stamp_input()).await?;
        let op = if old.is_some() { "U" } else { "C" };
        append_history(
            tx,
            s,
            &hist,
            &id,
            version,
            op,
            Some(&json),
            audit,
            &self.keys,
            &tip,
        )
        .await?;
        Ok(PutOutcome {
            id,
            version_id: version,
            last_updated: tip.stamp,
            created: old.is_none(),
        })
    }

    /// Read the current version, reconstructed from the relational tables.
    ///
    /// The read spans one base table and every child table, so it MUST see a
    /// single snapshot (spec R4.5): a concurrent write between the statements
    /// would otherwise reconstruct a resource that never existed — base
    /// columns from one version, child rows from the next.
    pub async fn get(&self, rtype: &str, id: &str) -> Result<Option<Got>, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = snapshot(&mut client).await?;
        let got = self.get_in(&tx, rtype, id).await?;
        // Read-only: commit and rollback are equivalent, and commit is the
        // cheaper signal that the snapshot is no longer needed.
        tx.commit().await?;
        Ok(got)
    }

    /// One reconstruction inside a caller-supplied snapshot. Callers that
    /// read several resources (search materialization, export) share one
    /// transaction so the whole page is consistent, not merely each row.
    pub async fn get_in(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rtype: &str,
        id: &str,
    ) -> Result<Option<Got>, StoreError> {
        self.get_in_map(tx, self.rm(rtype)?, id).await
    }

    /// One reconstruction under an **explicitly supplied** resource map.
    ///
    /// [`get_in`](Self::get_in) resolves the map from this store's artifact,
    /// which is what every read wants. The `O10.4c` re-shred cannot: it has to
    /// read rows laid out by the map that is still installed (`G2.5`'s stored
    /// asset) while this store already carries the new one. Factored out for
    /// that caller rather than duplicated, so the migration reads through the
    /// same code path the conformance suite exercises on every other read.
    async fn get_in_map(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rm: &ResourceMap,
        id: &str,
    ) -> Result<Option<Got>, StoreError> {
        let s = &self.map.schema;
        let client = tx;

        let base = rm.base_table();
        let base_cols: String = base
            .cols
            .iter()
            .map(|c| format!(", \"{}\"::text", c.name))
            .collect();
        let row = client
            .query_opt(
                &format!(
                    "SELECT \"version_id\", \"last_updated\"::text{base_cols} \
                     FROM \"{s}\".\"{}\" WHERE \"id\" = $1",
                    base.name
                ),
                &[&id],
            )
            .await?;
        let Some(brow) = row else { return Ok(None) };
        let version_id: i64 = brow.get(0);
        let last_updated: String = brow.get(1);

        let mut input = ReconIn {
            tables: vec![Vec::new(); rm.tables.len()],
            ..Default::default()
        };
        let mut bcols = std::collections::HashMap::new();
        for (i, c) in base.cols.iter().enumerate() {
            if let Some(v) = brow.get::<_, Option<String>>(i + 2) {
                bcols.insert(c.name.clone(), v);
            }
        }
        input.tables[0].push(InRow {
            ords: Vec::new(),
            cols: bcols,
        });

        // Pipeline all child-table reads on one connection.
        let client = &client;
        let mut futs = Vec::new();
        for (ti, t) in rm.tables.iter().enumerate() {
            if ti == 0 {
                continue;
            }
            let sql = match t.kind {
                TableKind::Elem => {
                    let cols: String = t
                        .cols
                        .iter()
                        .map(|c| format!(", \"{}\"::text", c.name))
                        .collect();
                    format!(
                        "SELECT \"ords\"::text{cols} FROM \"{s}\".\"{}\" WHERE \"rid\" = $1",
                        t.name
                    )
                }
                TableKind::Ext => format!(
                    "SELECT \"path\", \"ords\"::text, \"modifier\", \"ext_ord\", \"url\", \"leaf\", \
                     \"v_kind\", coalesce(\"v_text\", \"v_num\"::text, \"v_bool\"::text) \
                     FROM \"{s}\".\"{}\" WHERE \"rid\" = $1",
                    t.name
                ),
                TableKind::Deep => format!(
                    "SELECT \"path\", \"ords\"::text, \"leaf\", \
                     \"v_kind\", coalesce(\"v_text\", \"v_num\"::text, \"v_bool\"::text) \
                     FROM \"{s}\".\"{}\" WHERE \"rid\" = $1",
                    t.name
                ),
                TableKind::Contained => format!(
                    "SELECT \"ord\", \"resource\"::text FROM \"{s}\".\"{}\" WHERE \"rid\" = $1",
                    t.name
                ),
                TableKind::Base | TableKind::History => continue,
            };
            futs.push(async move {
                let rows = client.query(&sql, &[&id]).await?;
                Ok::<_, tokio_postgres::Error>((ti, rows))
            });
        }
        let results = futures_join_all(futs).await;
        for res in results {
            let (ti, rows) = res?;
            let t = &rm.tables[ti];
            match t.kind {
                TableKind::Elem => {
                    for r in rows {
                        let ords = parse_ords(r.get::<_, String>(0).as_str())?;
                        let mut cols = std::collections::HashMap::new();
                        for (i, c) in t.cols.iter().enumerate() {
                            if let Some(v) = r.get::<_, Option<String>>(i + 1) {
                                cols.insert(c.name.clone(), v);
                            }
                        }
                        input.tables[ti].push(InRow { ords, cols });
                    }
                }
                TableKind::Ext => {
                    for r in rows {
                        let kind: String = r.get(6);
                        let text: Option<String> = r.get(7);
                        input.ext.push(ExtRow {
                            path: r.get(0),
                            ords: parse_ords(r.get::<_, String>(1).as_str())?,
                            modifier: r.get(2),
                            ext_ord: r.get(3),
                            url: r.get(4),
                            leaf: r.get(5),
                            val: LeafVal::from_cols(&kind, text.as_deref())?,
                        });
                    }
                }
                TableKind::Deep => {
                    for r in rows {
                        let kind: String = r.get(3);
                        let text: Option<String> = r.get(4);
                        input.deep.push(DeepRow {
                            path: r.get(0),
                            ords: parse_ords(r.get::<_, String>(1).as_str())?,
                            leaf: r.get(2),
                            val: LeafVal::from_cols(&kind, text.as_deref())?,
                        });
                    }
                }
                TableKind::Contained => {
                    for r in rows {
                        let ord: i16 = r.get(0);
                        let text: String = r.get(1);
                        let v: Value = serde_json::from_str(&text)
                            .map_err(|e| StoreError::Other(e.to_string()))?;
                        input.contained.push((ord, v));
                    }
                }
                _ => unreachable!(),
            }
        }

        let resource = reconstruct(rm, &input, Some(id))?;
        Ok(Some(Got {
            resource,
            version_id,
            last_updated,
        }))
    }

    /// Reconstruct several resources in **one** snapshot (spec R4.5).
    ///
    /// Search and export materialize a whole page this way, so the page is
    /// internally consistent rather than merely each row being consistent
    /// with itself. Results are returned in the order asked for; `None` means
    /// the id was absent from the snapshot (a legal outcome for a search hit
    /// deleted between the id query and materialization, and for a dangling
    /// `_include` reference).
    pub async fn get_all(
        &self,
        items: &[(String, String)],
    ) -> Result<Vec<Option<Got>>, StoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut client = self.pool.get().await?;
        let tx = snapshot(&mut client).await?;
        let mut out = Vec::with_capacity(items.len());
        for (rtype, id) in items {
            out.push(self.get_in(&tx, rtype, id).await?);
        }
        tx.commit().await?;
        Ok(out)
    }

    /// Whether an id is active, deleted, or unknown — the read path's 404
    /// vs 410 distinction.
    pub async fn status(&self, rtype: &str, id: &str) -> Result<ResourceStatus, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let base = &rm.base_table().name;
        let hist = &rm.find_table(TableKind::History).expect("history").1.name;
        // Base and history are two statements: without one snapshot, a delete
        // landing between them reports Unknown (404) for a resource whose
        // history says Deleted (410).
        let mut client = self.pool.get().await?;
        let client = snapshot(&mut client).await?;
        if let Some(row) = client
            .query_opt(
                &format!("SELECT \"version_id\" FROM \"{s}\".\"{base}\" WHERE \"id\" = $1"),
                &[&id],
            )
            .await?
        {
            return Ok(ResourceStatus::Active(row.get(0)));
        }
        let last: Option<i64> = client
            .query_one(
                &format!("SELECT max(\"version_id\") FROM \"{s}\".\"{hist}\" WHERE \"id\" = $1"),
                &[&id],
            )
            .await?
            .get(0);
        Ok(match last {
            Some(v) => ResourceStatus::Deleted(v),
            None => ResourceStatus::Unknown,
        })
    }

    /// One historical version, straight from the history archive.
    /// `resource` is None for delete markers.
    pub async fn vread(
        &self,
        rtype: &str,
        id: &str,
        version_id: i64,
    ) -> Result<Option<HistEntry>, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let hist = &rm.find_table(TableKind::History).expect("history").1.name;
        let client = self.pool.get().await?;
        let row = client
            .query_opt(
                &format!(
                    "SELECT \"version_id\", \"last_updated\"::text, \"op\", \"resource\"::text \
                     FROM \"{s}\".\"{hist}\" WHERE \"id\" = $1 AND \"version_id\" = $2"
                ),
                &[&id, &version_id],
            )
            .await?;
        row.map(hist_entry).transpose()
    }

    /// The full history of one id, newest first.
    /// The stored `map_checksum`, or `None` when the schema (or its meta
    /// table) is not installed. The mount probe `fhir-axum` uses: `Some`
    /// means "installed, serve it", `None` means "do not mount".
    pub async fn installed_checksum(&self) -> Result<Option<String>, StoreError> {
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let reg: Option<String> = client
            .query_one(
                "SELECT to_regclass($1)::text",
                &[&format!("\"{s}\".\"fhir_postgresql_meta\"")],
            )
            .await?
            .get(0);
        if reg.is_none() {
            return Ok(None);
        }
        let row = client
            .query_opt(
                &format!(
                    "SELECT \"value\" FROM \"{s}\".\"fhir_postgresql_meta\" \
                     WHERE \"key\" = 'map_checksum'"
                ),
                &[],
            )
            .await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// The map the installed schema was generated from, or `None` when the
    /// schema is not installed or records none. `init` and `upgrade` write
    /// it. A caller compares it with the map it is about to serve.
    pub async fn installed_map(&self) -> Result<Option<RelMap>, StoreError> {
        if self.installed_checksum().await?.is_none() {
            return Ok(None);
        }
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let row = client
            .query_opt(
                &format!(
                    "SELECT \"value\" FROM \"{s}\".\"fhir_postgresql_meta\" \
                     WHERE \"key\" = 'map_asset'"
                ),
                &[],
            )
            .await?;
        let Some(row) = row else { return Ok(None) };
        let hex: String = row.get(0);
        let bytes = crate::chain::hex_decode(&hex)
            .map_err(|_| StoreError::Other("bad hex asset".into()))?;
        RelMap::from_gz_bytes(&bytes)
            .map(Some)
            .map_err(|e| StoreError::Other(format!("stored map asset unreadable: {e}")))
    }

    /// History across one type, or every mapped type (`rtype` `None`),
    /// newest first — the store half of type-/system-level `_history`
    /// (`fhir-axum`'s `SV2.17`), same semantics as `fhir-sqlite`'s.
    ///
    /// Returns at most `count` `(rtype, id, entry)` rows, ordered by
    /// `last_updated` then `version_id`, both descending. `since` keeps
    /// versions written **at or after** that instant, cast by the engine
    /// (`$1::timestamptz`), so an unparseable instant errors rather than
    /// comparing as text; one finer than a microsecond is rounded up. All entries
    /// are from one snapshot. A `since` without an offset is refused: it would
    /// be read in the session's time zone (`P6.2h`). Entries merge across
    /// per-type queries by each stamp's UTC form, because the text of
    /// `last_updated` is local time, which runs backwards where a zone's
    /// offset changes. No cursor: the newest `count` entries, an honest
    /// slice rather than an approximate page.
    pub async fn history_page(
        &self,
        rtype: Option<&str>,
        count: i64,
        since: Option<&str>,
    ) -> Result<Vec<(String, String, HistEntry)>, StoreError> {
        let types: Vec<&str> = match rtype {
            Some(t) => {
                // Validate up front so an unknown type refuses by name.
                let _ = self.rm(t)?;
                vec![t]
            }
            None => self.map.resources.keys().map(String::as_str).collect(),
        };
        // Spec P6.3: a page holds 1 to `MAX_HISTORY_PAGE` entries. A count
        // outside that range is refused, never raised, lowered or capped
        // (RCA-IN-2): it is the caller's error, and the message names it.
        if !(1..=MAX_HISTORY_PAGE).contains(&count) {
            return Err(StoreError::Unsupported(format!(
                "history count must be between 1 and {MAX_HISTORY_PAGE}"
            )));
        }
        if let Some(v) = since {
            let has_offset =
                v.ends_with(['Z', 'z']) || v.get(11..).is_some_and(|t| t.contains(['+', '-']));
            if !has_offset {
                return Err(StoreError::Unsupported(
                    "history since must be an RFC 3339 instant with an offset".to_string(),
                ));
            }
        }
        let since = since.map(since_cutoff);
        let filter = since.as_ref().map_or(String::new(), |(_, finer)| {
            // The cutoff is between two storable instants: the later one counts.
            let up = if *finer {
                " + interval '1 microsecond'"
            } else {
                ""
            };
            format!(" WHERE \"last_updated\" >= ($1::text)::timestamptz{up}")
        });
        let binds: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            since.iter().map(|(at, _)| at as _).collect();
        let s = &self.map.schema;
        let page = |hist: &str, bodies: &str, limit: i64| {
            format!(
                "SELECT \"version_id\", \
                 to_char(\"last_updated\" AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US'){bodies} \
                 FROM \"{s}\".\"{hist}\"{filter} \
                 ORDER BY \"last_updated\" DESC, \"version_id\" DESC, \"id\" DESC LIMIT {limit}"
            )
        };
        let targets = types
            .into_iter()
            .map(|t| {
                let hist = self.rm(t)?.find_table(TableKind::History);
                Ok((t, hist.expect("history").1.name.as_str()))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;

        // One snapshot (R4.5): a transaction that commits between two of these
        // statements would otherwise be on the page in part.
        let mut client = self.pool.get().await?;
        let tx = snapshot(&mut client).await?;
        // With several tables, their indexes say first how many versions each
        // has on the page: the bodies of the others need not be read.
        let mut wanted = vec![count; targets.len()];
        if targets.len() > 1 {
            let mut newest = Vec::new();
            for (table, (_, hist)) in targets.iter().enumerate() {
                for row in tx.query(&page(hist, "", count), &binds).await? {
                    newest.push((row.get::<_, String>(1), row.get::<_, i64>(0), table));
                }
            }
            wanted = shares(newest, targets.len(), count);
        }
        // Each entry with the UTC form of its stamp, which sorts as time does.
        let mut out: Vec<(String, (String, String, HistEntry))> = Vec::new();
        for ((t, hist), limit) in targets.into_iter().zip(wanted) {
            if limit == 0 {
                continue;
            }
            let bodies = ", \"id\", \"last_updated\"::text, \"op\", \"resource\"::text";
            let rows = tx.query(&page(hist, bodies, limit), &binds).await?;
            for row in rows {
                let version_id: i64 = row.get(0);
                let instant: String = row.get(1);
                let id: String = row.get(2);
                let last_updated: String = row.get(3);
                let op: String = row.get(4);
                let raw: Option<String> = row.get(5);
                let resource = match raw {
                    Some(txt) => Some(serde_json::from_str(&txt).map_err(|e| {
                        StoreError::Other(format!("history {t}/{id}/{version_id}: {e}"))
                    })?),
                    None => None,
                };
                let entry = (
                    t.to_string(),
                    id,
                    HistEntry {
                        version_id,
                        last_updated,
                        op: op.chars().next().unwrap_or('?'),
                        resource,
                    },
                );
                out.push((instant, entry));
            }
        }
        out.sort_by(|a, b| (&b.0, b.1.2.version_id).cmp(&(&a.0, a.1.2.version_id)));
        Ok(out.into_iter().map(|(_, entry)| entry).collect())
    }

    pub async fn history(&self, rtype: &str, id: &str) -> Result<Vec<HistEntry>, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let hist = &rm.find_table(TableKind::History).expect("history").1.name;
        let client = self.pool.get().await?;
        let rows = client
            .query(
                &format!(
                    "SELECT \"version_id\", \"last_updated\"::text, \"op\", \"resource\"::text \
                     FROM \"{s}\".\"{hist}\" WHERE \"id\" = $1 ORDER BY \"version_id\" DESC"
                ),
                &[&id],
            )
            .await?;
        rows.into_iter().map(hist_entry).collect()
    }

    /// Conditional create (`If-None-Exist`), atomic against concurrent
    /// requests with the same criteria (spec A7.10).
    ///
    /// Searching and then writing in two steps is a race: two concurrent
    /// conditional creates with identical criteria both find nothing and both
    /// create, which is how a patient ends up in the chart twice. The
    /// criteria are hashed into a transaction-scoped advisory lock, so
    /// same-criteria requests serialize while unrelated ones proceed freely,
    /// and the match and the write share one transaction.
    pub async fn conditional_create(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &Value,
    ) -> Result<CondCreate, StoreError> {
        self.conditional_create_audited(rtype, criteria, resource, &Audit::unattributed())
            .await
    }

    /// [`Store::conditional_create`], recording who is responsible.
    pub async fn conditional_create_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        resource: &Value,
        audit: &Audit,
    ) -> Result<CondCreate, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let ids = self.locked_match(&tx, rtype, criteria).await?;
        let out = match ids.len() {
            0 => {
                require_same_type(rtype, resource)?;
                CondCreate::Created(self.put_in_audited(&tx, resource, Some(0), audit).await?)
            }
            1 => CondCreate::Existing(ids.into_iter().next().expect("one")),
            _ => CondCreate::Multiple,
        };
        tx.commit().await?;
        Ok(out)
    }

    /// Conditional delete, atomic on the same terms as
    /// [`Store::conditional_create`].
    pub async fn conditional_delete(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
    ) -> Result<CondDelete, StoreError> {
        self.conditional_delete_audited(rtype, criteria, &Audit::unattributed())
            .await
    }

    /// [`Store::conditional_delete`], recording who is responsible.
    pub async fn conditional_delete_audited(
        &self,
        rtype: &str,
        criteria: &[(String, String)],
        audit: &Audit,
    ) -> Result<CondDelete, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut ids = self.locked_match(&tx, rtype, criteria).await?;
        let out = loop {
            let id = match ids.as_slice() {
                [] => break CondDelete::NoMatch,
                [id] => id.clone(),
                _ => break CondDelete::Multiple,
            };
            // The criteria lock only holds off requests with the same criteria.
            // Lock the matched resource, then match again, so that what is
            // deleted still matches (H5.4b): an update may have landed since.
            self.lock_current(&tx, self.rm(rtype)?, &id).await?;
            let again = self.locked_match(&tx, rtype, criteria).await?;
            if again != ids {
                ids = again;
                continue;
            }
            self.delete_in_audited(&tx, rtype, &id, audit).await?;
            break CondDelete::Deleted;
        };
        tx.commit().await?;
        Ok(out)
    }

    /// Take the criteria lock, then match — inside the caller's transaction.
    /// At most two ids are fetched: the interactions only distinguish none,
    /// one, and more than one.
    async fn locked_match(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rtype: &str,
        criteria: &[(String, String)],
    ) -> Result<Vec<String>, StoreError> {
        let rm = self.rm(rtype)?;
        require_criteria(criteria)?;
        let q = search::build_search_sql(&self.map, rm, criteria, 2, 0, &[], None)?;
        tx.execute(
            "SELECT pg_advisory_xact_lock($1)",
            &[&criteria_lock_key(&self.map.schema, rtype, criteria)],
        )
        .await?;
        let refs: Vec<&(dyn ToSql + Sync)> =
            q.binds.iter().map(|b| b as &(dyn ToSql + Sync)).collect();
        Ok(tx
            .query(&q.sql, &refs)
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    /// Delete: removes current rows, appends a delete marker to history.
    pub async fn delete(&self, rtype: &str, id: &str) -> Result<bool, StoreError> {
        self.delete_audited(rtype, id, &Audit::unattributed()).await
    }

    /// Take this id's writer lock, then read and row-lock its current version
    /// (`H5.4b`). `None` means there is no current version.
    ///
    /// The row lock alone does not serialize writers. A write replaces the base
    /// row, so a second writer waiting on it wakes to find nothing, and an id
    /// with no row has nothing to lock: updates failed on the primary key,
    /// create-if-absent losers saw a database error instead of a conflict, and
    /// a delete reported there was nothing to delete (audit F-121). The
    /// advisory lock is held on the id itself; each statement after it takes a
    /// fresh `READ COMMITTED` snapshot and so sees the winner's row.
    async fn lock_current(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rm: &ResourceMap,
        id: &str,
    ) -> Result<Option<i64>, StoreError> {
        let s = &self.map.schema;
        lock_key(tx, id_lock_key(s, &rm.name, id)).await?;
        let base = &rm.base_table().name;
        Ok(tx
            .query_opt(
                &format!(
                    "SELECT \"version_id\" FROM \"{s}\".\"{base}\" WHERE \"id\" = $1 FOR UPDATE"
                ),
                &[&id],
            )
            .await?
            .map(|r| r.get(0)))
    }

    async fn delete_in_audited(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rtype: &str,
        id: &str,
        audit: &Audit,
    ) -> Result<bool, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let base = &rm.base_table().name;
        let hist = rm
            .find_table(TableKind::History)
            .expect("history")
            .1
            .name
            .clone();
        let old = self.lock_current(tx, rm, id).await?;
        let Some(old) = old else {
            return Ok(false);
        };
        tx.execute(
            &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = $1"),
            &[&id],
        )
        .await?;
        let version = old
            .checked_add(1)
            .ok_or_else(|| StoreError::Unsupported("version_id overflow".into()))?;
        let tip = chain_tip(tx, s, &hist, id).await?;
        append_history(
            tx, s, &hist, id, version, "D", None, audit, &self.keys, &tip,
        )
        .await?;
        Ok(true)
    }

    /// Execute a search over compiled parameters. `params` are raw
    /// (name-or-name:modifier, value) pairs; returns matching ids in
    /// id order.
    pub async fn search(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
    ) -> Result<Vec<String>, StoreError> {
        Ok(self
            .search_full(rtype, params, count, offset, &[], false)
            .await?
            .ids)
    }

    /// Search with sort keys and an optional accurate total.
    pub async fn search_full(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[search::SortKey],
        want_total: bool,
    ) -> Result<SearchOutcome, StoreError> {
        self.search_page(rtype, params, count, offset, sort, want_total, None)
            .await
    }

    /// Search with an optional keyset cursor (`after_id`) for stable
    /// paging under the default id ordering.
    #[allow(clippy::too_many_arguments)]
    pub async fn search_page(
        &self,
        rtype: &str,
        params: &[(String, String)],
        count: i64,
        offset: i64,
        sort: &[search::SortKey],
        want_total: bool,
        after_id: Option<&str>,
    ) -> Result<SearchOutcome, StoreError> {
        let rm = self.rm(rtype)?;
        let q = search::build_search_sql(&self.map, rm, params, count, offset, sort, after_id)?;
        // Page and count are two statements; one snapshot keeps `_total`
        // consistent with the page it describes (spec R4.5).
        let mut client = self.pool.get().await?;
        let client = snapshot(&mut client).await?;
        let refs: Vec<&(dyn ToSql + Sync)> =
            q.binds.iter().map(|b| b as &(dyn ToSql + Sync)).collect();
        let rows = client.query(&q.sql, &refs).await?;
        let ids = rows.iter().map(|r| r.get(0)).collect();
        let total = if want_total {
            // The count query shares only the WHERE binds.
            Some(
                client
                    .query_one(&q.count_sql, &refs[..q.count_binds])
                    .await?
                    .get(0),
            )
        } else {
            None
        };
        Ok(SearchOutcome { ids, total })
    }

    /// Append one disclosure record (spec PR12.5).
    ///
    /// Reads are the interactions an audit asks about first, and they leave
    /// no other trace: nothing in the resource changes when someone looks at
    /// it.
    pub async fn log_access(&self, rec: &AccessRecord) -> Result<(), StoreError> {
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        client
            .execute(
                &format!(
                    "INSERT INTO \"{s}\".\"fhir_postgresql_access_log\" \
                       (\"request_id\", \"actor\", \"actor_source\", \"client\", \
                        \"interaction\", \"rtype\", \"id\", \"version_id\", \
                        \"outcome\", \"result_count\", \"reason\") \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
                ),
                &[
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
            .await?;
        Ok(())
    }

    /// Append many access records in one statement (PR12.6).
    ///
    /// One `INSERT` per disclosure costs a pool connection and a round trip on
    /// the read path, which is the price of the synchronous mode. Batching
    /// amortizes that: the arrays are unnested server-side, so a hundred
    /// records cost one round trip instead of a hundred.
    ///
    /// All-or-nothing by construction — a single statement either appends
    /// every record or none — so a partially written batch cannot leave the
    /// log claiming fewer disclosures than happened.
    pub async fn log_access_batch(&self, recs: &[AccessRecord]) -> Result<(), StoreError> {
        if recs.is_empty() {
            return Ok(());
        }
        let s = &self.map.schema;
        let request_id: Vec<Option<&str>> =
            recs.iter().map(|r| r.audit.request_id.as_deref()).collect();
        let actor: Vec<&str> = recs.iter().map(|r| r.audit.actor.as_str()).collect();
        let actor_source: Vec<Option<&str>> = recs
            .iter()
            .map(|r| r.audit.actor_source.as_deref())
            .collect();
        let client: Vec<Option<&str>> = recs.iter().map(|r| r.audit.client.as_deref()).collect();
        let interaction: Vec<&str> = recs.iter().map(|r| r.interaction.as_str()).collect();
        let rtype: Vec<Option<&str>> = recs.iter().map(|r| r.rtype.as_deref()).collect();
        let id: Vec<Option<&str>> = recs.iter().map(|r| r.id.as_deref()).collect();
        let version_id: Vec<Option<i64>> = recs.iter().map(|r| r.version_id).collect();
        let outcome: Vec<&str> = recs.iter().map(|r| r.outcome.as_str()).collect();
        let result_count: Vec<Option<i64>> = recs.iter().map(|r| r.result_count).collect();
        let reason: Vec<Option<&str>> = recs.iter().map(|r| r.audit.reason.as_deref()).collect();
        let client_conn = self.pool.get().await?;
        client_conn
            .execute(
                &format!(
                    "INSERT INTO \"{s}\".\"fhir_postgresql_access_log\" \
                       (\"request_id\", \"actor\", \"actor_source\", \"client\", \
                        \"interaction\", \"rtype\", \"id\", \"version_id\", \
                        \"outcome\", \"result_count\", \"reason\") \
                     SELECT * FROM unnest($1::text[], $2::text[], $3::text[], \
                       $4::text[], $5::text[], $6::text[], $7::text[], \
                       $8::bigint[], $9::text[], $10::bigint[], $11::text[])"
                ),
                &[
                    &request_id,
                    &actor,
                    &actor_source,
                    &client,
                    &interaction,
                    &rtype,
                    &id,
                    &version_id,
                    &outcome,
                    &result_count,
                    &reason,
                ],
            )
            .await?;
        Ok(())
    }

    /// Erase one resource and its history (GDPR Art. 17, spec M3.18).
    ///
    /// This is the one sanctioned exception to append-only history, and it is
    /// explicit rather than quiet: the resource's history rows are removed and
    /// replaced by a single tombstone recording who erased it, when, why, and
    /// the `row_hash` the chain ended on. An erased record therefore leaves a
    /// *verifiable hole* — `verify-audit` can still show that a chain existed
    /// and was deliberately terminated — rather than looking like a chain that
    /// never happened.
    ///
    /// What this cannot do is un-say the data: backups, replicas, and WAL
    /// archives still hold it until they age out. The book says so plainly;
    /// a deployment promising erasure has to mean the whole estate.
    pub async fn purge(
        &self,
        rtype: &str,
        id: &str,
        audit: &Audit,
    ) -> Result<PurgeReport, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let base = &rm.base_table().name;
        let hist = rm
            .find_table(TableKind::History)
            .expect("history")
            .1
            .name
            .clone();
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        // Scoped to this transaction: the guard refuses history DELETEs
        // everywhere else (M3.17).
        tx.batch_execute("SET LOCAL fhir_postgresql.erasure = 'on'")
            .await?;

        // Take the id's writer lock so a concurrent `put` cannot race between
        // reading the chain tip and erasing the rows (H5.4b).
        self.lock_current(&tx, rm, id).await?;

        // Both chains are terminated, not just SHA-256. A tombstone that
        // recorded one and left the other null would leave the second chain
        // with a hole at exactly the point an auditor looks hardest.
        let tip = chain_tip(&tx, s, &hist, id).await?;
        let Some(last_version) = tip.version else {
            return Ok(PurgeReport {
                versions_erased: 0,
                existed: false,
            });
        };

        // Current rows first: the child tables cascade from the base row.
        tx.execute(
            &format!("DELETE FROM \"{s}\".\"{base}\" WHERE \"id\" = $1"),
            &[&id],
        )
        .await?;
        let erased = tx
            .execute(
                &format!("DELETE FROM \"{s}\".\"{hist}\" WHERE \"id\" = $1 AND \"op\" <> 'X'"),
                &[&id],
            )
            .await?;
        // M3.18a: earlier tombstones stay. Nothing else left means nothing to
        // erase, so nothing is written.
        if erased == 0 {
            return Ok(PurgeReport {
                versions_erased: 0,
                existed: false,
            });
        }

        // The tombstone: op 'X', no resource, terminating both chains and
        // carrying its own keyed tag, so an erasure is itself attested.
        let tomb_version = last_version
            .checked_add(1)
            .ok_or_else(|| StoreError::Unsupported("version_id overflow".into()))?;
        append_history(
            &tx,
            s,
            &hist,
            id,
            tomb_version,
            "X",
            None,
            audit,
            &self.keys,
            &tip,
        )
        .await?;
        tx.commit().await?;
        // The type and a count only: an id and a free-text reason can identify a
        // person (`A7.11`, `O10.2`). The tombstone holds who and why.
        tracing::warn!(
            rtype,
            versions = erased,
            "erased a resource and its history (GDPR Art. 17)"
        );
        // The checkpoint takes its own connection, and this may be the only one.
        drop(client);
        // Checkpoint immediately after the one sanctioned deletion (M3.16c).
        // A witness taken here is what separates a recorded, intentional
        // removal from the unrecorded kind: without it, both look alike to
        // anyone comparing checkpoints later.
        self.emit_checkpoint("after-erasure").await;
        Ok(PurgeReport {
            versions_erased: erased,
            existed: true,
        })
    }

    /// A digest over every chain head in the schema — the witness value
    /// (spec M3.16b).
    ///
    /// Record this somewhere the database cannot reach. The MAC stops a row
    /// being *rewritten*, but an attacker with SQL write access can still
    /// delete rows wholesale, and a chain that no longer contains a version
    /// cannot report its absence. Comparing today's witness against one
    /// recorded yesterday is what makes truncation and mass deletion visible.
    ///
    /// The value covers `(resource type, id, last version, its two digests)`
    /// for every chain, ordered, so it changes if any chain loses a version,
    /// gains one, or has its head altered. Keyed when a key is configured, so
    /// the witness itself cannot be recomputed by whoever holds only the data.
    pub async fn chain_witness(&self) -> Result<String, StoreError> {
        use sha2::{Digest as _, Sha256};
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let mut acc = Sha256::new();
        let mut chains = 0u64;
        for rm in self.map.resources.values() {
            let Some((_, hist)) = rm.find_table(TableKind::History) else {
                continue;
            };
            let rows = client
                .query(
                    &format!(
                        "SELECT DISTINCT ON (\"id\") \"id\", \"version_id\", \
                                \"row_hash\", \"row_hash_sha3\" \
                         FROM \"{s}\".\"{}\" \
                         ORDER BY \"id\", \"version_id\" DESC",
                        hist.name
                    ),
                    &[],
                )
                .await?;
            for row in rows {
                let id: String = row.get(0);
                let version: i64 = row.get(1);
                let h256: Option<Vec<u8>> = row.get(2);
                let h3: Option<Vec<u8>> = row.get(3);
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
                chains += 1;
            }
        }
        let digest = acc.finalize();
        let body = format!("{chains}:{}", hex_encode(&digest));
        Ok(match self.keys.signing() {
            Some(k) => crate::chain::mac(k, None, body.as_bytes()),
            None => body,
        })
    }

    /// Counter-sign every history row under the current signing key
    /// (spec M3.16d), returning how many rows were signed.
    ///
    /// For retiring a key you can no longer trust — a suspected compromise —
    /// where keeping it loadable is not an option. Rotation alone is
    /// additive and needs none of this: old rows stay verifiable as long as
    /// the old key is kept.
    ///
    /// **Verification runs first, and any finding aborts the whole
    /// operation.** Re-signing rows that do not currently verify would
    /// launder forged history into the new key's authority, which is the
    /// one thing this must never do. The digests are unkeyed and do not settle
    /// it alone, so a row that no held key vouches for is signed only when
    /// `policy` states how many there are.
    ///
    /// Verification and signing are one `REPEATABLE READ` transaction, and
    /// each signature is made from the bytes that were verified. A row written
    /// meanwhile is neither counted nor signed.
    ///
    /// Counter-signatures are appended, never written over `row_mac`. The
    /// original tag is evidence: replacing it would destroy the record of
    /// what the retired key attested, and leave no way to distinguish a
    /// legitimate re-signing from a forged one.
    ///
    /// # Errors
    /// If no key is configured, if any chain fails verification, if `policy`
    /// does not cover the rows without a verified tag (the message gives the
    /// counts), or on a database error.
    pub async fn resign_history(
        &self,
        audit: &Audit,
        reason: &str,
        policy: crate::chain::ResignPolicy,
    ) -> Result<u64, StoreError> {
        const BATCH: usize = 1000;
        let Some(key) = self.keys.signing() else {
            return Err(StoreError::Other(
                "re-signing needs a signing key; pass --chain-key-file".into(),
            ));
        };
        let s = &self.map.schema;
        let mut client = self.pool.get().await?;
        let tx = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let checked = self.check_history(&tx, Some(key)).await?;
        if let Some(first) = checked.breaks.first() {
            return Err(StoreError::Other(format!(
                "refusing to re-sign: {} chain break(s) found, first {}/{} version {} [{}]: {}. \
                 Re-signing unverified history would give forged rows the new key's authority.",
                checked.breaks.len(),
                first.rtype,
                first.id,
                first.version_id,
                first.algorithm,
                first.detail
            )));
        }
        policy
            .permit(&checked.counts)
            .map_err(|e| StoreError::Other(e.to_string()))?;

        let insert = format!(
            "INSERT INTO \"{s}\".\"fhir_postgresql_countersign\" \
               (\"rtype\", \"id\", \"version_id\", \"row_mac\", \"actor\", \"reason\") \
             SELECT r, i, v, m, $5::text, $6::text \
             FROM unnest($1::text[], $2::text[], $3::bigint[], $4::text[]) AS new(r, i, v, m) \
             ON CONFLICT DO NOTHING"
        );
        for batch in checked.signatures.chunks(BATCH) {
            let rtypes: Vec<&str> = batch.iter().map(|x| x.rtype).collect();
            let ids: Vec<&str> = batch.iter().map(|x| x.id.as_str()).collect();
            let versions: Vec<i64> = batch.iter().map(|x| x.version_id).collect();
            let tags: Vec<&str> = batch.iter().map(|x| x.tag.as_str()).collect();
            tx.execute(
                &insert,
                &[&rtypes, &ids, &versions, &tags, &audit.actor, &reason],
            )
            .await?;
        }
        tx.commit().await?;
        // The checkpoint takes its own connection, and this may be the only one.
        drop(client);
        let signed = u64::try_from(checked.signatures.len())
            .map_err(|_| StoreError::Other("signature count overflow".into()))?;
        tracing::warn!(
            key_id = key.id(),
            actor = %audit.actor,
            %reason,
            rows = signed,
            unsigned_accepted = checked.counts.absent,
            unverifiable_accepted = checked.counts.unverifiable,
            "counter-signed history under a new key"
        );
        self.emit_checkpoint("after-resign").await;
        Ok(signed)
    }

    /// Compute a checkpoint and log it on the `audit_checkpoint` target
    /// (spec M3.16c).
    ///
    /// A deployment already shipping logs gets an external witness for free.
    /// The dedicated target lets an operator route and retain these on their
    /// own schedule, and the line carries only counts and digests — no PHI —
    /// so it may be kept far longer than ordinary application logs, and
    /// somewhere patient data must not go.
    ///
    /// This is only a witness if the logs land where the database cannot
    /// reach. Logs shipped off-host qualify; a log table in this same
    /// database does not, and nothing here can enforce that.
    pub async fn emit_checkpoint(&self, reason: &str) {
        match self.chain_witness().await {
            Ok(witness) => tracing::info!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                fhir_version = %self.map.fhir_version,
                keyed = self.keys.signing().is_some(),
                %reason,
                %witness,
                "chain checkpoint"
            ),
            // Never fatal: a checkpoint that cannot be taken must not stop
            // the server serving, but must be loud enough to notice.
            Err(e) => tracing::error!(
                target: "audit_checkpoint",
                schema = %self.map.schema,
                error = %e,
                %reason,
                "chain checkpoint failed"
            ),
        }
    }

    /// Recompute every history hash chain and report every break
    /// (spec M3.16), all of it in one snapshot.
    ///
    /// Rows written before the audit columns existed carry a null `row_hash`;
    /// they are reported as the point the chain begins, not as tampering —
    /// claiming a break where there is only history would train an operator
    /// to ignore the report.
    pub async fn verify_audit(&self) -> Result<Vec<ChainBreak>, StoreError> {
        let mut client = self.pool.get().await?;
        let tx = snapshot(&mut client).await?;
        let checked = self.check_history(&tx, None).await?;
        tx.commit().await?;
        Ok(checked.breaks)
    }

    /// Verify every history row the transaction sees, count the verdicts on
    /// their tags, and, given a key, sign the same bytes with it.
    async fn check_history(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        sign_with: Option<&crate::chain::ChainKey>,
    ) -> Result<CheckedHistory<'_>, StoreError> {
        use crate::chain::MacCheck;
        let s = &self.map.schema;
        let mut breaks = Vec::new();
        let mut counts = crate::chain::MacCounts::default();
        let mut signatures = Vec::new();
        // A schema predating the countersign table verifies as before.
        let has_countersigns = tx
            .query_one(
                "SELECT to_regclass($1) IS NOT NULL",
                &[&format!("\"{s}\".\"fhir_postgresql_countersign\"")],
            )
            .await?
            .get::<_, bool>(0);
        for rm in self.map.resources.values() {
            let Some((_, hist)) = rm.find_table(TableKind::History) else {
                continue;
            };
            // Rows in chain order. Recomputation happens in this process,
            // with the same `chain::preimage` the writer used, so the two
            // cannot drift into disagreeing about what was signed — and so
            // the database is never told the format.
            let rows = tx
                .query(
                    &format!(
                        "SELECT \"id\", \"version_id\", \
                                to_char(\"last_updated\" AT TIME ZONE 'UTC', \
                                        'YYYY-MM-DD HH24:MI:SS.US'), \
                                \"op\", (\"resource\")::text, \"actor\", \
                                \"prev_hash\", \"row_hash\", \
                                \"prev_hash_sha3\", \"row_hash_sha3\", \"row_mac\", \
                                \"actor_source\", \"client\", \"request_id\", \"reason\" \
                         FROM \"{s}\".\"{}\" ORDER BY \"id\", \"version_id\"",
                        hist.name
                    ),
                    &[],
                )
                .await?;
            let countersigns: std::collections::HashMap<(String, i64), String> = if has_countersigns
            {
                tx.query(
                    &format!(
                        "SELECT \"id\", \"version_id\", \"row_mac\" \
                             FROM \"{s}\".\"fhir_postgresql_countersign\" \
                             WHERE \"rtype\" = $1 ORDER BY \"seq\" ASC"
                    ),
                    &[&rm.name],
                )
                .await?
                .into_iter()
                .map(|r| ((r.get(0), r.get(1)), r.get(2)))
                .collect()
            } else {
                std::collections::HashMap::new()
            };
            let mut verifier = crate::chain::ChainVerifier::new(&self.keys);
            for row in rows {
                let id: String = row.get(0);
                let version_id: i64 = row.get(1);
                let ts_utc: String = row.get(2);
                let op: String = row.get(3);
                let resource: Option<String> = row.get(4);
                let actor: String = row.get(5);
                let prev_hash: Option<Vec<u8>> = row.get(6);
                let row_hash: Option<Vec<u8>> = row.get(7);
                let prev_sha3: Option<Vec<u8>> = row.get(8);
                let row_sha3: Option<Vec<u8>> = row.get(9);
                let row_mac: Option<String> = row.get(10);
                let actor_source: Option<String> = row.get(11);
                let client: Option<String> = row.get(12);
                let request_id: Option<String> = row.get(13);
                let reason: Option<String> = row.get(14);
                let by = crate::chain::Envelope {
                    actor: &actor,
                    actor_source: actor_source.as_deref(),
                    client: client.as_deref(),
                    request_id: request_id.as_deref(),
                    reason: reason.as_deref(),
                };

                // Canonicalized in Rust, exactly as the writer did (`M14.12`).
                let canon = resource.as_deref().map(canon_of);
                let countersign = countersigns
                    .get(&(id.clone(), version_id))
                    .map(String::as_str);
                let verdict = verifier.check_row(
                    &crate::chain::AuditRow {
                        rtype: &rm.name,
                        id: &id,
                        version_id,
                        last_updated: &ts_utc,
                        op: &op,
                        resource: canon.as_deref(),
                        by,
                        prev_sha256: prev_hash.as_deref(),
                        row_sha256: row_hash.as_deref(),
                        prev_sha3: prev_sha3.as_deref(),
                        row_sha3: row_sha3.as_deref(),
                        row_mac: row_mac.as_deref(),
                        countersign,
                    },
                    &mut breaks,
                );
                counts.record(&verdict);
                if let Some(key) = sign_with {
                    let pre =
                        crate::chain::preimage(&id, version_id, &ts_utc, &op, canon.as_deref(), by);
                    signatures.push(Signature {
                        rtype: &rm.name,
                        tag: crate::chain::mac(key, prev_hash.as_deref(), &pre),
                        id: id.clone(),
                        version_id,
                    });
                }
                match verdict {
                    MacCheck::Unverifiable { key_id } => {
                        tracing::warn!(
                            rtype = %rm.name, %id, version_id, %key_id,
                            "row is signed with a key this process does not hold; not checked"
                        );
                    }
                    MacCheck::Malformed => tracing::warn!(
                        rtype = %rm.name, %id, version_id,
                        "row_mac is not <key-id>:<hex>; not checked"
                    ),
                    MacCheck::Ok | MacCheck::Absent | MacCheck::Mismatch => {}
                }
            }
        }
        Ok(CheckedHistory {
            breaks,
            counts,
            signatures,
        })
    }

    /// The audit envelope of every history row for one resource, oldest
    /// first: `(version_id, actor, actor_source, client, request_id, reason)`.
    ///
    /// This is how an operator answers "who changed this record, and why".
    #[allow(clippy::type_complexity)]
    pub async fn raw_history_audit(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<
        Vec<(
            i64,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )>,
        StoreError,
    > {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let hist = &rm.find_table(TableKind::History).expect("history").1.name;
        let client = self.pool.get().await?;
        let rows = client
            .query(
                &format!(
                    "SELECT \"version_id\", \"actor\", \"actor_source\", \"client\", \
                            \"request_id\", \"reason\" \
                     FROM \"{s}\".\"{hist}\" WHERE \"id\" = $1 ORDER BY \"version_id\""
                ),
                &[&id],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
            .collect())
    }

    /// Disclosure records for one resource, oldest first:
    /// `(actor, interaction, outcome)`.
    ///
    /// This is how an operator answers "who has looked at this patient".
    /// Total disclosure-log rows — the observability hook `fhir-axum`'s
    /// tests use, matching `fhir-sqlite`'s method of the same name.
    pub async fn access_log_len(&self) -> Result<i64, StoreError> {
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let row = client
            .query_one(
                &format!("SELECT COUNT(*) FROM \"{s}\".\"fhir_postgresql_access_log\""),
                &[],
            )
            .await?;
        Ok(row.get(0))
    }

    pub async fn access_log_for(
        &self,
        rtype: &str,
        id: &str,
    ) -> Result<Vec<(String, String, String)>, StoreError> {
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let rows = client
            .query(
                &format!(
                    "SELECT \"actor\", \"interaction\", \"outcome\" \
                     FROM \"{s}\".\"fhir_postgresql_access_log\" \
                     WHERE \"rtype\" = $1 AND \"id\" = $2 ORDER BY \"seq\""
                ),
                &[&rtype, &id],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    /// Run arbitrary SQL against this schema. **Tests only** — it exists so
    /// the audit suite can play the attacker with direct database access,
    /// which is the threat the hash chain and the append-only trigger are
    /// there to answer.
    #[doc(hidden)]
    pub async fn execute_raw_for_test(&self, sql: &str) -> Result<(), StoreError> {
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        client
            .batch_execute(&format!("SET LOCAL search_path TO \"{s}\";\n{sql}"))
            .await?;
        Ok(())
    }

    /// `EXPLAIN` a compiled search under a **forced generic plan**, returning
    /// the plan lines. **Tests only.**
    ///
    /// The generic plan is the point: it is the plan PostgreSQL reuses once a
    /// statement has been executed a few times, and it is the one that cannot
    /// see parameter values. A prefix search written as `LIKE $1` degrades to
    /// a sequential scan there while looking fine in every hand-run `EXPLAIN`
    /// with a literal — which is how the first attempt at P6.6 passed review
    /// and would still have scanned the whole table in production.
    #[doc(hidden)]
    pub async fn explain_generic_for_test(
        &self,
        rtype: &str,
        params: &[(String, String)],
    ) -> Result<Vec<String>, StoreError> {
        let rm = self
            .map
            .resources
            .get(rtype)
            .ok_or_else(|| StoreError::Unsupported("unknown resource type".to_string()))?;
        let q = crate::search::build_search_sql(&self.map, rm, params, 100, 0, &[], None)?;
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        tx.batch_execute("SET LOCAL plan_cache_mode = force_generic_plan")
            .await?;
        let stmt = tx.prepare(&format!("EXPLAIN {}", q.sql)).await?;
        let binds: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = q
            .binds
            .iter()
            .map(|b| b as &(dyn tokio_postgres::types::ToSql + Sync))
            .collect();
        let rows = tx.query(&stmt, &binds).await?;
        Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
    }

    /// Whether this version's schema is installed in the database.
    pub async fn installed(&self) -> Result<bool, StoreError> {
        let client = self.pool.get().await?;
        let row = client
            .query_opt(
                "SELECT 1 FROM information_schema.schemata WHERE schema_name = $1",
                &[&self.map.schema],
            )
            .await?;
        Ok(row.is_some())
    }

    /// The (type, id) pairs referenced by `param` (a compiled reference
    /// search parameter) across the given resources — the _include lookup.
    pub async fn refs_of(
        &self,
        rtype: &str,
        ids: &[String],
        param: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        use fhir_postgresql_map::model::TargetKind;
        let rm = self.rm(rtype)?;
        let Some(def) = rm.search.iter().find(|d| d.code == param) else {
            return Err(StoreError::Other(format!(
                "unknown _include parameter {param:?}"
            )));
        };
        let s = &self.map.schema;
        let client = self.pool.get().await?;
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
            let table = &rm.tables[fhir_postgresql_map::model::index(t.table)].name;
            let id_col = if t.table == 0 { "\"id\"" } else { "\"rid\"" };
            let mut filter_clause = String::new();
            for (idx, f) in t.filter.iter().enumerate() {
                let param_no = idx.checked_add(2).ok_or_else(|| {
                    StoreError::Other("too many row filters in refs_of".to_string())
                })?;
                filter_clause.push_str(&format!(" AND \"{}\" = ${param_no}", f.col));
            }
            let sql = format!(
                "SELECT DISTINCT \"{c_type}\", \"{c_id}\" FROM \"{s}\".\"{table}\" \
                 WHERE {id_col} = ANY($1) AND \"{c_type}\" IS NOT NULL AND \"{c_id}\" IS NOT NULL{filter_clause}"
            );
            let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&ids];
            for f in &t.filter {
                params.push(&f.value);
            }
            let rows = client.query(&sql, &params).await?;
            for r in rows {
                let rt: String = r.get(0);
                let rid: String = r.get(1);
                if types.is_empty() || types.iter().any(|allowed| allowed == &rt) {
                    out.push((rt, rid));
                }
            }
        }
        if def.targets.is_empty() {
            return Err(StoreError::Other(format!(
                "search parameter {param:?} has no reference targets"
            )));
        }
        Ok(out)
    }

    /// Cheap connectivity probe for readiness checks.
    pub async fn ping(&self) -> Result<(), StoreError> {
        let client = self.pool.get().await?;
        client.query_one("SELECT 1", &[]).await?;
        Ok(())
    }

    /// All current resource ids of one type.
    pub async fn ids(&self, rtype: &str) -> Result<Vec<String>, StoreError> {
        let rm = self.rm(rtype)?;
        let s = &self.map.schema;
        let client = self.pool.get().await?;
        let rows = client
            .query(
                &format!(
                    "SELECT \"id\" FROM \"{s}\".\"{}\" ORDER BY \"id\"",
                    rm.base_table().name
                ),
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
}

/// Write one shredded resource's rows inside the caller's transaction.
///
/// `last_updated` is the time of the version being written, the same one its
/// history row carries. The `O10.4c` re-shred passes the stored value: carrying a resource
/// across a table-shape change is a representation change, not an edit, so
/// its timestamp must survive it (as must `version_id`, which the caller
/// already supplies).
async fn insert_shredded(
    tx: &tokio_postgres::Transaction<'_>,
    map: &RelMap,
    rm: &ResourceMap,
    id: &str,
    version: i64,
    out: &ShredOut,
    last_updated: &str,
) -> Result<(), StoreError> {
    let s = &map.schema;

    // Group element rows by table.
    let mut by_table: Vec<Vec<&fhir_postgresql_map::shred::Row>> =
        vec![Vec::new(); rm.tables.len()];
    for row in &out.rows {
        by_table[fhir_postgresql_map::model::index(row.table)].push(row);
    }

    for (ti, rows) in by_table.iter().enumerate() {
        if rows.is_empty() {
            continue;
        }
        let t = &rm.tables[ti];
        // The union of populated columns across this table's rows.
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for r in rows {
            for (n, _) in &r.cols {
                names.insert(n);
            }
        }
        let names: Vec<&str> = names.into_iter().collect();
        let types: Vec<ColTy> = names
            .iter()
            .map(|n| {
                t.cols
                    .iter()
                    .find(|c| c.name == **n)
                    .map(|c| c.ty)
                    .unwrap_or_else(|| {
                        panic!(
                            "shredded column {n:?} is not in table {:?} (kind {:?}); \
                             table has {:?}",
                            t.name,
                            t.kind,
                            t.cols.iter().map(|c| &c.name).collect::<Vec<_>>()
                        )
                    })
            })
            .collect();

        let (sys_cols, sys_vals): (&str, usize) = match t.kind {
            TableKind::Base => ("\"id\", \"version_id\", \"last_updated\"", 2),
            TableKind::Elem => ("\"rid\", \"ords\"", 2),
            _ => unreachable!("shred rows only target base/elem tables"),
        };

        // Chunk to stay far below the 65535-parameter protocol limit.
        let per_row = sys_vals + names.len();
        let chunk_rows = (30000 / per_row.max(1)).max(1);
        for chunk in rows.chunks(chunk_rows) {
            let mut sql = format!("INSERT INTO \"{s}\".\"{}\" ({sys_cols}", t.name);
            for n in &names {
                sql.push_str(&format!(", \"{n}\""));
            }
            sql.push_str(") VALUES ");
            let mut params: Vec<Box<dyn ToSql + Sync + Send>> = Vec::new();
            let mut ords_bufs: Vec<String> = Vec::new();
            for r in chunk {
                ords_bufs.push(fmt_ords(&r.ords));
            }
            for (ri, r) in chunk.iter().enumerate() {
                if ri > 0 {
                    sql.push_str(", ");
                }
                match t.kind {
                    TableKind::Base => {
                        params.push(Box::new(id.to_string()));
                        let p1 = params.len();
                        params.push(Box::new(version));
                        params.push(Box::new(last_updated.to_string()));
                        sql.push_str(&format!(
                            "(${p1}, ${}, (${}::text)::timestamptz",
                            p1 + 1,
                            p1 + 2
                        ));
                    }
                    TableKind::Elem => {
                        params.push(Box::new(id.to_string()));
                        let p1 = params.len();
                        params.push(Box::new(ords_bufs[ri].clone()));
                        sql.push_str(&format!("(${p1}, (${}::text)::smallint[]", p1 + 1));
                    }
                    _ => unreachable!(),
                }
                for (n, ty) in names.iter().zip(&types) {
                    let val = r.cols.iter().find(|(cn, _)| cn == *n).map(|(_, v)| v);
                    match val {
                        None => sql.push_str(", NULL"),
                        Some(v) => {
                            let image = match v {
                                SqlVal::Bool(b) => b.to_string(),
                                SqlVal::Int(n) => n.to_string(),
                                SqlVal::Num(x)
                                | SqlVal::Text(x)
                                | SqlVal::Ts(x)
                                | SqlVal::Date(x)
                                | SqlVal::Jsonb(x) => x.clone(),
                                // U4a: this path deliberately sends every
                                // value as text and casts it server-side, so
                                // the digest goes as PostgreSQL's `\x` hex
                                // input form and `::bytea` decodes it. The
                                // stored value is 32 binary bytes either way;
                                // only the wire representation is text.
                                SqlVal::Bytes(b) => format!("\\x{}", hex_encode(b)),
                            };
                            params.push(Box::new(image));
                            // ($n::text)::<type> keeps the wire type text.
                            sql.push_str(&format!(
                                ", (${}::text)::{}",
                                params.len(),
                                fhir_postgresql_map::ddl::col_sql(*ty)
                            ));
                        }
                    }
                }
                sql.push(')');
            }
            let refs: Vec<&(dyn ToSql + Sync)> = params
                .iter()
                .map(|b| b.as_ref() as &(dyn ToSql + Sync))
                .collect();
            tx.execute(&sql, &refs).await?;
        }
    }

    // Extension rows.
    if !out.ext.is_empty() {
        let t = rm
            .find_table(TableKind::Ext)
            .expect("ext table")
            .1
            .name
            .clone();
        for chunk in out.ext.chunks(3000) {
            let mut sql = format!(
                "INSERT INTO \"{s}\".\"{t}\" (\"rid\", \"path\", \"ords\", \"modifier\", \"ext_ord\", \"url\", \"leaf\", \"v_kind\", \"v_text\", \"v_num\", \"v_bool\") VALUES "
            );
            let mut params: Vec<Box<dyn ToSql + Sync + Send>> = Vec::new();
            for (ri, e) in chunk.iter().enumerate() {
                if ri > 0 {
                    sql.push_str(", ");
                }
                let (kind, text, num, boolv) = e.val.cols();
                let base = params.len();
                params.push(Box::new(id.to_string()));
                params.push(Box::new(e.path.clone()));
                params.push(Box::new(fmt_ords(&e.ords)));
                params.push(Box::new(e.modifier));
                params.push(Box::new(e.ext_ord));
                params.push(Box::new(e.url.clone()));
                params.push(Box::new(e.leaf.clone()));
                params.push(Box::new(kind.to_string()));
                params.push(Box::new(text.map(str::to_string)));
                params.push(Box::new(num.map(str::to_string)));
                params.push(Box::new(boolv));
                sql.push_str(&format!(
                    "(${}, ${}, (${}::text)::smallint[], ${}, ${}, ${}, ${}, ${}, ${}, (${}::text)::numeric, ${})",
                    base + 1, base + 2, base + 3, base + 4, base + 5, base + 6,
                    base + 7, base + 8, base + 9, base + 10, base + 11
                ));
            }
            let refs: Vec<&(dyn ToSql + Sync)> = params
                .iter()
                .map(|b| b.as_ref() as &(dyn ToSql + Sync))
                .collect();
            tx.execute(&sql, &refs).await?;
        }
    }

    // Spill rows.
    if !out.deep.is_empty() {
        let t = rm
            .find_table(TableKind::Deep)
            .expect("deep table")
            .1
            .name
            .clone();
        for chunk in out.deep.chunks(3000) {
            let mut sql = format!(
                "INSERT INTO \"{s}\".\"{t}\" (\"rid\", \"path\", \"ords\", \"leaf\", \"v_kind\", \"v_text\", \"v_num\", \"v_bool\") VALUES "
            );
            let mut params: Vec<Box<dyn ToSql + Sync + Send>> = Vec::new();
            for (ri, d) in chunk.iter().enumerate() {
                if ri > 0 {
                    sql.push_str(", ");
                }
                let (kind, text, num, boolv) = d.val.cols();
                let base = params.len();
                params.push(Box::new(id.to_string()));
                params.push(Box::new(d.path.clone()));
                params.push(Box::new(fmt_ords(&d.ords)));
                params.push(Box::new(d.leaf.clone()));
                params.push(Box::new(kind.to_string()));
                params.push(Box::new(text.map(str::to_string)));
                params.push(Box::new(num.map(str::to_string)));
                params.push(Box::new(boolv));
                sql.push_str(&format!(
                    "(${}, ${}, (${}::text)::smallint[], ${}, ${}, ${}, (${}::text)::numeric, ${})",
                    base + 1,
                    base + 2,
                    base + 3,
                    base + 4,
                    base + 5,
                    base + 6,
                    base + 7,
                    base + 8
                ));
            }
            let refs: Vec<&(dyn ToSql + Sync)> = params
                .iter()
                .map(|b| b.as_ref() as &(dyn ToSql + Sync))
                .collect();
            tx.execute(&sql, &refs).await?;
        }
    }

    // Contained resources.
    if !out.contained.is_empty() {
        let t = rm
            .find_table(TableKind::Contained)
            .expect("contained table")
            .1
            .name
            .clone();
        for (ord, v) in &out.contained {
            let json = serde_json::to_string(v).map_err(|e| StoreError::Other(e.to_string()))?;
            tx.execute(
                &format!(
                    "INSERT INTO \"{s}\".\"{t}\" (\"rid\", \"ord\", \"resource\") VALUES ($1, $2, ($3::text)::jsonb)"
                ),
                &[&id, ord, &json],
            )
            .await?;
        }
    }
    Ok(())
}

fn fmt_ords(ords: &[i16]) -> String {
    let inner: Vec<String> = ords.iter().map(|o| o.to_string()).collect();
    format!("{{{}}}", inner.join(","))
}

fn parse_ords(s: &str) -> Result<Vec<i16>, StoreError> {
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

use futures_util::future::join_all as futures_join_all;

#[cfg(test)]
mod tls_tests {
    #[test]
    fn a_since_cutoff_keeps_microseconds_and_says_what_it_cut() {
        for (since, want, finer) in [
            ("2026-12-25T07:00:00Z", "2026-12-25T07:00:00Z", false),
            (
                "2026-12-25T07:00:00.5+02:00",
                "2026-12-25T07:00:00.5+02:00",
                false,
            ),
            (
                "2026-12-25T07:00:00.123456Z",
                "2026-12-25T07:00:00.123456Z",
                false,
            ),
            (
                "2026-12-25T07:00:00.1234560Z",
                "2026-12-25T07:00:00.123456Z",
                false,
            ),
            (
                "2026-12-25T07:00:00.1234561Z",
                "2026-12-25T07:00:00.123456Z",
                true,
            ),
            (
                "2026-12-25T07:00:00.9999999-05:00",
                "2026-12-25T07:00:00.999999-05:00",
                true,
            ),
            (
                "2026-12-25 07:00:00.123456+00",
                "2026-12-25 07:00:00.123456+00",
                false,
            ),
        ] {
            assert_eq!(
                super::since_cutoff(since),
                (want.to_string(), finer),
                "{since}"
            );
        }
    }

    #[test]
    fn an_ordinal_image_is_read_exactly_or_refused() {
        assert_eq!(super::parse_ords("{}").expect("root"), [0_i16; 0]);
        assert_eq!(super::parse_ords("{1,-2}").expect("path"), [1, -2]);
        for bad in ["{1,x}", "{1,,2}", "{40000}"] {
            let err = super::parse_ords(bad).expect_err(bad).to_string();
            assert!(err.contains("bad ords image"), "{err}");
        }
    }

    #[test]
    fn the_database_tls_prefers_the_post_quantum_hybrid() {
        assert_eq!(
            super::tls_provider().kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }
}
