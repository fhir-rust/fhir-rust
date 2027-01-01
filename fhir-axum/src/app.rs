//! The application: settings, startup checks and the router.
//!
//! Plain functions over [`axa`]: nothing here is a framework hook, so the order
//! things happen in is the order they are written in [`run`].

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axa::{
    cli::{Cli, Command},
    config::{Config, Defaults, MB},
    routes::AppRoutes,
    server, AppContext, Environment, Error, Result,
};
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderValue, Request, StatusCode},
    middleware::Next,
    response::Response,
    Router,
};

use crate::controllers;
use crate::store::BackendSettings;

/// What this service runs with unless the environment says otherwise (`SV4.1`).
#[must_use]
pub fn defaults() -> Defaults {
    Defaults {
        // The FHIR stores are this service's own, not a database of axa's.
        database: "",
        port: 5150,
        // O10.8: a FHIR Bundle is legitimately large, so this is not small;
        // what it stops is a body that never ends.
        body_limit: 32 * MB,
        // O10.8: generous for a store call, short enough that a stuck request
        // cannot hold a connection indefinitely.
        request_timeout_seconds: Some(30),
        // This API is not for browsers: CORS would invite a credentialed
        // cross-origin request against PHI.
        cors_origins: Some(&[]),
        // Compressing attacker-influenced responses is the BREACH pattern.
        compression: Some(false),
        ..Defaults::default()
    }
}

// Axa accepts an Option-only lookup. Retain decoding errors until its
// parser returns so an unreadable value cannot select a default (SV4.1).
fn with_settings<T>(read: impl FnOnce(&dyn Fn(&str) -> Option<String>) -> Result<T>) -> Result<T> {
    let error = std::cell::OnceCell::new();
    let result = read(&|name| match crate::config::env_opt(name) {
        Ok(Some(value)) => Some(value),
        // Axa defaults to all interfaces in production. Require an explicit
        // BINDING to expose this listener beyond loopback.
        Ok(None) => (name == "BINDING").then(|| "127.0.0.1".to_string()),
        Err(e) => {
            error.get_or_init(|| e);
            None
        }
    });
    match error.into_inner() {
        Some(e) => Err(Error::Message(e)),
        None => result,
    }
}

/// The settings for `environment`, as [`run`] reads them.
///
/// # Errors
///
/// A setting that is refused, as in production an unreadable one is.
pub fn config(environment: &Environment) -> Result<Config> {
    with_settings(|lookup| Config::from_lookup(environment, &defaults(), lookup))
}

// Shared by check and start. No database, listener or process-global state.
fn validate_settings(config: &Config) -> Result<(BackendSettings, bool)> {
    // A setting under its old name would be ignored without a word, and the
    // default used in its place: an empty database among them.
    crate::config::refuse_old_names(std::env::vars_os().map(|(name, _)| name))
        .map_err(Error::Message)?;
    // The listener's transport posture first (SV3.11): a non-loopback bind of
    // this plain-HTTP listener needs the deployment's explicit acknowledgement
    // that TLS terminates upstream. Refusing here, before anything is served,
    // is the point — the same decide-deliberately-or-not-at-all shape as
    // O10.7's database rule.
    let acknowledged =
        crate::config::env_flag("FHIR_AXUM_TLS_TERMINATED_UPSTREAM").map_err(Error::Message)?;
    crate::auth::listener_posture(&config.server.binding, acknowledged).map_err(Error::Message)?;
    // PR12.5: a read whose disclosure cannot be recorded is refused,
    // unless the deployment has chosen otherwise, out loud.
    let fail_open = crate::config::disclosure_fail_open().map_err(Error::Message)?;
    crate::config::base_url().map_err(Error::Message)?;
    // Validate the export directory, lifetime, job limit, terminology, and
    // in-flight cap now, so a bad setting stops startup and `check` alike.
    crate::config::export_dir().map_err(Error::Message)?;
    crate::config::export_ttl_secs().map_err(Error::Message)?;
    crate::config::export_max_jobs().map_err(Error::Message)?;
    crate::config::max_in_flight().map_err(Error::Message)?;
    crate::admin::configured_bind().map_err(Error::Message)?;
    crate::terminology::validate_env().map_err(Error::Message)?;
    let settings = BackendSettings::from_env().map_err(Error::Message)?;
    // A wrong path would mount nothing, and say so only in a warning (SV4.1).
    let backend = settings.as_config();
    let assets = backend.assets_dir();
    if !std::path::Path::new(assets).is_dir() {
        return Err(Error::Message(format!(
            "FHIR_AXUM_ASSETS: {assets:?} is not a directory"
        )));
    }
    // `axa` would open it for its own health routes, which are not the ones
    // this service has (SV4.3): a port that answers nothing.
    if config.server.internal_port.is_some() {
        return Err(Error::Message(
            "INTERNAL_PORT: nothing is served there; the health, readiness and metrics \
             routes are on FHIR_AXUM_ADMIN_BIND (SV4.3)"
                .to_string(),
        ));
    }
    let prefix = format!("FHIR_{}", settings.engine().to_ascii_uppercase());
    crate::config::chain_keys(&prefix).map_err(|e| {
        Error::Message(format!("{prefix}_CHAIN_KEY / {prefix}_CHAIN_KEY_FILE: {e}"))
    })?;
    Ok((settings, fail_open))
}

