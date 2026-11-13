//! HTTP server: `/healthz` and `/metrics` endpoints.
//!
//! Runs on a configurable address (default `0.0.0.0:9000`).
//!
//! ## Endpoints
//!
//! | Path        | Method | Description                                   |
//! |-------------|--------|-----------------------------------------------|
//! | `/healthz`  | GET    | 200 when postgres is up + pgbackrest check ok |
//! | `/readyz`   | GET    | 200 once the operator has finished pre-flight |
//! | `/metrics`  | GET    | Prometheus text exposition format             |

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Router};
use prometheus::{
    register_gauge_vec, register_int_counter_vec, register_int_gauge, register_int_gauge_vec,
    Encoder, GaugeVec, IntCounterVec, IntGauge, IntGaugeVec, TextEncoder,
};
use tokio::sync::watch;
use tracing::{error, info};

use crate::postgres::probe;

// ─────────────────────────────────────────────────────────────────────────────
// Shared state
// ─────────────────────────────────────────────────────────────────────────────

/// Metrics collected by the operator and updated from the scheduler / stats tasks.
#[derive(Clone)]
pub struct Metrics {
    /// Seconds since the last successful backup (per type: full/diff/incr).
    pub last_backup_age_secs: GaugeVec,
    /// Duration of the last successful backup in seconds (per type).
    pub last_backup_duration_secs: GaugeVec,
    /// Actual compressed size of the backup in bytes.
    pub backup_size_bytes: IntGaugeVec,
    /// Original database size in bytes at the time of backup.
    pub database_size_bytes: IntGaugeVec,
    /// Total number of WAL archive failures (monotonically increasing).
    pub wal_archive_failed_total: IntGaugeVec,
    /// Total number of successful WAL archives.
    pub wal_archived_total: IntGaugeVec,
    /// Total number of backup runs (success + failure).
    pub backup_runs_total: IntCounterVec,
    /// Whether PostgreSQL is currently in recovery/standby mode (1) or primary mode (0).
    pub postgres_is_in_recovery: IntGauge,
    /// Current number of active client connections to PostgreSQL.
    pub postgres_active_connections: IntGauge,
}

impl Metrics {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            last_backup_age_secs: register_gauge_vec!(
                "pgbackrest_last_backup_age_seconds",
                "Seconds since the last successful backup completed",
                &["type"]
            )?,
            last_backup_duration_secs: register_gauge_vec!(
                "pgbackrest_last_backup_duration_seconds",
                "Duration in seconds of the last completed backup",
                &["type"]
            )?,
            backup_size_bytes: register_int_gauge_vec!(
                "pgbackrest_backup_size_bytes",
                "Actual compressed size of the backup repository in bytes",
                &["type"]
            )?,
            database_size_bytes: register_int_gauge_vec!(
                "pgbackrest_database_size_bytes",
                "Database size in bytes at the time of backup",
                &["type"]
            )?,
            wal_archive_failed_total: register_int_gauge_vec!(
                "pgbackrest_wal_archive_failed_total",
                "Total number of WAL archiving failures",
                &["stanza"]
            )?,
            wal_archived_total: register_int_gauge_vec!(
                "pgbackrest_wal_archived_total",
                "Total number of successfully archived WAL segments",
                &["stanza"]
            )?,
            backup_runs_total: register_int_counter_vec!(
                "pgbackrest_backup_runs_total",
                "Total number of backup runs",
                &["type", "result"]
            )?,
            postgres_is_in_recovery: register_int_gauge!(
                "postgres_is_in_recovery",
                "Whether PostgreSQL is currently in recovery/standby mode (1) or primary mode (0)"
            )?,
            postgres_active_connections: register_int_gauge!(
                "postgres_active_connections",
                "Current number of active client connections to PostgreSQL"
            )?,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// App configuration & state
// ─────────────────────────────────────────────────────────────────────────────

/// Connection and bind configuration for the HTTP server and probes.
#[derive(Clone)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub postgres_host: String,
    pub postgres_port: u16,
    pub postgres_user: String,
    pub postgres_database: String,
    pub postgres_password: Option<String>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("listen_addr", &self.listen_addr)
            .field("postgres_host", &self.postgres_host)
            .field("postgres_port", &self.postgres_port)
            .field("postgres_user", &self.postgres_user)
            .field("postgres_database", &self.postgres_database)
            .field(
                "postgres_password",
                &self.postgres_password.as_ref().map(|_| "********"),
            )
            .finish()
    }
}

