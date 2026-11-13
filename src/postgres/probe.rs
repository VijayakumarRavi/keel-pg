//! PostgreSQL readiness probe.
//!
//! Uses `pg_isready` via subprocess — this avoids implementing the full
//! PostgreSQL wire-protocol handshake in pure Rust and matches what the
//! existing shell entrypoint already does.  For metrics queries we use the
//! `tokio-postgres` client (see `stats.rs`).

use std::time::Duration;
use tokio::process::Command;
use tokio::time::{sleep, Instant};
use tracing::{debug, info, warn};

use anyhow::{bail, Context, Result};

/// Wait until PostgreSQL accepts connections, or return an error on timeout.
///
/// Polls every `poll_interval`, and returns an error if `timeout` elapses.
///
/// # Errors
/// Returns an error if PostgreSQL does not become ready within `timeout`.
pub async fn wait_for_ready(
    host: &str,
    port: u16,
    user: &str,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let mut attempts: u32 = 0;

    loop {
        attempts += 1;
        match probe_once(host, port, user).await {
            Ok(true) => {
                info!(attempts, "PostgreSQL is ready");
                return Ok(());
            }
            Ok(false) => {
                debug!(attempts, "PostgreSQL not ready yet");
            }
            Err(e) => {
                warn!(attempts, error = %e, "pg_isready probe error");
            }
        }

        if Instant::now() >= deadline {
            bail!(
                "PostgreSQL did not become ready within {:?} ({} attempts)",
                timeout,
                attempts
            );
        }

        sleep(poll_interval).await;
    }
}

/// Run `pg_isready` once.  Returns `Ok(true)` when accepting connections,
/// `Ok(false)` when rejecting, `Err` only on subprocess spawn failure.
pub async fn probe_once(host: &str, port: u16, user: &str) -> Result<bool> {
    let effective_host = crate::postgres::stats::resolve_socket_or_host(host, port);
    let status = Command::new("pg_isready")
        .args([
            "-h",
            &effective_host,
            "-p",
            &port.to_string(),
            "-U",
            user,
            "-q",
        ])
        .status()
        .await
        .map_err(|e| anyhow::anyhow!("failed to run pg_isready: {}", e))?;

    // pg_isready exit codes:
    //   0 = accepting connections
    //   1 = rejecting connections
    //   2 = no response
    //   3 = no attempt made (bad args)
    Ok(status.code() == Some(0))
}

/// Query probe: connects to PostgreSQL via TCP or Unix domain socket and executes `SELECT 1;`.
///
/// Returns `Ok(())` if PostgreSQL is actively accepting queries.
///
/// # Errors
/// Returns an error if the connection fails, `SELECT 1;` fails, or `timeout` expires.
pub async fn query_probe(
    host: &str,
    port: u16,
    user: &str,
    database: &str,
    password: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    let effective_host = crate::postgres::stats::resolve_socket_or_host(host, port);
    tokio::time::timeout(timeout, async {
        let mut config = tokio_postgres::Config::new();
        config
            .host(&effective_host)
            .port(port)
            .user(user)
            .dbname(database)
            .connect_timeout(Duration::from_secs(2));

        if let Some(pw) = password {
            config.password(pw);
        }

        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .with_context(|| format!("failed to connect to PostgreSQL at {}:{}", host, port))?;

        tokio::spawn(async move {
            if let Err(e) = connection.await {
                debug!(error = %e, "postgres query probe connection closed");
            }
        });

        client
            .simple_query("SELECT 1;")
            .await
            .context("failed to execute 'SELECT 1;'")?;

        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("postgresql query probe timed out after {:?}", timeout))?
}

#[cfg(test)]
mod tests {
    // Unit tests for probe logic that don't require a live PostgreSQL.
    // Live readiness tests are in tests/health_test.rs.

    use super::*;

    #[tokio::test]
    async fn test_probe_non_listening_port_returns_ok_false() {
        // Port 1 is never open in a normal container.
        let result = probe_once("127.0.0.1", 1, "postgres").await;
        // May return Ok(false) or Ok(false) depending on if pg_isready is installed.
        // If pg_isready is not installed on the host this test just skips.
        match result {
            Ok(ready) => assert!(!ready, "port 1 should not be accepting pg connections"),
            Err(e) => {
                // pg_isready not installed — that's acceptable in host CI.
                eprintln!("pg_isready not found, skipping test: {}", e);
            }
        }
    }

    #[tokio::test]
    async fn test_query_probe_non_listening_port_returns_err() {
        let result = query_probe(
            "127.0.0.1",
            1,
            "postgres",
            "postgres",
            None,
            Duration::from_millis(500),
        )
        .await;
        assert!(result.is_err(), "query_probe on closed port should fail");
    }
}
