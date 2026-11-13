//! PostgreSQL telemetry via the wire-protocol client.
//!
//! Queries `pg_stat_archiver` and other system views to expose Prometheus
//! metrics.  The connection is established lazily on each call — no
//! persistent connection pool is maintained.

use anyhow::{Context, Result};
use tokio_postgres::{Client, NoTls};
use tracing::{debug, instrument};

/// WAL archiver statistics from `pg_stat_archiver`.
#[derive(Debug, Clone, Default)]
pub struct ArchiverStats {
    pub archived_count: i64,
    pub failed_count: i64,
    pub last_failed_time: Option<String>,
    pub last_archive_time: Option<String>,
}

/// Open a temporary connection, query `pg_stat_archiver`, then close.
///
/// # Errors
/// Returns an error if the connection or SQL query fails.
#[instrument(fields(host, port, user, database))]
pub async fn archiver_stats(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<ArchiverStats> {
    let client = connect(host, port, user, database, password).await?;

    let row = client
        .query_one(
            "SELECT \
               archived_count, \
               failed_count, \
               last_failed_time::text, \
               last_archived_time::text \
             FROM pg_stat_archiver",
            &[],
        )
        .await
        .context("failed to query pg_stat_archiver")?;

    Ok(ArchiverStats {
        archived_count: row.get::<_, i64>(0),
        failed_count: row.get::<_, i64>(1),
        last_failed_time: row.get::<_, Option<String>>(2),
        last_archive_time: row.get::<_, Option<String>>(3),
    })
}

/// Returns `true` if PostgreSQL is in recovery (standby) mode.
///
/// # Errors
/// Returns an error if the connection or SQL query fails.
pub async fn is_in_recovery(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<bool> {
    let client = connect(host, port, user, database, password).await?;
    let row = client
        .query_one("SELECT pg_is_in_recovery()", &[])
        .await
        .context("failed to query pg_is_in_recovery()")?;
    Ok(row.get::<_, bool>(0))
}

/// Query the number of active client connections to PostgreSQL.
///
/// # Errors
/// Returns an error if the connection or SQL query fails.
pub async fn active_connections(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<i64> {
    let client = connect(host, port, user, database, password).await?;
    let row = client
        .query_one(
            "SELECT count(*)::bigint FROM pg_stat_activity WHERE state IS NOT NULL",
            &[],
        )
        .await
        .context("failed to query pg_stat_activity")?;
    Ok(row.get::<_, i64>(0))
}

/// Resolve Unix domain socket path if available, or fall back to the provided host string.
#[must_use]
pub fn resolve_socket_or_host(host: &str, port: u16) -> String {
    if host.starts_with('/') {
        return host.to_string();
    }
    let sock = format!("/var/run/postgresql/.s.PGSQL.{}", port);
    if std::path::Path::new(&sock).exists() {
        return "/var/run/postgresql".to_string();
    }
    host.to_string()
}

// ─────────────────────────────────────────────────────────────────────────────

async fn connect(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<Client> {
    let effective_host = resolve_socket_or_host(host, port);
    let mut config = tokio_postgres::Config::new();
    config
        .host(&effective_host)
        .port(port)
        .user(user)
        .dbname(database)
        .connect_timeout(std::time::Duration::from_secs(5));

    if let Some(pw) = password {
        config.password(pw);
    }

    let (client, connection) = config
        .connect(NoTls)
        .await
        .with_context(|| format!("failed to connect to PostgreSQL at {}:{}", host, port))?;

    // Drive the connection in the background.
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            debug!(error = %e, "postgres connection closed");
        }
    });

    Ok(client)
}
