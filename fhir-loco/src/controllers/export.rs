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
//! disclosure-logged — an export is the largest disclosure this server can
//! make, and `PR12` wants each one recorded. Exported PHI on disk has a
//! lifetime: a sweep on each kick-off removes jobs past their TTL.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use axum::extract::{OriginalUri, Path, Query};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as AxumResponse};
use loco_rs::prelude::*;

use super::fhir::{disclose, outcome, version_of};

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
    cancelled: Arc<AtomicBool>,
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Where export files live: `FHIR_LOCO_EXPORT_DIR`, defaulting to a sibling
/// of the database file so tests and deployments stay self-contained.
fn export_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("FHIR_LOCO_EXPORT_DIR") {
        return PathBuf::from(dir);
    }
    // RCA-IN-3: absent only (the database file's default name, as in app.rs)
    let mut db = std::env::var_os("FHIR_LOCO_DB").unwrap_or_else(|| "fhir.sqlite".into());
    db.push(".exports");
    PathBuf::from(db)
}

/// The export lifetime. `FHIR_LOCO_EXPORT_TTL_SECS` is validated at startup
/// (RCA-IN-4); an invalid value found here is an error, never the default.
fn ttl() -> Result<std::time::Duration, String> {
    crate::config::export_ttl_secs().map(std::time::Duration::from_secs)
}

fn lock_jobs() -> std::sync::MutexGuard<'static, HashMap<String, Job>> {
    jobs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Remove jobs past their TTL, and their files. Exported PHI is a disclosure
/// with a lifetime; nothing here may outlive it silently.
async fn sweep_expired() -> Result<(), String> {
    let ttl = ttl()?;
    let dirs_to_remove: Vec<(String, PathBuf)> = {
        let mut jobs = lock_jobs();
        let expired: Vec<String> = jobs
            .iter()
            .filter(|(_, j)| j.created.elapsed() > ttl)
            .map(|(id, _)| id.clone())
            .collect();
        let mut dirs = Vec::with_capacity(expired.len());
        for id in expired {
            if let Some(job) = jobs.remove(&id) {
                job.cancelled.store(true, Ordering::Relaxed);
                dirs.push((id, job.dir));
            }
        }
        dirs
    };
    if !dirs_to_remove.is_empty() {
        let _ = tokio::task::spawn_blocking(move || {
            for (id, dir) in dirs_to_remove {
                let _ = std::fs::remove_dir_all(&dir);
                tracing::info!(job = %id, "export job expired and was removed");
            }
        })
        .await;
    }
    Ok(())
}

