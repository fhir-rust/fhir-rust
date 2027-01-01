//! Bulk Data `$export` (`SV2.15`): the conformant async slice.
//!
//! The Bulk Data protocol *is* the async contract: kick-off answers `202`
//! with a `Content-Location`, the client polls that status URL, completion
//! lists NDJSON files, `DELETE` cancels and cleans up. This module serves
//! the system-level export only — `_type` filters it; `_since` and the
//! compartment-based `Patient/$export` are refused by name, not ignored
//! (`SV2.13`'s principle: a dropped filter returns more than was asked).
//!
//! Jobs run in-process on a spawned task and live in a registry; files are
//! written under a per-job directory and every file fetch is
//! disclosure-logged, the file and each resource in it — an export is the
//! largest disclosure this server can make, and `PR12` wants each one
//! recorded. Exported PHI on disk has a lifetime, counted from when the job
//! ends: a sweep on a timer and on each kick-off removes jobs past their TTL,
//! and retries any deletion that failed (`SV2.15a`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use axa::prelude::*;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Path, Query};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as AxumResponse};

use super::fhir::{
    disclose, disclose_all, disclosed, outcome, server_error, stamp_version, version_of,
    ServiceBase,
};

const NDJSON: &str = "application/fhir+ndjson";

/// One completed output file.
#[derive(Clone)]
struct Output {
    rtype: String,
    count: u64,
}

enum JobStatus {
    Running { done: usize, total: usize },
    Complete,
    Failed(String),
}

struct Job {
    version: String,
    request_url: String,
    transaction_time: String,
    status: JobStatus,
    outputs: Vec<Output>,
    dir: PathBuf,
    created: Instant,
    /// When the job completed or failed. Its lifetime is counted from here,
    /// so that one that runs longer than that is not lost (`SV2.15`).
    finished: Option<Instant>,
    cancelled: Arc<AtomicBool>,
}

impl Job {
    /// Whether the job ended longer ago than `ttl`.
    fn expired(&self, ttl: std::time::Duration) -> bool {
        self.finished.is_some_and(|at| at.elapsed() > ttl)
    }
}

/// Marks a job failed if its worker ends without saying how, as a panic would,
/// so that it does not stay running for ever.
struct Unfinished(String);

impl Drop for Unfinished {
    fn drop(&mut self) {
        let running = matches!(
            lock_jobs().get(&self.0).map(|job| &job.status),
            Some(JobStatus::Running { .. })
        );
        if running {
            fail(&self.0, "the export worker stopped before it finished");
        }
    }
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One running export's place under the limit (`SV2.15c`). The worker owns it,
/// so it is freed when the work ends, however it ends: a cancelled job counts
/// until its worker has stopped.
struct Slot(&'static AtomicUsize);

impl Slot {
    fn take(running: &'static AtomicUsize, limit: usize) -> Option<Self> {
        running
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < limit).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(running))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

static RUNNING_EXPORTS: AtomicUsize = AtomicUsize::new(0);

/// How long a shed kick-off is told to wait.
const EXPORT_RETRY_AFTER_SECS: &str = "30";

/// Where export files live: `FHIR_AXUM_EXPORT_DIR`, defaulting to a sibling
/// of the database file so tests and deployments stay self-contained.
fn export_root() -> Result<PathBuf, String> {
    crate::config::export_dir()
}

/// The export lifetime. `FHIR_AXUM_EXPORT_TTL_SECS` is validated at startup
/// (RCA-IN-4); an invalid value found here is an error, never the default.
fn ttl() -> Result<std::time::Duration, String> {
    crate::config::export_ttl_secs().map(std::time::Duration::from_secs)
}

/// A server fault whose detail names configuration: for the operator's log, not
/// the response (`SV2.7`).
fn misconfigured(why: &str) -> AxumResponse {
    tracing::error!(error = %why, "export is misconfigured");
    server_error("error", "internal error")
}

fn lock_jobs() -> std::sync::MutexGuard<'static, HashMap<String, Job>> {
    jobs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Directories awaiting deletion, by job id (`SV2.15a`). An entry leaves only
/// once its directory is gone. Lock order: [`jobs`] before this.
fn cleanups() -> &'static Mutex<HashMap<String, PathBuf>> {
    static CLEANUPS: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    CLEANUPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_cleanups() -> std::sync::MutexGuard<'static, HashMap<String, PathBuf>> {
    cleanups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Delete one recorded directory. The record is dropped on success or if the
/// directory is already absent; otherwise it stays for the next sweep.
fn clean_up(id: &str, dir: &std::path::Path) {
    let result = std::fs::remove_dir_all(dir);
    // `NotFound` can also name a child that vanished mid-walk, so ask about
    // the directory itself.
    let absent = || matches!(std::fs::symlink_metadata(dir), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    match result {
        Err(e) if !absent() => {
            tracing::error!(
                job = %id,
                error = %e,
                "export files could not be deleted; will retry"
            );
        }
        _ => {
            lock_cleanups().remove(id);
            tracing::info!(job = %id, "export files removed");
        }
    }
}

/// Remove jobs past their TTL, and their files, and retry every deletion that
/// has not yet succeeded. Exported PHI is a disclosure with a lifetime; nothing
/// here may outlive it silently.
async fn sweep_expired() -> Result<(), String> {
    let ttl = ttl()?;
    {
        let mut jobs = lock_jobs();
        let expired: Vec<String> = jobs
            .iter()
            .filter(|(_, j)| j.expired(ttl))
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            // Leaving the registry revokes access; the cleanup record is what
            // remembers the files.
            if let Some(job) = jobs.remove(&id) {
                tracing::info!(
                    job = %id,
                    age_secs = job.created.elapsed().as_secs(),
                    "export job expired; its status and files are gone"
                );
                job.cancelled.store(true, Ordering::Relaxed);
                lock_cleanups().insert(id, job.dir);
            }
        }
    }
    let pending: Vec<(String, PathBuf)> = lock_cleanups()
        .iter()
        .map(|(id, dir)| (id.clone(), dir.clone()))
        .collect();
    if !pending.is_empty() {
        tokio::task::spawn_blocking(move || {
            for (id, dir) in pending {
                clean_up(&id, &dir);
            }
        })
        .await
        .map_err(|e| format!("export cleanup task: {e}"))?;
    }
    Ok(())
}

/// Remove export directories under `root` that no live job owns.
///
/// The registry is in memory, so after a restart every directory a previous
/// process left is unreachable — no status URL resolves to it — yet still
/// holds exported PHI on disk with nothing left to expire it. Only
/// subdirectories named as a job id (a UUID) are touched: a misconfigured
/// `FHIR_AXUM_EXPORT_DIR` pointing somewhere shared must not cost anyone
/// their files. Returns how many were removed. A missing root is zero.
fn remove_orphans(
    root: &std::path::Path,
    live: &std::collections::HashSet<String>,
) -> std::io::Result<usize> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if uuid::Uuid::parse_str(name).is_err()
            || live.contains(name)
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        std::fs::remove_dir_all(entry.path())?;
        removed += 1;
    }
    Ok(removed)
}

