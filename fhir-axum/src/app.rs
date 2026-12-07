//! The application: settings, startup checks and the router.
//!
//! Plain functions over [`axa`]: nothing here is a framework hook, so the order
//! things happen in is the order they are written in [`run`].

use axa::{
    cli::{Cli, Command},
    config::{Config, Defaults, MB},
    routes::AppRoutes,
    server, AppContext, Environment, Error, Result,
};
use axum::{http::StatusCode, Router};

use crate::controllers;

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

/// The environment variables, with loopback as the default listening address.
///
/// `axa` binds every interface in production. A FHIR API carrying PHI must not
/// appear there unless whoever deploys it says so with `BINDING`.
fn setting(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .or_else(|| (name == "BINDING").then(|| "127.0.0.1".to_string()))
}

/// The settings for `environment`, as [`run`] reads them.
///
/// # Errors
///
/// A setting that is refused, as in production an unreadable one is.
pub fn config(environment: &Environment) -> Result<Config> {
    Config::from_lookup(environment, &defaults(), setting)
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
    crate::auth::listener_posture(&ctx.config.server.binding, acknowledged)
        .map_err(Error::Message)?;
    // PR12.5: a read whose disclosure cannot be recorded is refused,
    // unless the deployment has chosen otherwise, out loud.
    let fail_open = crate::config::disclosure_fail_open().map_err(Error::Message)?;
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
        Ok(_) => tracing::info!("authentication: PASETO v4.public required on every request"),
        Err(e) => return Err(Error::Message(format!("authentication: {e}"))),
    }

    let db = crate::config::env_or("FHIR_AXUM_DB", "fhir.sqlite").map_err(Error::Message)?;
    let assets = crate::config::env_or("FHIR_AXUM_ASSETS", "assets").map_err(Error::Message)?;
    let backend = crate::config::env_or("FHIR_AXUM_BACKEND", "sqlite").map_err(Error::Message)?;
    let pg_dsn = crate::config::env_opt("FHIR_AXUM_PG_DSN").map_err(Error::Message)?;
    let cfg = match backend.as_str() {
        "sqlite" => crate::store::BackendConfig::Sqlite {
            db_path: &db,
            assets_dir: &assets,
        },
        "postgresql" => crate::store::BackendConfig::Postgres {
            dsn: pg_dsn.as_deref().ok_or_else(|| {
                Error::Message("FHIR_AXUM_BACKEND=postgresql needs FHIR_AXUM_PG_DSN".to_string())
            })?,
            assets_dir: &assets,
        },
        other => {
            return Err(Error::Message(format!(
                "unknown FHIR_AXUM_BACKEND {other:?} (sqlite | postgresql)"
            )));
        }
    };
    match crate::store::init(cfg).await {
        Ok(v) if v.mounted().is_empty() => tracing::warn!(
            %backend, assets = %assets,
            "no installed FHIR schemas found; serving metadata only"
        ),
        Ok(v) => tracing::info!(%backend, versions = ?v.mounted(), "FHIR stores mounted"),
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
    // Validate the export lifetime now, so a bad setting stops startup.
    crate::config::export_ttl_secs().map_err(Error::Message)?;
    crate::config::export_max_jobs().map_err(Error::Message)?;
    // Exported PHI has a lifetime across restarts too: remove what a
    // previous process orphaned, then expire on a timer.
    crate::controllers::export::start_retention().map_err(Error::Message)?;
    crate::admin::spawn_if_configured()
        .await
        .map_err(Error::Message)?;
    Ok(())
}

/// Every route, with the request timer inside the standard middleware.
///
/// `axa`'s health routes are left out on purpose: they would answer without a
/// credential (`SV3.1`). Health belongs to the admin listener (`SV4.3`).
///
/// # Errors
///
/// As [`AppRoutes::into_app_with`].
pub fn router(ctx: &AppContext) -> Result<Router> {
    AppRoutes::empty()
        .add_route(controllers::home::routes())
        .add_route(controllers::fhir::routes())
        .add_route(controllers::export::routes())
        .add_route(controllers::terminology::routes())
        .into_app_with(ctx.clone(), |router| {
            Ok(router
                // An unrouted path is a plain 404. `axa`'s own fallback would
                // redirect a trailing slash, ahead of the credential check.
                .fallback(|| async { StatusCode::NOT_FOUND })
                // Time every request into the admin plane's histogram (SV4.3).
                .layer(axum::middleware::from_fn(crate::admin::record)))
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
    // `check` opens nothing, so it works with the store missing.
    if let Some(answered) = axa::cli::answer_from(&cli, &environment, &defaults(), setting).await {
        return answered;
    }
    let config = cli.config_from_lookup(&environment, &defaults(), setting)?;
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