/// Check the deployment and open everything a request needs, before the server
/// accepts traffic.
///
/// Failing here is deliberate. A store opened lazily leaves a broken instance
/// answering every request with an error while it looks alive.
///
/// Configured by environment rather than by feature flag, so a deployment can
/// point at a different database without a rebuild.
///
/// # Errors
///
/// Any setting, key, store or terminology release that cannot be used.
pub async fn prepare(ctx: &AppContext) -> Result<()> {
    let (settings, fail_open) = validate_settings(&ctx.config)?;
    if fail_open {
        tracing::warn!(
            "FHIR_AXUM_DISCLOSURE_FAIL_OPEN=true: content will be served even when its \
             disclosure cannot be recorded (PR12.5)"
        );
    }
    crate::controllers::fhir::set_disclosure_fail_open(fail_open);

    // Establish how principals are proven, before anything can be written.
    //
    // This fails the boot when the key is missing or unusable, and that is
    // the whole design: there is no unauthenticated mode to fall back to,
    // so a misconfigured deployment stops here rather than starting and
    // trusting whoever calls it.
    match crate::auth::init() {
        Ok(verifier) => {
            tracing::info!("authentication: PASETO v4.public required on every request");
            if !verifier.checks_audience() {
                tracing::warn!(
                    "{} is not set, so a token made for another service that the same key \
                     signs is accepted",
                    crate::auth::ENV_AUDIENCE
                );
            }
        }
        Err(e) => return Err(Error::Message(format!("authentication: {e}"))),
    }

    let backend = settings.engine();
    let assets = crate::config::env_or("FHIR_AXUM_ASSETS", "assets").map_err(Error::Message)?;
    match crate::store::init(settings.as_config()).await {
        Ok(v) if v.mounted().is_empty() => tracing::warn!(
            %backend, assets = %assets,
            "no installed FHIR schemas found; serving metadata only"
        ),
        Ok(v) => {
            tracing::info!(%backend, versions = ?v.mounted(), "FHIR stores mounted");
            // M3.16c: one witness per version before any write is accepted.
            for (_, store) in v.iter() {
                store.emit_witness("startup").await;
            }
        }
        Err(e) => return Err(Error::Message(format!("opening FHIR store: {e}"))),
    }

    // The SNOMED CT release behind the terminology operations (SV2.20):
    // loaded before traffic, and a configured release that will not load
    // stops the boot, for the store's reason above. Off the async
    // workers: a full edition takes a while to read.
    match tokio::task::spawn_blocking(crate::terminology::init_from_env)
        .await
        .map_err(|e| Error::Message(format!("loading SNOMED CT: {e}")))?
    {
        Ok(Some(concepts)) => tracing::info!(concepts, "SNOMED CT release loaded"),
        Ok(None) => {
            tracing::info!("no SNOMED CT release configured; terminology operations off")
        }
        Err(e) => return Err(Error::Message(e)),
    }

    // The admin plane — /health, /ready, /metrics — on its own listener
    // (SV4.3): operational endpoints must be exposable to an operations
    // network without exposing the FHIR API's PHI to it. Off unless
    // FHIR_AXUM_ADMIN_BIND is set.
    // Exported PHI has a lifetime across restarts too: remove what a
    // previous process orphaned, then expire on a timer.
    crate::controllers::export::start_retention().map_err(Error::Message)?;
    crate::admin::spawn_if_configured()
        .await
        .map_err(Error::Message)?;
    Ok(())
}

/// Concurrent-request gate enforcing edge load shedding (`SV4.2`).
#[derive(Clone)]
pub struct InFlightGate {
    in_flight: Arc<AtomicUsize>,
    limit: usize,
}