/// At boot: delete what a previous process left behind (see
/// `remove_orphans`), then sweep expired jobs on a timer — every
/// `min(ttl, 60 s)` — rather than only when the next kick-off happens to
/// arrive, which on a quiet server could be never.
///
/// # Errors
/// If the TTL is invalid or the export directory cannot be read; both stop
/// the boot, because the alternative is PHI on disk with no lifetime.
pub fn start_retention() -> Result<(), String> {
    let ttl = ttl()?;
    let root = export_root()?;
    let live: std::collections::HashSet<String> = lock_jobs().keys().cloned().collect();
    let removed = remove_orphans(&root, &live)
        .map_err(|e| format!("export directory {}: {e}", root.display()))?;
    if removed > 0 {
        tracing::warn!(removed, "removed export files orphaned by a restart");
    }
    // Clamp to >= 1 s: `FHIR_AXUM_EXPORT_TTL_SECS=0` is valid (`config.rs`),
    // and `tokio::time::interval(Duration::ZERO)` panics.
    let every = ttl.clamp(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(60),
    );
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        loop {
            tick.tick().await;
            if let Err(message) = sweep_expired().await {
                tracing::error!(error = %message, "export sweep failed");
            }
        }
    });
    Ok(())
}

/// `GET /{version}/$export` — kick-off.
#[debug_handler]
async fn kickoff(
    Path(version): Path<String>,
    axum::Extension(ServiceBase(base)): axum::Extension<ServiceBase>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    // Authentication already succeeded in `require_credential` on `routes()`.
    // The Bulk Data kick-off SHALL carry `Prefer: respond-async`. A missing
    // preference is refused rather than defaulted: a client that did not ask
    // for the async contract would misread the 202.
    let prefers_async = headers
        .get("prefer")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|p| p.trim() == "respond-async"));
    if !prefers_async {
        return outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "invalid",
            "$export requires the header `Prefer: respond-async` (Bulk Data kick-off)",
        );
    }

    // Parameters: `_type` filters; everything else is refused by name.
    // Silently ignoring `_since` would return more than was asked for, which
    // is the failure SV2.13 exists to prevent.
    let mut types: Vec<String> = Vec::new();
    for (k, v) in &params {
        match k.as_str() {
            "_format" => {}
            "_type" => {
                for t in v.split(',').map(str::trim) {
                    if t.is_empty() {
                        return outcome(
                            StatusCode::BAD_REQUEST,
                            "error",
                            "invalid",
                            "_type requires a resource type in each list entry",
                        );
                    }
                    if !store.map().resources.contains_key(t) {
                        return outcome(
                            StatusCode::BAD_REQUEST,
                            "error",
                            "not-supported",
                            "_type names a resource type this version does not serve",
                        );
                    }
                    types.push(t.to_string());
                }
            }
            other => {
                return outcome(
                    StatusCode::BAD_REQUEST,
                    "error",
                    "not-supported",
                    &format!(
                        "$export does not support the parameter {other:?} \
                         (supported: _type); refusing rather than ignoring it"
                    ),
                );
            }
        }
    }
    if types.is_empty() {
        types = store.map().resources.keys().cloned().collect();
    }
    types.sort();
    types.dedup();

    if let Err(message) = sweep_expired().await {
        tracing::error!(error = %message, "export configuration is invalid");
        return server_error("error", "the export service is misconfigured");
    }

    let limit = match crate::config::export_max_jobs() {
        Ok(n) => n,
        Err(e) => return misconfigured(&e),
    };
    let Some(slot) = Slot::take(&RUNNING_EXPORTS, limit) else {
        let mut shed = outcome(
            StatusCode::SERVICE_UNAVAILABLE,
            "error",
            "throttled",
            "too many exports are running; retry later (SV2.15c)",
        );
        shed.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static(EXPORT_RETRY_AFTER_SECS),
        );
        return shed;
    };

    let id = uuid::Uuid::new_v4().to_string();
    let root = match export_root() {
        Ok(root) => root,
        Err(why) => return misconfigured(&why),
    };
    let dir = root.join(&id);
    if let Err(e) = create_private_dir(&dir) {
        tracing::error!(error = %e, "export directory could not be created");
        return server_error("error", "the export directory could not be created");
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    let job = Job {
        version: version.clone(),
        request_url: format!(
            "{base}{}",
            uri.path_and_query().map_or(uri.path(), |pq| pq.as_str())
        ),
        transaction_time: jiff::Timestamp::now().to_string(),
        status: JobStatus::Running {
            done: 0,
            total: types.len(),
        },
        outputs: Vec::new(),
        dir: dir.clone(),
        created: Instant::now(),
        finished: None,
        cancelled: Arc::clone(&cancelled),
    };
    lock_jobs().insert(id.clone(), job);

    let store = store.clone();
    let worker_id = id.clone();
    tokio::spawn(async move {
        let _slot = slot;
        let _unfinished = Unfinished(worker_id.clone());
        run_export(&store, &worker_id, &types, &dir, &cancelled).await;
    });

    let mut response_headers = HeaderMap::new();
    if let Ok(loc) = format!("{base}/{version}/$export-status/{id}").parse() {
        response_headers.insert(header::CONTENT_LOCATION, loc);
    }
    (StatusCode::ACCEPTED, response_headers).into_response()
}

