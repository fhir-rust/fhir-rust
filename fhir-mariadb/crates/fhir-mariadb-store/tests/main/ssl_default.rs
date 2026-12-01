//! `O10.7`: the database connection carries PHI and MUST default to verifying
//! the server certificate — so an *unset* environment variable must not be
//! weaker than a set one.
//!
//! This lives here rather than in `src/ssl.rs` for one mechanical reason:
//! mutating the environment is `unsafe` in edition 2024, the crate declares
//! `#![forbid(unsafe_code)]`, and `forbid` cannot be lifted by an `allow`. An
//! integration test is a separate crate, so the rule that protects the library
//! does not have to be weakened to test the library. `fhir-postgresql` reached
//! the same arrangement first, in its own `tests/ssl_default.rs`.
//!
//! It runs without a database, deliberately. A security default should not be
//! gated behind having provisioned MARIADB, or it becomes another check that
//! silently skips (`T11.12`).

use fhir_mariadb_store::ssl::SslMode;

/// Unsets an environment variable for one test and restores it on drop.
///
/// The integration tests are folded into one binary (`tests/main.rs`), so a
/// bare `remove_var` here would leak into every later test in the process, such
/// as the upgrade suite, which then talks TLS to a plain server. Restoring on
/// drop keeps this test's premise local to it.
struct EnvGuard(&'static str, Option<std::ffi::OsString>);

impl EnvGuard {
    fn unset(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: the live suites run with --test-threads=1, so no other thread
        // reads the environment while it is changed.
        unsafe { std::env::remove_var(key) };
        Self(key, previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.1 {
            // SAFETY: as in `unset`.
            unsafe { std::env::set_var(self.0, value) };
        }
    }
}

/// Absent configuration must not be weaker than present configuration.
#[test]
fn an_unset_env_var_is_the_verifying_default() {
    let _env = EnvGuard::unset("FHIR_MARIADB_SSL_MODE");
    assert_eq!(
        SslMode::from_env().expect("unset is not an error"),
        SslMode::VerifyIdentity
    );
}