/// Remove export directories under `root` that no live job owns.
///
/// The registry is in memory, so after a restart every directory a previous
/// process left is unreachable — no status URL resolves to it — yet still
/// holds exported PHI on disk with nothing left to expire it. Only
/// subdirectories named as a job id (a UUID) are touched: a misconfigured
/// `FHIR_LOCO_EXPORT_DIR` pointing somewhere shared must not cost anyone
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
/// [`remove_orphans`]), then sweep expired jobs on a timer — every
/// `min(ttl, 60 s)` — rather than only when the next kick-off happens to
/// arrive, which on a quiet server could be never.
///
/// # Errors
/// If the TTL is invalid or the export directory cannot be read; both stop
/// the boot, because the alternative is PHI on disk with no lifetime.
pub fn start_retention() -> Result<(), String> {
    let ttl = ttl()?;
    let root = export_root();
    let live: std::collections::HashSet<String> = lock_jobs().keys().cloned().collect();
    let removed = remove_orphans(&root, &live)
        .map_err(|e| format!("export directory {}: {e}", root.display()))?;
    if removed > 0 {
        tracing::warn!(removed, "removed export files orphaned by a restart");
    }
    // Clamp to >= 1 s: `FHIR_LOCO_EXPORT_TTL_SECS=0` is valid (`config.rs`),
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
                            &format!("_type names {t:?}, which this version does not serve"),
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
        return outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "error",
            "exception",
            "the export service is misconfigured",
        );
    }

    let id = uuid::Uuid::new_v4().to_string();
    let dir = export_root().join(&id);
    if let Err(e) = create_private_dir(&dir) {
        tracing::error!(error = %e, "export directory could not be created");
        return outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "error",
            "exception",
            "the export directory could not be created",
        );
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    let job = Job {
        version: version.clone(),
        request_url: uri
            .path_and_query()
            .map_or(uri.path(), |pq| pq.as_str())
            .to_owned(),
        transaction_time: jiff::Timestamp::now().to_string(),
        status: JobStatus::Running {
            done: 0,
            total: types.len(),
        },
        outputs: Vec::new(),
        dir: dir.clone(),
        created: Instant::now(),
        cancelled: Arc::clone(&cancelled),
    };
    lock_jobs().insert(id.clone(), job);

    let store = store.clone();
    let worker_id = id.clone();
    tokio::spawn(async move {
        run_export(&store, &worker_id, &types, &dir, &cancelled).await;
    });

    let mut response_headers = HeaderMap::new();
    if let Ok(loc) = format!("/{version}/$export-status/{id}").parse() {
        response_headers.insert(header::CONTENT_LOCATION, loc);
    }
    (StatusCode::ACCEPTED, response_headers).into_response()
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
            for rid in &page.ids {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                match store.get(rtype, rid).await {
                    Ok(Some(resource)) => {
                        let f = match &mut file {
                            Some(f) => f,
                            None => match create_private_file(&dir.join(format!("{rtype}.ndjson")))
                            {
                                Ok(f) => file.insert(std::io::BufWriter::new(f)),
                                Err(e) => {
                                    return fail(id, &format!("creating {rtype} file: {e}"));
                                }
                            },
                        };
                        if let Err(e) = serde_json::to_writer(&mut *f, &resource)
                            .map_err(std::io::Error::other)
                            .and_then(|()| f.write_all(b"\n"))
                        {
                            return fail(id, &format!("writing {rtype} file: {e}"));
                        }
                        count += 1;
                    }
                    // Deleted between listing and read: a race, not a failure.
                    Ok(None) => {}
                    Err(e) => return fail(id, &format!("reading {rtype}: {e}")),
                }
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
            Some(job.dir.clone())
        } else {
            None
        }
    };
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `GET /{version}/$export-status/{job}` — poll, per the Bulk Data contract.
#[debug_handler]
async fn status(Path((version, id)): Path<(String, String)>) -> AxumResponse {
    // A bad `FHIR_LOCO_EXPORT_TTL_SECS` is a server fault, reported as one, not
    // disguised as "no such job".
    let max_age = match ttl() {
        Ok(t) => t,
        Err(e) => return outcome(StatusCode::INTERNAL_SERVER_ERROR, "error", "exception", &e),
    };
    let jobs = lock_jobs();
    let Some(job) = jobs
        .get(&id)
        .filter(|j| j.version == version && j.created.elapsed() <= max_age)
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
        JobStatus::Failed(message) => outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "error",
            "exception",
            message,
        ),
        JobStatus::Complete => {
            let body = serde_json::json!({
                "transactionTime": job.transaction_time,
                "request": job.request_url,
                // Every file URL goes through the same PASETO gate as the API.
                "requiresAccessToken": true,
                "output": job.outputs.iter().map(|o| serde_json::json!({
                    "type": o.rtype,
                    "url": format!("/{version}/$export-file/{id}/{}", o.rtype),
                    "count": o.count,
                })).collect::<Vec<_>>(),
                "error": [],
            });
            match serde_json::to_string(&body) {
                Ok(json) => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json,
                )
                    .into_response(),
                Err(e) => {
                    tracing::error!(error = %e, "failed to serialize export manifest");
                    outcome(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "fatal",
                        "exception",
                        "internal serialization error",
                    )
                }
            }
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
        jobs.remove(&id);
        dir
    };
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir)).await;
    StatusCode::ACCEPTED.into_response()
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
        Err(e) => return outcome(StatusCode::INTERNAL_SERVER_ERROR, "error", "exception", &e),
    };
    let (path, count) = {
        let jobs = lock_jobs();
        let Some(job) = jobs.get(&id).filter(|j| {
            j.version == version
                && matches!(j.status, JobStatus::Complete)
                && j.created.elapsed() <= max_age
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
    match tokio::task::spawn_blocking(move || std::fs::read(&path)).await {
        Ok(Ok(bytes)) => {
            // The whole file is a disclosure — count says how large a one.
            // `None` (unknown) when the count has no `i64`, never a wrong number.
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
            (StatusCode::OK, [(header::CONTENT_TYPE, NDJSON)], bytes).into_response()
        }
        Ok(Err(_)) | Err(_) => outcome(
            StatusCode::NOT_FOUND,
            "error",
            "not-found",
            "no such export output",
        ),
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/{version}/$export", get(kickoff))
        .add("/{version}/$export-status/{id}", get(status).delete(cancel))
        .add("/{version}/$export-file/{id}/{rtype}", get(file))
        .layer(axum::middleware::from_fn(super::fhir::require_credential))
}

#[cfg(test)]
mod tests {
    use super::remove_orphans;

    /// Orphaned job directories go; live jobs, non-UUID names and plain
    /// files stay. Mutation-verified: dropping the UUID check removes
    /// `keep-me`, dropping the live check removes the live job.
    #[test]
    fn orphaned_export_directories_are_removed_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("fhir-loco-orphans-{}", std::process::id()));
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

        // Cover `export_root` fallback when FHIR_LOCO_EXPORT_DIR is unset.
        std::env::remove_var("FHIR_LOCO_EXPORT_DIR");
        let fallback = super::export_root();
        assert!(fallback.to_string_lossy().ends_with(".exports"));

        // The boot path: `start_retention` removes what a previous process
        // left under the configured root, then starts the sweeper. In this
        // test, not its own, because the variable is process-wide.
        let boot = std::env::temp_dir().join(format!("fhir-loco-boot-{}", std::process::id()));
        let left_behind = boot.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&left_behind).expect("dir");
        std::fs::write(left_behind.join("Patient.ndjson"), "{}\n").expect("file");
        std::env::set_var("FHIR_LOCO_EXPORT_DIR", &boot);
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
        std::env::set_var("FHIR_LOCO_EXPORT_DIR", &not_a_root);
        let refused = super::start_retention().expect_err("unreadable root");
        assert!(refused.starts_with("export directory "), "{refused}");
        std::env::remove_var("FHIR_LOCO_EXPORT_DIR");
        std::fs::remove_dir_all(&boot).ok();
    }

    #[tokio::test]
    async fn sweep_expired_fail_and_running_status_paths_work() {
        use super::*;

        let dir = std::env::temp_dir().join(format!("fhir-loco-exp-unit-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let expired_id = uuid::Uuid::new_v4().to_string();
        let failed_id = uuid::Uuid::new_v4().to_string();
        let running_id = uuid::Uuid::new_v4().to_string();

        let mk = |status: JobStatus, dir: PathBuf, created: Instant| Job {
            version: "r5".into(),
            request_url: "/r5/$export".into(),
            transaction_time: "2024-01-01T00:00:00Z".into(),
            status,
            outputs: vec![],
            dir,
            created,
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

        std::env::set_var("FHIR_LOCO_EXPORT_TTL_SECS", "3600");
        let run_resp = status(Path(("r5".into(), running_id.clone()))).await;
        assert_eq!(run_resp.status(), StatusCode::ACCEPTED);
        assert!(run_resp.headers().get("x-progress").is_some());

        let fail_resp = status(Path(("r5".into(), failed_id.clone()))).await;
        assert_eq!(fail_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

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
        std::env::set_var("FHIR_LOCO_EXPORT_TTL_SECS", "0");
        sweep_expired().await.expect("sweep");
        assert!(!lock_jobs().contains_key(&expired_id));
        assert!(!dir.join("exp").exists());

        // Cleanup remaining entries & restore env.
        {
            let mut map = lock_jobs();
            map.remove(&running_id);
            map.remove(&failed_id);
        }
        std::env::remove_var("FHIR_LOCO_EXPORT_TTL_SECS");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