/// Write the still-present resources from a listed page. Only cancellation
/// returns `None`. A deleted row leaves the rest of the page readable (SV2.15).
async fn write_page(
    store: &crate::store::AnyStore,
    rtype: &str,
    ids: &[String],
    dir: &std::path::Path,
    file: &mut Option<std::io::BufWriter<std::fs::File>>,
    cancelled: &AtomicBool,
) -> Result<Option<u64>, String> {
    use std::io::Write;
    let mut count = 0;
    for rid in ids {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(got) = store
            .get_versioned(rtype, rid)
            .await
            .map_err(|e| format!("reading {rtype}: {e}"))?
        else {
            continue;
        };
        let mut resource = got.resource;
        stamp_version(&mut resource, got.version_id, &got.last_updated);
        let f = match file {
            Some(f) => f,
            None => {
                let opened = create_private_file(&dir.join(format!("{rtype}.ndjson")))
                    .map_err(|e| format!("creating {rtype} file: {e}"))?;
                file.insert(std::io::BufWriter::new(opened))
            }
        };
        serde_json::to_writer(&mut *f, &resource)
            .map_err(std::io::Error::other)
            .and_then(|()| f.write_all(b"\n"))
            .map_err(|e| format!("writing {rtype} file: {e}"))?;
        count += 1;
    }
    Ok(Some(count))
}

/// The worker: page every requested type through the store, one NDJSON file
/// per type that has any resources. Each read is a store-level snapshot read;
/// the export as a whole is **not** one snapshot, and the spec says so.
async fn run_export(
    store: &crate::store::AnyStore,
    id: &str,
    types: &[String],
    dir: &std::path::Path,
    cancelled: &AtomicBool,
) {
    use std::io::Write;

    let mut outputs = Vec::new();
    for (i, rtype) in types.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            return; // DELETE already cleaned up the registry entry.
        }
        let mut count: u64 = 0;
        let mut file: Option<std::io::BufWriter<std::fs::File>> = None;
        let mut after: Option<String> = None;
        loop {
            let page = match store
                .search_page(rtype, &[], 500, 0, false, after.as_deref())
                .await
            {
                Ok(p) => p,
                Err(e) => return fail(id, &format!("listing {rtype}: {e}")),
            };
            let Some(last) = page.ids.last().cloned() else {
                break;
            };
            match write_page(store, rtype, &page.ids, dir, &mut file, cancelled).await {
                Ok(Some(written)) => count += written,
                Ok(None) => return,
                Err(e) => return fail(id, &e),
            }
            after = Some(last);
            if page.ids.len() < 500 {
                break;
            }
        }
        if let Some(mut f) = file {
            if let Err(e) = f.flush() {
                return fail(id, &format!("flushing {rtype} file: {e}"));
            }
        }
        if count > 0 {
            outputs.push(Output {
                rtype: rtype.clone(),
                count,
            });
        }
        if let Some(job) = lock_jobs().get_mut(id) {
            job.status = JobStatus::Running {
                done: i + 1,
                total: types.len(),
            };
        }
    }
    if let Some(job) = lock_jobs().get_mut(id) {
        job.outputs = outputs;
        job.status = JobStatus::Complete;
        job.finished = Some(Instant::now());
    }
}

fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Export files hold PHI: restrict the job directory to owner only.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Export NDJSON files hold PHI: owner read/write only (`0o600`).
        opts.mode(0o600);
    }
    opts.open(path)
}

fn fail(id: &str, internal_message: &str) {
    // Log the detailed cause internally, never returning raw store/IO errors
    // in the HTTP OperationOutcome (`SV2.7`), and remove any partial PHI files.
    tracing::error!(job = %id, error = %internal_message, "export failed");
    let dir = {
        let mut jobs = lock_jobs();
        if let Some(job) = jobs.get_mut(id) {
            job.status = JobStatus::Failed("export failed".to_string());
            job.finished = Some(Instant::now());
            lock_cleanups().insert(id.to_string(), job.dir.clone());
            Some(job.dir.clone())
        } else {
            None
        }
    };
    if let Some(dir) = dir {
        clean_up(id, &dir);
    }
}

/// `GET /{version}/$export-status/{job}` — poll, per the Bulk Data contract.
#[debug_handler]
async fn status(
    Path((version, id)): Path<(String, String)>,
    axum::Extension(ServiceBase(base)): axum::Extension<ServiceBase>,
) -> AxumResponse {
    // A bad `FHIR_AXUM_EXPORT_TTL_SECS` is a server fault, reported as one, not
    // disguised as "no such job".
    let max_age = match ttl() {
        Ok(t) => t,
        Err(e) => return misconfigured(&e),
    };
    let jobs = lock_jobs();
    let Some(job) = jobs
        .get(&id)
        .filter(|j| j.version == version && !j.expired(max_age))
    else {
        return outcome(
            StatusCode::NOT_FOUND,
            "error",
            "not-found",
            "no such export job",
        );
    };
    match &job.status {
        JobStatus::Running { done, total } => {
            let mut h = HeaderMap::new();
            if let Ok(v) = format!("{done}/{total} resource types").parse() {
                h.insert("x-progress", v);
            }
            (StatusCode::ACCEPTED, h).into_response()
        }
        JobStatus::Failed(message) => server_error("error", message),
        JobStatus::Complete => {
            let body = serde_json::json!({
                "transactionTime": job.transaction_time,
                "request": job.request_url,
                // Every file URL goes through the same PASETO gate as the API.
                "requiresAccessToken": true,
                "output": job.outputs.iter().map(|o| serde_json::json!({
                    "type": o.rtype,
                    "url": format!("{base}/{version}/$export-file/{id}/{}", o.rtype),
                    "count": o.count,
                })).collect::<Vec<_>>(),
                "error": [],
            });
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            )
                .into_response()
        }
    }
}