impl InFlightGate {
    /// Create a gate allowing at most `limit` simultaneous in-flight requests.
    ///
    /// # Panics
    ///
    /// Panics when `limit == 0` (`config::max_in_flight` enforces `>= 1` at startup).
    #[must_use]
    pub fn new(limit: usize) -> Self {
        assert!(limit >= 1, "in-flight limit must be >= 1");
        Self {
            in_flight: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    fn acquire(&self) -> Option<InFlightPermit> {
        self.in_flight
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < self.limit).then(|| n.checked_add(1)).flatten()
            })
            .ok()
            .map(|_| InFlightPermit(Arc::clone(&self.in_flight)))
    }

    /// Number of requests currently holding a permit.
    #[must_use]
    pub fn active(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }
}

struct InFlightPermit(Arc<AtomicUsize>);

impl Drop for InFlightPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long a shed request is told to wait (`Retry-After`, seconds) under `SV4.2`.
const OVERLOAD_RETRY_AFTER_SECS: &str = "1";

/// Middleware that sheds excess concurrent requests with `503`, `Retry-After`,
/// and a FHIR `OperationOutcome` before reaching any store call (`SV4.2`).
pub async fn shed_overload(
    State(gate): State<InFlightGate>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let Some(_permit) = gate.acquire() else {
        let mut resp = controllers::fhir::outcome(
            StatusCode::SERVICE_UNAVAILABLE,
            "error",
            "throttled",
            "server busy: too many concurrent requests",
        );
        resp.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_static(OVERLOAD_RETRY_AFTER_SECS),
        );
        return resp;
    };
    next.run(req).await
}

/// The issue code and text for an error some layer answered without an
/// `OperationOutcome`. The text names the kind of refusal only (`SV2.7`).
fn issue_for(status: StatusCode) -> (&'static str, &'static str) {
    match status {
        StatusCode::FORBIDDEN => ("forbidden", "the request was refused"),
        StatusCode::NOT_FOUND => ("not-found", "no such path"),
        StatusCode::METHOD_NOT_ALLOWED => (
            "not-supported",
            "the method is not supported at this path; see the Allow header",
        ),
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
            ("timeout", "the request took too long")
        }
        StatusCode::PAYLOAD_TOO_LARGE => ("too-long", "the request body is over the size limit"),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => {
            ("not-supported", "the request media type is not supported")
        }
        StatusCode::TOO_MANY_REQUESTS => ("throttled", "too many requests"),
        StatusCode::SERVICE_UNAVAILABLE => ("transient", "the service is unavailable"),
        s if s.is_server_error() => ("exception", "the server could not complete the request"),
        _ => ("processing", "the request was refused"),
    }
}

/// Middleware that gives every error an `OperationOutcome` (`SV2.6`).
///
/// The handlers already answer with one. The layers around them do not: a
/// method the path does not serve, a body over the limit, an unrouted path and
/// a refused cross-site write came back as `application/problem+json`, which a
/// FHIR client cannot read. The status and every other header (`Allow`,
/// `Retry-After`, the request id) are kept; only the body is replaced, and the
/// replaced body is never copied into the new one (`SV2.7`).
pub async fn fhir_errors(req: Request<Body>, next: Next) -> Response {
    let res = next.run(req).await;
    let status = res.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    let is_fhir = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/fhir+json"));
    if is_fhir {
        return res;
    }
    let (code, text) = issue_for(status);
    let (out_parts, body) = controllers::fhir::outcome(status, "error", code, text).into_parts();
    let (mut parts, _) = res.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::CONTENT_ENCODING);
    if let Some(content_type) = out_parts.headers.get(header::CONTENT_TYPE) {
        parts
            .headers
            .insert(header::CONTENT_TYPE, content_type.clone());
    }
    Response::from_parts(parts, body)
}

/// Every route, with edge load shedding (`SV4.2`) and request timing inside the
/// standard middleware.
///
/// `axa`'s health routes are left out on purpose: they would answer without a
/// credential (`SV3.1`). Health belongs to the admin listener (`SV4.3`).
///
/// # Errors
///
/// As [`AppRoutes::into_app_with`] or [`crate::config::max_in_flight`].
pub fn router(ctx: &AppContext) -> Result<Router> {
    let limit = crate::config::max_in_flight().map_err(Error::Message)?;
    router_with_max_in_flight(ctx, limit)
}

fn listener_url(binding: &str, port: u16) -> String {
    match binding.parse::<std::net::Ipv6Addr>() {
        Ok(addr) => format!("http://[{addr}]:{port}"),
        Err(_) => format!("http://{binding}:{port}"),
    }
}

#[test]
fn ipv6_listener_has_a_bracketed_authority() {
    assert_eq!(listener_url("::1", 5150), "http://[::1]:5150");
    assert_eq!(listener_url("[::1]", 5150), "http://[::1]:5150");
}

