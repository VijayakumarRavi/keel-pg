//! PostgreSQL telemetry via the wire-protocol client.
//!
//! Queries `pg_stat_archiver` and other system views to expose Prometheus
//! metrics. The connection is established lazily on each call with strict
//! connection and statement timeouts so that telemetry probes never bottleneck
//! the PostgreSQL database or accumulate dangling connections during high load.

use std::time::Duration;

use anyhow::{Context, Result};
use tokio_postgres::{Client, NoTls};
use tracing::{debug, instrument};

/// Strict timeouts to prevent monitoring probes from impacting PostgreSQL performance.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub const STATEMENT_TIMEOUT_MS: u32 = 2000;
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(2500);

/// WAL archiver statistics from `pg_stat_archiver`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiverStats {
    pub archived_count: i64,
    pub failed_count: i64,
    pub last_failed_time: Option<String>,
    pub last_archive_time: Option<String>,
}

/// Consolidated engine telemetry containing archiver stats, recovery state, and active client connection counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostgresEngineStats {
    pub archiver: ArchiverStats,
    pub is_in_recovery: bool,
    pub active_connections: i64,
    pub replay_lsn_bytes: i64,
}

/// Consolidated telemetry probe: executes a single lightweight query over a short-lived connection
/// with strict timeouts (`statement_timeout = 2000ms`, `connect_timeout = 2s`, `default_transaction_read_only = on`).
///
/// This avoids connection churn, avoids table locks, and guarantees telemetry probes never
/// block or bottleneck PostgreSQL transactions during high load.
///
/// # Errors
/// Returns an error if connecting or querying fails or times out.
#[instrument(fields(host, port, user, database))]
pub async fn collect_engine_stats(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<PostgresEngineStats> {
    tokio::time::timeout(QUERY_TIMEOUT, async {
        let client = connect(host, port, user, database, password).await?;

        let row = client
            .query_one(
                "SELECT \
                   coalesce(a.archived_count, 0) AS archived_count, \
                   coalesce(a.failed_count, 0) AS failed_count, \
                   a.last_failed_time::text AS last_failed_time, \
                   a.last_archived_time::text AS last_archive_time, \
                   pg_is_in_recovery() AS is_in_recovery, \
                   (SELECT count(*)::bigint FROM pg_stat_activity WHERE state IS NOT NULL) AS active_conns, \
                   coalesce(pg_last_wal_replay_lsn() - '0/0'::pg_lsn, 0)::bigint \
                 FROM (SELECT 1) dummy \
                 LEFT JOIN pg_stat_archiver a ON true",
                &[],
            )
            .await
            .context("failed to query consolidated postgres engine stats")?;

        Ok(PostgresEngineStats {
            archiver: ArchiverStats {
                archived_count: row.get::<_, i64>(0),
                failed_count: row.get::<_, i64>(1),
                last_failed_time: row.get::<_, Option<String>>(2),
                last_archive_time: row.get::<_, Option<String>>(3),
            },
            is_in_recovery: row.get::<_, bool>(4),
            active_connections: row.get::<_, i64>(5),
            replay_lsn_bytes: row.get(6),
        })
    })
    .await
    .context("collect_engine_stats timed out")?
}

/// Open a temporary connection and query `pg_stat_archiver`.
///
/// # Errors
/// Returns an error if the connection or SQL query fails or times out.
pub async fn archiver_stats(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<ArchiverStats> {
    collect_engine_stats(host, port, user, database, password)
        .await
        .map(|s| s.archiver)
}

/// Returns `true` if PostgreSQL is in recovery (standby) mode.
///
/// # Errors
/// Returns an error if the connection or SQL query fails or times out.
pub async fn is_in_recovery(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<bool> {
    tokio::time::timeout(QUERY_TIMEOUT, async {
        let client = connect(host, port, user, database, password).await?;
        let row = client
            .query_one("SELECT pg_is_in_recovery()", &[])
            .await
            .context("failed to query pg_is_in_recovery()")?;
        Ok(row.get::<_, bool>(0))
    })
    .await
    .context("is_in_recovery query timed out")?
}

/// Query the number of active client connections to PostgreSQL.
///
/// # Errors
/// Returns an error if the connection or SQL query fails or times out.
pub async fn active_connections(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<i64> {
    collect_engine_stats(host, port, user, database, password)
        .await
        .map(|s| s.active_connections)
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

// Root cannot use peer authentication as the PostgreSQL role.
pub(super) fn probe_host(host: &str, port: u16, password: Option<&str>) -> String {
    if password.is_some() {
        host.to_owned()
    } else {
        resolve_socket_or_host(host, port)
    }
}

async fn connect(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
) -> Result<Client> {
    let effective_host = probe_host(host, port, password);
    let mut config = tokio_postgres::Config::new();
    config
        .host(&effective_host)
        .port(port)
        .user(user)
        .dbname(database)
        .connect_timeout(CONNECT_TIMEOUT)
        .options(format!(
            "-c statement_timeout={} -c default_transaction_read_only=on",
            STATEMENT_TIMEOUT_MS
        ));

    if let Some(pw) = password {
        config.password(pw);
    }

    let (client, connection) = tokio::time::timeout(CONNECT_TIMEOUT, config.connect(NoTls))
        .await
        .context("connection attempt timed out")?
        .with_context(|| format!("failed to connect to PostgreSQL at {}:{}", host, port))?;

    // Drive the connection in the background.
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            debug!(error = %e, "postgres connection closed");
        }
    });

    Ok(client)
}