/// `DELETE /{version}/$export-status/{job}` — cancel or clean up.
#[debug_handler]
async fn cancel(Path((version, id)): Path<(String, String)>) -> AxumResponse {
    let dir = {
        let mut jobs = lock_jobs();
        let Some(job) = jobs.get(&id).filter(|j| j.version == version) else {
            return outcome(
                StatusCode::NOT_FOUND,
                "error",
                "not-found",
                "no such export job",
            );
        };
        job.cancelled.store(true, Ordering::Relaxed);
        let dir = job.dir.clone();
        lock_cleanups().insert(id.clone(), dir.clone());
        jobs.remove(&id);
        dir
    };
    // `202` whatever the outcome: access is already revoked, and a failed
    // deletion is logged and retried by the sweep (`SV2.15a`).
    if let Err(e) = tokio::task::spawn_blocking(move || clean_up(&id, &dir)).await {
        tracing::error!(error = %e, "export cleanup task failed; will retry");
    }
    StatusCode::ACCEPTED.into_response()
}

fn opened_output<T>(
    result: Result<std::io::Result<T>, tokio::task::JoinError>,
) -> Result<T, AxumResponse> {
    match result {
        Ok(Ok(value)) => Ok(value),
        // Retention can remove the file between the registry lookup and open.
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err(outcome(
            StatusCode::NOT_FOUND,
            "error",
            "not-found",
            "no such export output",
        )),
        Ok(Err(e)) => {
            tracing::error!(kind = ?e.kind(), "cannot open or inspect export output");
            Err(server_error("error", "internal error"))
        }
        Err(e) => {
            tracing::error!(
                cancelled = e.is_cancelled(),
                "export download worker failed"
            );
            Err(server_error("error", "internal error"))
        }
    }
}

/// How many resources of an export file are recorded at a time, and about how
/// many bytes of it are held while they are.
const RECORDED_ROWS: usize = 500;
const RECORDED_BYTES: usize = 1 << 20;

/// What the disclosure log needs of one line of an export file.
#[derive(serde::Deserialize)]
struct Line {
    id: String,
    meta: Option<LineMeta>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LineMeta {
    version_id: Option<String>,
}

/// The next lines of an export file, and a disclosure row for each resource.
fn next_lines(
    reader: &mut std::io::BufReader<std::fs::File>,
    audit: &fhir_sqlite_store::Audit,
    rtype: &str,
) -> std::io::Result<(Vec<u8>, Vec<fhir_sqlite_store::AccessRecord>)> {
    use std::io::BufRead as _;
    let mut bytes = Vec::new();
    let mut records = Vec::new();
    while records.len() < RECORDED_ROWS && bytes.len() < RECORDED_BYTES {
        let start = bytes.len();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        let line: Line = serde_json::from_slice(&bytes[start..])?;
        let version = line.meta.and_then(|m| m.version_id);
        records.push(disclosed(
            audit,
            "export",
            Some(rtype),
            Some(&line.id),
            version.and_then(|v| v.parse().ok()),
            1,
        ));
    }
    Ok((bytes, records))
}

/// The file as a response body that records each resource before it is sent
/// (`SV3.12`). A part that cannot be recorded is not sent: the download stops
/// short of its `Content-Length`.
fn recorded_body(
    file: std::fs::File,
    store: crate::store::AnyStore,
    audit: fhir_sqlite_store::Audit,
    rtype: String,
) -> Body {
    let state = Some((std::io::BufReader::new(file), store, audit, rtype));
    Body::from_stream(futures_util::stream::unfold(state, |state| async move {
        let (mut reader, store, audit, rtype) = state?;
        let read = tokio::task::spawn_blocking(move || {
            next_lines(&mut reader, &audit, &rtype).map(|part| (part, reader, audit, rtype))
        })
        .await;
        let ((bytes, records), reader, audit, rtype) = match read {
            Ok(Ok(read)) => read,
            Ok(Err(e)) => return Some((Err(e), None)),
            Err(e) => return Some((Err(std::io::Error::other(e)), None)),
        };
        if bytes.is_empty() {
            return None;
        }
        if disclose_all(&store, &records).await.is_err() {
            return Some((Err(std::io::Error::other("disclosure not recorded")), None));
        }
        Some((Ok(Bytes::from(bytes)), Some((reader, store, audit, rtype))))
    }))
}

/// `GET /{version}/$export-file/{job}/{rtype}` — one NDJSON output.
#[debug_handler]
async fn file(
    Path((version, id, rtype)): Path<(String, String, String)>,
    axum::Extension(audit): axum::Extension<fhir_sqlite_store::Audit>,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let max_age = match ttl() {
        Ok(t) => t,
        Err(e) => return misconfigured(&e),
    };
    let (path, count) = {
        let jobs = lock_jobs();
        let Some(job) = jobs.get(&id).filter(|j| {
            j.version == version && matches!(j.status, JobStatus::Complete) && !j.expired(max_age)
        }) else {
            return outcome(
                StatusCode::NOT_FOUND,
                "error",
                "not-found",
                "no such export output",
            );
        };
        let Some(output) = job.outputs.iter().find(|o| o.rtype == rtype) else {
            return outcome(
                StatusCode::NOT_FOUND,
                "error",
                "not-found",
                "no such export output",
            );
        };
        (job.dir.join(format!("{rtype}.ndjson")), output.count)
    };
    // Opened, not read: the file goes out in chunks (`SV2.15b`). A file that is
    // open stays readable if the job is cancelled or expires mid-download.
    let opened = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path)?;
        let length = file.metadata()?.len();
        Ok::<_, std::io::Error>((file, length))
    })
    .await;
    let (opened, length) = match opened_output(opened) {
        Ok(value) => value,
        Err(response) => return response,
    };
    // The whole file is a disclosure — count says how large a one. `None`
    // (unknown) when the count has no `i64`, never a wrong number.
    if let Err(r) = disclose(
        store,
        &audit,
        "export",
        Some(&rtype),
        None,
        None,
        "ok",
        i64::try_from(count).ok(),
    )
    .await
    {
        return r;
    }
    let body = recorded_body(opened, store.clone(), audit, rtype);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, NDJSON.to_string()),
            // A download cut short is then seen to be short.
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        body,
    )
        .into_response()
}