/// Build [`router`] with an explicit in-flight concurrency limit (`SV4.2`).
///
/// # Errors
///
/// If `max_in_flight == 0` or [`AppRoutes::into_app_with`] fails.
pub fn router_with_max_in_flight(ctx: &AppContext, max_in_flight: usize) -> Result<Router> {
    if max_in_flight == 0 {
        return Err(Error::string("FHIR_AXUM_MAX_IN_FLIGHT must be >= 1"));
    }
    let gate = InFlightGate::new(max_in_flight);
    let server = &ctx.config.server;
    let base = match crate::config::base_url().map_err(Error::Message)? {
        Some(base) => base,
        None => {
            let base = listener_url(&server.binding, server.port);
            if crate::config::env_flag("FHIR_AXUM_TLS_TERMINATED_UPSTREAM")
                .map_err(Error::Message)?
            {
                tracing::warn!(%base, "FHIR_AXUM_BASE_URL is not set, so Location and fullUrl name the listener behind the proxy");
            }
            base
        }
    };
    AppRoutes::empty()
        .add_route(controllers::home::routes())
        .add_route(controllers::fhir::routes_with_base(base.clone()))
        .add_route(controllers::export::routes_with_base(base))
        .add_route(controllers::terminology::routes())
        .into_app_with(ctx.clone(), |router| {
            Ok(router
                // An unrouted path is a plain 404. `axa`'s own fallback would
                // redirect a trailing slash, ahead of the credential check.
                .fallback(|| async { StatusCode::NOT_FOUND })
                // Shed excess concurrent requests before routing or storage (SV4.2).
                .layer(axum::middleware::from_fn_with_state(gate, shed_overload)))
        })
        // Outside `axa`'s own middleware, whose refusals are among those it
        // rewrites (SV2.6).
        .map(|router| {
            router
                .layer(axum::middleware::from_fn(fhir_errors))
                // Outermost, so that a request ended by the timeout is counted
                // as the client saw it (SV4.3).
                .layer(axum::middleware::from_fn(crate::admin::record))
        })
}

/// A prepared context and its router, as `start` builds them, without listening.
///
/// # Errors
///
/// As [`config`], [`prepare`] and [`router`].
pub async fn boot(environment: Environment) -> Result<(AppContext, Router)> {
    let config = config(&environment)?;
    let ctx = AppContext::new(environment, (), config);
    prepare(&ctx).await?;
    let router = router(&ctx)?;
    Ok((ctx, router))
}

/// Run one command line.
///
/// # Errors
///
/// A refused setting, a failed startup check, or a server that fails.
pub async fn run(cli: Cli) -> Result<()> {
    let environment = cli.environment();
    // `axa`'s `health` asks for a route this listener does not serve (SV4.3).
    if matches!(cli.command, Command::Health { .. }) {
        return Err(Error::string(
            "health is served by the admin listener (FHIR_AXUM_ADMIN_BIND), at /health and /ready",
        ));
    }
    let config = with_settings(|lookup| cli.config_from_lookup(&environment, &defaults(), lookup))?;
    if matches!(cli.command, Command::Check) {
        validate_settings(&config)?;
        crate::auth::Verifier::from_env().map_err(Error::Message)?;
        let report =
            with_settings(|lookup| axa::cli::check_report(&environment, &defaults(), lookup))?;
        print!("{report}");
        return Ok(());
    }
    axa::logger::init(env!("CARGO_CRATE_NAME"), &config.logger);
    let ctx = AppContext::new(environment, (), config);
    match cli.command {
        Command::Start { .. } => {
            prepare(&ctx).await?;
            server::serve(router(&ctx)?, &ctx.config.server).await
        }
        Command::Task { .. } => Err(Error::string("this service has no tasks")),
        Command::Db { .. } => Err(Error::string(
            "this service keeps its data in the FHIR stores, which its libraries manage",
        )),
        Command::Check | Command::Health { .. } => Ok(()), // Answered above.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SV2.6`: every refusal has a code of the FHIR `issue-type` value set.
    #[test]
    fn every_refusal_has_the_issue_type_code_of_its_kind() {
        for (status, code) in [
            (403, "forbidden"),
            (404, "not-found"),
            (405, "not-supported"),
            (408, "timeout"),
            (413, "too-long"),
            (415, "not-supported"),
            (429, "throttled"),
            (503, "transient"),
            (504, "timeout"),
            // The rest by class.
            (418, "processing"),
            (500, "exception"),
            (502, "exception"),
        ] {
            let status = StatusCode::from_u16(status).expect("status");
            assert_eq!(issue_for(status).0, code, "{status}");
        }
    }
}
