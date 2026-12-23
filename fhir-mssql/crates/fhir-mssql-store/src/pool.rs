//! A connection pool for `mssql`, which ships none of its own.
//!
//! `mysql_async` and `tokio-postgres` (via `deadpool-postgres`) both arrive
//! with pooling built in; `mssql` does not, and no `bb8`/`deadpool`
//! integration for it is mature enough to depend on for a store handling PHI.
//! `bb8` itself is driver-agnostic — [`ManageConnection`] is the entire
//! integration surface — so this is a from-scratch implementation rather than
//! a third-party one, and it is small enough to read in one sitting.

use std::num::NonZeroU32;

use bb8::ManageConnection;
use mssql_driver::{Client, Config};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub type Connection = Client<Compat<TcpStream>>;
pub type Pool = bb8::Pool<ConnectionManager>;

/// The most connections a pool opens unless the caller chooses.
pub const DEFAULT_MAX_CONNECTIONS: NonZeroU32 = NonZeroU32::new(10).expect("10 is not zero");

#[derive(Debug, Clone)]
pub struct ConnectionManager {
    config: Config,
}

impl ConnectionManager {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

impl ManageConnection for ConnectionManager {
    type Connection = Connection;
    type Error = mssql_driver::error::Error;

    async fn connect(&self) -> Result<Self::Connection, Self::Error> {
        let tcp = TcpStream::connect(self.config.get_addr()).await?;
        tcp.set_nodelay(true)?;
        Client::connect(self.config.clone(), tcp.compat_write()).await
    }

    async fn is_valid(&self, conn: &mut Self::Connection) -> Result<(), Self::Error> {
        // Check liveness AND reset connection state: if a prior task was
        // cancelled mid-transaction or mid-`purge`, a pooled connection must
        // never be handed out with an open transaction, `SNAPSHOT` isolation
        // left by `get` or `search_page` (M14.25a), or an armed
        // `fhir_mssql_erasure` session-context bypass.
        conn.simple_query(
            "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; \
             SET TRANSACTION ISOLATION LEVEL READ COMMITTED; \
             EXEC sp_set_session_context @key = N'fhir_mssql_erasure', @value = NULL; \
             SELECT 1",
        )
        .await?
        .into_row()
        .await?;
        Ok(())
    }

    fn has_broken(&self, _conn: &mut Self::Connection) -> bool {
        // mssql surfaces a broken connection through the next call's Result
        // rather than through a synchronous flag, so there is nothing to check
        // here without doing the async work `is_valid` already does. bb8 calls
        // this only as a fast pre-check; returning `false` defers entirely to
        // `is_valid`.
        false
    }
}

/// Give the driver the aws-lc-rs provider, whose first group is the hybrid
/// post-quantum `X25519MLKEM768`: `mssql` uses the process-wide provider and
/// falls back to `ring`, which has no such group. A provider the application
/// installed first is left in place.
///
/// This reaches only `Encrypt=strict` (TDS 8.0). The driver limits every other
/// encryption level to TLS 1.2, which has no post-quantum key exchange.
fn install_tls_provider() {
    // An error means one is already installed: theirs wins.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Build a pool from an ADO connection string.
///
/// `bb8::Builder::build` does not itself open a connection — found by running
/// `connect` against a deliberately dead port, which returned `Ok` and only
/// failed on first use. A store that constructs successfully and only fails
/// at first use is a worse diagnostic than a connection error at startup, so
/// this borrows and immediately releases one connection before returning,
/// turning an unreachable server into a `connect`-time error rather than a
/// surprise on whichever request happens to run first.
///
/// # Errors
/// If the connection string does not parse, or the pool cannot establish its
/// first connection.
pub async fn connect_pool(
    ado: &str,
    max_connections: NonZeroU32,
) -> Result<Pool, crate::StoreError> {
    install_tls_provider();
    let config = Config::from_ado_string(ado)
        .map_err(|e| crate::StoreError::Other(format!("bad DSN: {e}")))?;
    let pool = bb8::Pool::builder()
        .max_size(max_connections.get())
        .build(ConnectionManager::new(config))
        .await
        .map_err(|e| crate::StoreError::Pool(e.to_string()))?;
    pool.get()
        .await
        .map_err(|e| crate::StoreError::Pool(e.to_string()))?;
    Ok(pool)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_provider_the_driver_picks_up_prefers_the_post_quantum_hybrid() {
        super::install_tls_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().expect("installed");
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }
}