pub fn routes() -> Routes {
    routes_with_base(super::fhir::default_base())
}

pub(crate) fn routes_with_base(base: String) -> Routes {
    let mut routes = super::fhir::guarded(
        Routes::new()
            .add("/{version}/$export", get(kickoff))
            .add("/{version}/$export-status/{id}", get(status).delete(cancel))
            .add("/{version}/$export-file/{id}/{rtype}", get(file)),
    );
    let base = axum::Extension(ServiceBase(base.into()));
    for handler in &mut routes.handlers {
        handler.method = std::mem::take(&mut handler.method).layer(base.clone());
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::{remove_orphans, Slot};
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn download_distinguishes_absence_from_io_and_worker_failures() {
        use super::{opened_output, StatusCode};
        use std::io::{Error, ErrorKind};
        let missing = opened_output::<()>(Ok(Err(ErrorKind::NotFound.into()))).unwrap_err();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let worker = tokio::spawn(std::future::pending::<std::io::Result<()>>());
        worker.abort();
        let denied = Error::new(ErrorKind::PermissionDenied, "private-path-marker");
        for failure in [Ok(Err(denied)), worker.await] {
            let response = opened_output(failure).unwrap_err();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let outcome: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(outcome["issue"][0]["code"], "exception");
            assert!(!outcome.to_string().contains("private-path-marker"));
        }
    }

    /// `SV2.15c`: the limit is held while a job runs and freed when it ends.
    #[test]
    fn export_slots_are_bounded_and_freed() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let first = Slot::take(&RUNNING, 2);
        let second = Slot::take(&RUNNING, 2);
        assert!(first.is_some() && second.is_some());
        assert!(Slot::take(&RUNNING, 2).is_none(), "a third job over two");
        drop(first);
        assert!(Slot::take(&RUNNING, 2).is_some(), "the slot was not freed");
        assert!(Slot::take(&RUNNING, 0).is_none());
    }

    /// Orphaned job directories go; live jobs, non-UUID names and plain
    /// files stay. Mutation-verified: dropping the UUID check removes
    /// `keep-me`, dropping the live check removes the live job.
    #[test]
    fn orphaned_export_directories_are_removed_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("fhir-axum-orphans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let orphan = uuid::Uuid::new_v4().to_string();
        let live = uuid::Uuid::new_v4().to_string();
        let stray_file = uuid::Uuid::new_v4().to_string();
        for d in [&orphan, &live, &"keep-me".to_string()] {
            std::fs::create_dir_all(root.join(d)).expect("dir");
            std::fs::write(root.join(d).join("Patient.ndjson"), "{}\n").expect("file");
        }
        std::fs::write(root.join(&stray_file), "x").expect("file");

        let live_set = std::iter::once(live.clone()).collect();
        assert_eq!(remove_orphans(&root, &live_set).expect("sweep"), 1);
        assert!(!root.join(&orphan).exists(), "the orphan is removed");
        assert!(root.join(&live).exists(), "a live job is kept");
        assert!(
            root.join("keep-me").exists(),
            "a non-job name is never touched"
        );
        assert!(
            root.join(&stray_file).exists(),
            "a plain file is never touched"
        );

        let missing = root.join("absent");
        assert_eq!(
            remove_orphans(&missing, &live_set).expect("missing root"),
            0
        );
        // `remove_orphans` on a plain file surfaces ENOTDIR error.
        let not_a_dir = root.join("plain-file");
        std::fs::write(&not_a_dir, "x").expect("write");
        assert!(remove_orphans(&not_a_dir, &live_set).is_err());
        std::fs::remove_dir_all(&root).ok();

        // Cover `export_root` fallback when FHIR_AXUM_EXPORT_DIR is unset.
        std::env::remove_var("FHIR_AXUM_EXPORT_DIR");
        let fallback = super::export_root().expect("fallback export root");
        assert!(fallback.to_string_lossy().ends_with(".exports"));

        // The boot path: `start_retention` removes what a previous process
        // left under the configured root, then starts the sweeper. In this
        // test, not its own, because the variable is process-wide.
        let boot = std::env::temp_dir().join(format!("fhir-axum-boot-{}", std::process::id()));
        let left_behind = boot.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&left_behind).expect("dir");
        std::fs::write(left_behind.join("Patient.ndjson"), "{}\n").expect("file");
        std::env::set_var("FHIR_AXUM_EXPORT_DIR", &boot);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            super::start_retention().expect("boot sweep");
            assert!(!left_behind.exists(), "boot removes a previous export");
            // Let the sweeper take its first, immediate tick.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        });

        // A root that cannot be read stops the boot (PHI with no lifetime).
        let not_a_root = boot.join("a-file");
        std::fs::write(&not_a_root, "x").expect("file");
        std::env::set_var("FHIR_AXUM_EXPORT_DIR", &not_a_root);
        let refused = super::start_retention().expect_err("unreadable root");
        assert!(refused.starts_with("export directory "), "{refused}");
        std::env::remove_var("FHIR_AXUM_EXPORT_DIR");
        std::fs::remove_dir_all(&boot).ok();
    }

    /// The registry and the TTL variable are process-wide; tests that sweep
    /// take turns.
    static SWEEP_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn at() -> axum::Extension<super::ServiceBase> {
        axum::Extension(super::ServiceBase("http://unit".into()))
    }

    /// `SV3.12`, `SV2.15b`: an export file is recorded in parts, each before it
    /// is sent, and a part that cannot be recorded is not sent.
    #[tokio::test]
    async fn an_export_file_is_recorded_part_by_part_and_stops_where_it_cannot_be() {
        use super::*;
        use futures_util::StreamExt as _;

        let root = std::env::temp_dir().join(format!("fhir-axum-parts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("scratch");
        let mut map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|t, _| t == "Patient");
        let sqlite =
            fhir_sqlite_store::sqlite::SqliteStore::open(root.join("fhir.sqlite"), Arc::new(map))
                .await
                .expect("open");
        sqlite.init("sum").await.expect("init");
        let store = crate::store::AnyStore::Sqlite(Arc::new(sqlite));

        let count = 2 * RECORDED_ROWS + 1;
        let text: String = (0..count)
            .map(|n| {
                format!(
                    "{{\"resourceType\":\"Patient\",\"id\":\"p{n}\",\
                     \"meta\":{{\"versionId\":\"1\"}}}}\n"
                )
            })
            .collect();
        let path = root.join("Patient.ndjson");
        std::fs::write(&path, &text).expect("file");
        let body = || {
            let file = std::fs::File::open(&path).expect("open");
            let audit = fhir_sqlite_store::Audit::cli();
            recorded_body(file, store.clone(), audit, "Patient".into())
        };

        let sent = axum::body::to_bytes(body(), usize::MAX)
            .await
            .expect("whole");
        assert_eq!(sent, text.as_bytes());
        let rows = store.access_log_len().await.expect("log");
        assert_eq!(usize::try_from(rows), Ok(count));

        // The log refuses the first row of the second part.
        rusqlite::Connection::open(root.join("fhir-r5.sqlite"))
            .and_then(|c| {
                c.execute_batch(&format!(
                    "CREATE TRIGGER full BEFORE INSERT ON fhir_sqlite_access_log \
                     WHEN NEW.id = 'p{RECORDED_ROWS}' \
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;"
                ))
            })
            .expect("trigger");
        let mut parts = body().into_data_stream();
        let first = parts.next().await.expect("first").expect("recorded");
        let lines = first.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        assert_eq!(lines.count(), RECORDED_ROWS);
        let second = parts.next().await.expect("second");
        assert!(second.is_err(), "not recorded, so not sent");
        assert!(parts.next().await.is_none());
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// A worker that panics leaves its job failed, not running for ever.
    #[tokio::test]
    async fn a_worker_that_panics_leaves_its_job_failed() {
        use super::*;

        let _turn = SWEEP_TESTS.lock().await;
        let dir = std::env::temp_dir().join(format!("fhir-axum-panic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let id = uuid::Uuid::new_v4().to_string();
        lock_jobs().insert(
            id.clone(),
            Job {
                version: "r5".into(),
                request_url: "/r5/$export".into(),
                transaction_time: "2024-01-01T00:00:00Z".into(),
                status: JobStatus::Running { done: 0, total: 1 },
                outputs: vec![],
                dir: dir.clone(),
                created: Instant::now(),
                finished: None,
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        );
        let worker = Unfinished(id.clone());
        let ended = tokio::spawn(async move {
            let _unfinished = worker;
            panic!("a worker's panic");
        });
        assert!(ended.await.is_err());
        let res = status(Path(("r5".into(), id.clone())), at()).await;
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!dir.exists(), "its partial files are removed");
        lock_jobs().remove(&id);
    }

    /// `SV2.15a`: a directory that cannot be deleted is not forgotten.
    /// Access is revoked at once; a later sweep removes the files.
    #[cfg(unix)]
    #[tokio::test]
    async fn failed_export_cleanup_revokes_access_and_is_retried() {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;

        let _turn = SWEEP_TESTS.lock().await;
        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
        let root = std::env::temp_dir().join(format!("fhir-axum-retry-{}", std::process::id()));
        let mode = |dir: &std::path::Path, m: u32| {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m)).expect("chmod");
        };
        let job = |dir: &std::path::Path, finished: Instant| {
            std::fs::create_dir_all(dir).expect("dir");
            std::fs::write(dir.join("Patient.ndjson"), "{}\n").expect("file");
            let id = uuid::Uuid::new_v4().to_string();
            lock_jobs().insert(
                id.clone(),
                Job {
                    version: "r5".into(),
                    request_url: "/r5/$export".into(),
                    transaction_time: "2024-01-01T00:00:00Z".into(),
                    status: JobStatus::Complete,
                    outputs: vec![Output {
                        rtype: "Patient".into(),
                        count: 1,
                    }],
                    dir: dir.to_path_buf(),
                    created: finished,
                    finished: Some(finished),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            );
            id
        };
        let gone = |id: &str| {
            let id = id.to_string();
            async move { status(Path(("r5".into(), id)), at()).await.status() == StatusCode::NOT_FOUND }
        };

        let cancelled_dir = root.join("cancelled");
        let expired_dir = root.join("expired");
        let cancelled_id = job(&cancelled_dir, Instant::now());
        let expired_id = job(
            &expired_dir,
            Instant::now()
                .checked_sub(std::time::Duration::from_secs(7200))
                .expect("clock"),
        );
        // Not writable: the files inside cannot be unlinked.
        mode(&cancelled_dir, 0o500);
        mode(&expired_dir, 0o500);

        let res = cancel(Path(("r5".into(), cancelled_id.clone()))).await;
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        sweep_expired().await.expect("sweep");
        for (id, dir) in [(&cancelled_id, &cancelled_dir), (&expired_id, &expired_dir)] {
            assert!(
                dir.join("Patient.ndjson").exists(),
                "precondition: deletion failed (not running as root?)"
            );
            assert!(gone(id).await, "access is revoked while cleanup is pending");
            assert!(!lock_jobs().contains_key(id));
        }
        // Still failing: still remembered.
        sweep_expired().await.expect("sweep");

        mode(&cancelled_dir, 0o700);
        mode(&expired_dir, 0o700);
        sweep_expired().await.expect("sweep");
        assert!(!cancelled_dir.exists(), "retried after cancel");
        assert!(!expired_dir.exists(), "retried after expiry");
        assert!(gone(&cancelled_id).await && gone(&expired_id).await);

        // A failed export whose partial files cannot be removed is retried too.
        let failed_dir = root.join("failed");
        let failed_id = job(&failed_dir, Instant::now());
        mode(&failed_dir, 0o500);
        fail(&failed_id, "simulated io error");
        mode(&failed_dir, 0o700);
        sweep_expired().await.expect("sweep");
        assert!(!failed_dir.exists(), "retried after a failed export");

        lock_jobs().remove(&failed_id);
        std::env::remove_var("FHIR_AXUM_EXPORT_TTL_SECS");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn deletion_between_listing_and_reading_skips_only_the_missing_row() {
        use super::*;
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("fhir-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).expect("scratch");
        let mut map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("r5");
        map.resources.retain(|t, _| t == "Patient");
        let sqlite =
            fhir_sqlite_store::sqlite::SqliteStore::open(root.join("fhir.sqlite"), Arc::new(map))
                .await
                .expect("open");
        sqlite.init("sum").await.expect("init");
        let store = crate::store::AnyStore::Sqlite(Arc::new(sqlite));
        let audit = fhir_sqlite_store::Audit::cli();
        for id in ["a", "b", "c"] {
            let patient = serde_json::json!({"resourceType":"Patient", "id":id});
            store
                .put_audited(&patient, None, &audit)
                .await
                .expect("put");
        }
        let page = store
            .search_page("Patient", &[], 500, 0, false, None)
            .await
            .expect("list");
        assert_eq!(page.ids, ["a", "b", "c"]);
        assert!(store
            .delete_audited("Patient", "b", &audit)
            .await
            .expect("delete"));
        let mut file = None;
        let count = write_page(
            &store,
            "Patient",
            &page.ids,
            &root,
            &mut file,
            &AtomicBool::new(false),
        )
        .await
        .expect("write");
        assert_eq!(count, Some(2));
        file.expect("output").flush().expect("flush");
        let text = std::fs::read_to_string(root.join("Patient.ndjson")).expect("ndjson");
        let ids: Vec<_> = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("row")["id"].clone())
            .collect();
        assert_eq!(ids, ["a", "c"]);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// `SV2.15`: an export that cannot be finished says so and leaves no
    /// partial file; a cancelled one stops and writes nothing.
    #[tokio::test]
    async fn an_export_that_cannot_be_written_or_read_fails_and_leaves_no_files() {
        use super::*;
        use fhir_sqlite_store::sqlite::SqliteStore;

        let _turn = SWEEP_TESTS.lock().await;
        let root = std::env::temp_dir().join(format!("fhir-axum-unfit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        let mut map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|t, _| t == "Patient");
        let sqlite = SqliteStore::open(root.join("fhir.sqlite"), Arc::new(map));
        let sqlite = sqlite.await.expect("open");
        sqlite.init("sum").await.expect("init");
        let patient = serde_json::json!({"resourceType": "Patient", "id": "p",
                                         "name": [{"family": "Zzmarkzz"}]});
        let audit = fhir_sqlite_store::Audit::cli();
        sqlite.put(&patient, &audit).await.expect("put");
        let store = crate::store::AnyStore::Sqlite(Arc::new(sqlite));

        let export = |dir: PathBuf, cancelled: bool| {
            let store = store.clone();
            async move {
                let id = uuid::Uuid::new_v4().to_string();
                let cancelled = Arc::new(AtomicBool::new(cancelled));
                let job = Job {
                    version: "r5".into(),
                    request_url: "/r5/$export".into(),
                    transaction_time: "2024-01-01T00:00:00Z".into(),
                    status: JobStatus::Running { done: 0, total: 1 },
                    outputs: vec![],
                    dir: dir.clone(),
                    created: Instant::now(),
                    finished: None,
                    cancelled: cancelled.clone(),
                };
                lock_jobs().insert(id.clone(), job);
                run_export(&store, &id, &["Patient".into()], &dir, &cancelled).await;
                lock_jobs().remove(&id).expect("the job is still listed")
            }
        };

        let dir = root.join("whole");
        std::fs::create_dir_all(&dir).expect("dir");
        let job = export(dir.clone(), false).await;
        assert!(matches!(job.status, JobStatus::Complete));
        assert_eq!(job.outputs.len(), 1);
        assert!(dir.join("Patient.ndjson").exists());

        let dir = root.join("cancelled");
        std::fs::create_dir_all(&dir).expect("dir");
        let job = export(dir.clone(), true).await;
        assert!(matches!(job.status, JobStatus::Running { .. }));
        assert!(!dir.join("Patient.ndjson").exists());

        // Its directory is gone, so the file cannot be made.
        let job = export(root.join("absent"), false).await;
        assert!(matches!(job.status, JobStatus::Failed(_)));

        // A row that cannot be read back.
        rusqlite::Connection::open(root.join("fhir-r5.sqlite"))
            .and_then(|c| c.execute("UPDATE patient_name SET ords = 'x'", []))
            .expect("damage");
        let dir = root.join("unreadable");
        std::fs::create_dir_all(&dir).expect("dir");
        let job = export(dir.clone(), false).await;
        assert!(matches!(job.status, JobStatus::Failed(_)));
        assert!(job.outputs.is_empty() && !dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `SV2.15`: the lifetime is counted from when an export ends. One that
    /// took longer than its lifetime is still there to be fetched.
    #[tokio::test]
    async fn an_export_that_outlasts_its_lifetime_is_not_lost() {
        use super::*;

        let _turn = SWEEP_TESTS.lock().await;
        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
        let root = std::env::temp_dir().join(format!("fhir-axum-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        let mut map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled r5");
        map.resources.retain(|t, _| t == "Patient");
        let sqlite =
            fhir_sqlite_store::sqlite::SqliteStore::open(root.join("fhir.sqlite"), Arc::new(map))
                .await
                .expect("open");
        sqlite.init("sum").await.expect("init");
        let store = crate::store::AnyStore::Sqlite(Arc::new(sqlite));

        // Started two hours ago, and still going.
        let id = uuid::Uuid::new_v4().to_string();
        let dir = root.join(&id);
        std::fs::create_dir_all(&dir).expect("dir");
        let started = Instant::now()
            .checked_sub(std::time::Duration::from_secs(7200))
            .expect("clock");
        lock_jobs().insert(
            id.clone(),
            Job {
                version: "r5".into(),
                request_url: "/r5/$export".into(),
                transaction_time: "2024-01-01T00:00:00Z".into(),
                status: JobStatus::Running { done: 0, total: 1 },
                outputs: vec![],
                dir: dir.clone(),
                created: started,
                finished: None,
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        );
        let status_of =
            |id: String| async move { status(Path(("r5".into(), id)), at()).await.status() };
        sweep_expired().await.expect("sweep");
        assert_eq!(status_of(id.clone()).await, StatusCode::ACCEPTED, "running");
        assert!(dir.exists());

        // It ends now, so it has its whole lifetime left.
        run_export(
            &store,
            &id,
            &["Patient".into()],
            &dir,
            &AtomicBool::new(false),
        )
        .await;
        sweep_expired().await.expect("sweep");
        assert_eq!(status_of(id.clone()).await, StatusCode::OK, "completed");
        lock_jobs().remove(&id);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn sweep_expired_fail_and_running_status_paths_work() {
        use super::*;

        let _turn = SWEEP_TESTS.lock().await;

        let dir = std::env::temp_dir().join(format!("fhir-axum-exp-unit-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let expired_id = uuid::Uuid::new_v4().to_string();
        let failed_id = uuid::Uuid::new_v4().to_string();
        let running_id = uuid::Uuid::new_v4().to_string();

        let mk = |status: JobStatus, dir: PathBuf, created: Instant| Job {
            version: "r5".into(),
            request_url: "/r5/$export".into(),
            transaction_time: "2024-01-01T00:00:00Z".into(),
            outputs: vec![],
            dir,
            created,
            finished: (!matches!(status, JobStatus::Running { .. })).then_some(created),
            status,
            cancelled: Arc::new(AtomicBool::new(false)),
        };

        // Insert a running job & failed job and inspect `status` responses.
        {
            let mut map = lock_jobs();
            map.insert(
                running_id.clone(),
                mk(
                    JobStatus::Running { done: 1, total: 3 },
                    dir.join("run"),
                    Instant::now(),
                ),
            );
            map.insert(
                failed_id.clone(),
                mk(
                    JobStatus::Running { done: 0, total: 1 },
                    dir.join("fail"),
                    Instant::now(),
                ),
            );
        }
        std::fs::create_dir_all(dir.join("fail")).unwrap();
        fail(&failed_id, "simulated io error");
        fail("nonexistent-job-id", "ignored");
        assert!(!dir.join("fail").exists());

        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
        let run_resp = status(Path(("r5".into(), running_id.clone())), at()).await;
        assert_eq!(run_resp.status(), StatusCode::ACCEPTED);
        assert!(run_resp.headers().get("x-progress").is_some());

        let fail_resp = status(Path(("r5".into(), failed_id.clone())), at()).await;
        assert_eq!(fail_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "not-a-number");
        let bad_cfg_resp = status(Path(("r5".into(), running_id.clone())), at()).await;
        assert_eq!(bad_cfg_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bad_cfg_bytes = axum::body::to_bytes(bad_cfg_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let bad_cfg_text = String::from_utf8_lossy(&bad_cfg_bytes);
        assert!(!bad_cfg_text.contains("not-a-number"), "{bad_cfg_text}");
        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");

        // Trigger the `absent` / retry log branch of `clean_up` on an unwritable parent.
        let retry_dir = dir.join("locked-cleanup");
        create_private_dir(&retry_dir).unwrap();
        let sentinel = create_private_file(&retry_dir.join("phi.ndjson")).unwrap();
        drop(sentinel);
        let mut perms = std::fs::metadata(&retry_dir).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            perms.set_mode(0o500);
            std::fs::set_permissions(&retry_dir, perms).unwrap();
        }
        lock_cleanups().insert("locked-job".into(), retry_dir.clone());
        clean_up("locked-job", &retry_dir);
        assert!(lock_cleanups().contains_key("locked-job"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut restore = std::fs::metadata(&retry_dir).unwrap().permissions();
            restore.set_mode(0o700);
            std::fs::set_permissions(&retry_dir, restore).unwrap();
        }
        clean_up("locked-job", &retry_dir);
        assert!(!lock_cleanups().contains_key("locked-job"));

        // Insert an expired job with TTL = 0 and run `sweep_expired`.
        std::fs::create_dir_all(dir.join("exp")).unwrap();
        lock_jobs().insert(
            expired_id.clone(),
            mk(
                JobStatus::Complete,
                dir.join("exp"),
                Instant::now() - std::time::Duration::from_secs(5),
            ),
        );
        std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "0");
        sweep_expired().await.expect("sweep");
        assert!(!lock_jobs().contains_key(&expired_id));
        assert!(!dir.join("exp").exists());

        // Cleanup remaining entries & restore env.
        {
            let mut map = lock_jobs();
            map.remove(&running_id);
            map.remove(&failed_id);
        }
        std::env::remove_var("FHIR_AXUM_EXPORT_TTL_SECS");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
