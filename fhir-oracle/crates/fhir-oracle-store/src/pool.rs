//! A connection pool via the `oracle` crate's own `pool` module.
//!
//! # Live-verified, 2026-08-04 (**F-68**)
//!
//! Written 2026-08-04 with no Oracle Instant Client available in the build
//! environment, and for a time unverified beyond a clean compile (**F-66**).
//! Instant Client is now installed and `tests/oracle_store.rs` builds a pool
//! and checks connections out of it on every test run, live against
//! `gvenzl/oracle-free:23-slim-faststart` — 7 of 7 tests pass, 0 ignored.
//!
//! Unlike `tiberius` (`fhir-mssql`), which ships no pool at all, the `oracle`
//! crate wraps OCI's own session pooling directly — `oracle::pool::Pool` — so
//! there is no hand-written `bb8::ManageConnection` here. What this module
//! adds is only the DSN-to-builder translation and the error-type bridge.
//!
//! Every operation on `oracle::Connection` is **synchronous** (it calls into
//! ODPI-C, which calls into OCI, which blocks the OS thread on network I/O).
//! `fhir_oracle_store::oracle` wraps every call in `tokio::task::spawn_blocking`,
//! the same shape `fhir-sqlite` uses for `rusqlite` — the only other sync
//! driver among the six ports.

use std::sync::Arc;
use std::time::Duration;

use oracle::pool::{GetMode, Pool, PoolBuilder};

/// How long a request waits for a session before failing (M14.19a): less than the
/// time a server gives a request, so that the caller learns why.
const SESSION_WAIT: Duration = Duration::from_secs(20);

pub type OraclePool = Arc<Pool>;

/// Build a pool from Oracle's three-part credential, not a single DSN string.
///
/// Unlike the other five ports, there is no one-string connection form to
/// parse: `oracle::pool::PoolBuilder::new` takes `username`, `password`, and
/// `connect_string` (an Easy Connect string, `host:port/service_name`, or a
/// TNS alias) separately. `connect` in `oracle.rs` accepts them the same way
/// rather than inventing a fourth ADO-style dialect this project would then
/// have to document.
///
/// The credential is proved with one standalone connection first. A pool that
/// fails to build (a bad account or password, an unreachable server) can leave
/// Instant Client's session age-out thread running over freed state, which
/// kills the process with SIGSEGV in `kpuspConnAgeOut`; so a pool is only
/// attempted once a connection has succeeded. A failure that begins between
/// the two steps is not covered.
///
/// The pool is returned only once it has given out a session (`M14.19b`).
///
/// # Errors
/// If the connection or the pool cannot be established — including "library
/// not loaded" for `libclntsh` where no Oracle Instant Client is installed.
pub fn connect_pool(
    username: &str,
    password: &str,
    connect_string: &str,
) -> Result<OraclePool, crate::StoreError> {
    let pool_err = |e: oracle::Error| crate::StoreError::Pool(e.to_string());
    drop(oracle::Connection::connect(username, password, connect_string).map_err(pool_err)?);
    let mut builder = PoolBuilder::new(username, password, connect_string);
    // Small and fixed rather than tuned: this is unverified code with no
    // engine to tune against, and a wrong guess here is a performance
    // question, not a correctness one — unlike the query and DDL text, which
    // is why those get the annex's full attention and this does not.
    builder.min_connections(1).max_connections(10);
    // M14.19a: the driver's default, `NoWait`, fails a request the moment no
    // session is idle, so a burst larger than the pool errored.
    builder.get_mode(GetMode::TimedWait(SESSION_WAIT));
    let build = || {
        let pool = builder.build()?;
        match pool.get() {
            Ok(session) => drop(session),
            Err(e) => {
                // Never freed, for the reason above: its thread may still run.
                std::mem::forget(pool);
                return Err(e);
            }
        }
        Ok(pool)
    };
    let dead = |e: &oracle::Error| e.oci_code() == Some(DEAD_POOL);
    let pool = until_alive(build, dead, SESSION_WAIT).map_err(pool_err)?;
    Ok(Arc::new(pool))
}

/// `ORA-24416`, "invalid session pool name". On a busy machine Oracle's client can
/// give up opening a pool after 3 seconds and still report success. That pool has
/// no session and fails every request with this error, at once and for good
/// (`M14.19b`).
const DEAD_POOL: i32 = 24416;

/// Build again while what was built is `dead`, for at most `limit`.
fn until_alive<P, E>(
    mut build: impl FnMut() -> Result<P, E>,
    dead: impl Fn(&E) -> bool,
    limit: Duration,
) -> Result<P, E> {
    let started = std::time::Instant::now();
    loop {
        match build() {
            Err(e) if dead(&e) && started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(200));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, until_alive};

    /// Builds that give `results` in turn, then the last one again; and how many
    /// were made.
    fn builds(
        results: &[Result<&'static str, i32>],
        limit: Duration,
    ) -> (Result<&'static str, i32>, usize) {
        let mut made = 0;
        let build = || {
            made += 1;
            results[(made - 1).min(results.len() - 1)]
        };
        let got = until_alive(build, |e| *e == super::DEAD_POOL, limit);
        (got, made)
    }

    #[test]
    fn a_pool_that_opened_dead_is_built_again() {
        let long = Duration::from_secs(60);
        let dead = Err(super::DEAD_POOL);
        assert_eq!(builds(&[Ok("pool")], long), (Ok("pool"), 1));
        assert_eq!(builds(&[dead, dead, Ok("pool")], long), (Ok("pool"), 3));
        // Any other error is the answer.
        assert_eq!(builds(&[dead, Err(1017)], long), (Err(1017), 2));
        // One that stays dead is an error, not a store that can never work.
        assert_eq!(builds(&[dead], Duration::ZERO), (dead, 1));
        let (got, made) = builds(&[dead], Duration::from_millis(300));
        assert!(got == dead && made > 1, "{got:?} after {made}");
    }
}