impl ServerConfig {
    /// Build [`ServerConfig`] from the operator [`Config`] and Postgres host.
    pub fn new(cfg: &crate::config::Config, host: impl Into<String>) -> Self {
        Self {
            listen_addr: cfg.http_listen_addr.clone(),
            postgres_host: host.into(),
            postgres_port: cfg.pgport,
            postgres_user: cfg.pguser.clone(),
            postgres_database: cfg.pgdatabase.clone(),
            postgres_password: cfg.pgpassword.clone(),
        }
    }
}

#[derive(Clone)]
struct AppState {
    config: ServerConfig,
    /// Set to true once pre-flight (state machine + restore) is complete.
    preflight_done: Arc<AtomicBool>,
    /// Set to true once PostgreSQL is up, stanza is verified, and initial backup done.
    setup_done: Arc<AtomicBool>,
    /// Shutdown watch — the server stops when this fires.
    shutdown: watch::Receiver<bool>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Server
// ─────────────────────────────────────────────────────────────────────────────

/// Start the HTTP server. Returns when `shutdown` fires.
///
/// # Errors
/// Returns an error if the TCP listener cannot bind to `config.listen_addr`
/// or if an unrecoverable server I/O error occurs.
pub async fn serve(
    config: ServerConfig,
    preflight_done: Arc<AtomicBool>,
    setup_done: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let listen_addr = config.listen_addr.clone();
    let state = AppState {
        config,
        preflight_done,
        setup_done,
        shutdown: shutdown.clone(),
    };

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&listen_addr)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind HTTP server to {}: {}", listen_addr, e))?;

    info!(addr = %listen_addr, "HTTP server listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            loop {
                if *shutdown.borrow() {
                    break;
                }
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("http server error: {}", e))
}

// ─────────────────────────────────────────────────────────────────────────────
// Handlers
// ─────────────────────────────────────────────────────────────────────────────

/// Health: 200 iff PostgreSQL is up and accepting connections, and initial setup is complete.
///
/// Returns 503 if:
/// - Container is shutting down
/// - Initial setup (preflight, restore, initdb, stanza verification) is still in progress
/// - PostgreSQL child is dead or rejecting connections
async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    if *state.shutdown.borrow() {
        return (StatusCode::SERVICE_UNAVAILABLE, "shutting down");
    }

    if !state.setup_done.load(Ordering::SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, "initializing");
    }

    match probe::probe_once(
        &state.config.postgres_host,
        state.config.postgres_port,
        &state.config.postgres_user,
    )
    .await
    {
        Ok(true) => (StatusCode::OK, "ok"),
        Ok(false) => (StatusCode::SERVICE_UNAVAILABLE, "postgres not ready"),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "probe error"),
    }
}

/// Readiness: 200 only when PostgreSQL is actively accepting and executing SQL queries.
///
/// Returns 503 if:
/// - Container is shutting down
/// - Pre-flight (restore/directory validation) is in progress
/// - Initial setup (initdb, stanza creation, initial full backup) is in progress
/// - PostgreSQL query probe (`SELECT 1;`) fails or times out
async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    if *state.shutdown.borrow() {
        return (StatusCode::SERVICE_UNAVAILABLE, "shutting down".to_string());
    }

    if !state.preflight_done.load(Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "preflight in progress".to_string(),
        );
    }

    if !state.setup_done.load(Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "initial setup in progress".to_string(),
        );
    }

    match probe::query_probe(
        &state.config.postgres_host,
        state.config.postgres_port,
        &state.config.postgres_user,
        &state.config.postgres_database,
        state.config.postgres_password.as_deref(),
        std::time::Duration::from_secs(2),
    )
    .await
    {
        Ok(()) => (StatusCode::OK, "ready".to_string()),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("postgres query failed: {e}"),
        ),
    }
}

/// Prometheus metrics.
async fn metrics_handler(_state: State<AppState>) -> impl IntoResponse {
    let encoder = TextEncoder::new();
    let metric_families = prometheus::gather();
    let mut buffer = Vec::new();
    if let Err(e) = encoder.encode(&metric_families, &mut buffer) {
        error!(error = %e, "failed to encode prometheus metrics");
        return (StatusCode::INTERNAL_SERVER_ERROR, String::new());
    }
    (
        StatusCode::OK,
        String::from_utf8(buffer).unwrap_or_default(),
    )
}
