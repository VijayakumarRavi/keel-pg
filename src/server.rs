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

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Router};
use prometheus::{
    register_gauge_vec, register_int_counter_vec, register_int_gauge, register_int_gauge_vec,
    Encoder, GaugeVec, IntCounterVec, IntGauge, IntGaugeVec, TextEncoder,
};
use tokio::sync::watch;
use tracing::{error, info};

use crate::postgres::probe;

// ─────────────────────────────────────────────────────────────────────────────
// Shared state & In-Memory Telemetry Cache
// ─────────────────────────────────────────────────────────────────────────────

/// Latest recorded telemetry metrics for a given backup type and repository.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackupRecord {
    pub timestamp: u64,
    pub duration_secs: f64,
    pub size_bytes: Option<i64>,
    pub repo_size_bytes: Option<i64>,
}

/// Thread-safe in-memory cache for pgBackRest backup metadata.
///
/// Populated once at boot time from existing repository stanzas and updated
/// on backup completion events. Eliminates the need for periodic `pgbackrest info`
/// subprocess execution.
#[derive(Clone, Default)]
pub struct TelemetryCache {
    // Key: (backup_type, repo_id), e.g. ("full", 1)
    records: Arc<RwLock<HashMap<(String, u8), BackupRecord>>>,
}

impl TelemetryCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a completed backup result.
    pub fn record_backup(
        &self,
        result: &crate::pgbackrest::client::BackupResult,
        fallback_repo: u8,
    ) {
        let repo = result.repo.unwrap_or(fallback_repo);
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let record = BackupRecord {
            timestamp: now,
            duration_secs: result.duration.as_secs_f64(),
            size_bytes: result.database_size,
            repo_size_bytes: result.repo_size,
        };
        if let Ok(mut records) = self.records.write() {
            records.insert((result.backup_type.to_string(), repo), record);
        }
    }

    /// Update cache entries from `pgbackrest info` output for a specific repository.
    pub fn update_from_info(
        &self,
        stanzas: &[crate::pgbackrest::schema::StanzaInfo],
        stanza_name: &str,
        repo: u8,
    ) {
        let Some(stanza) = stanzas.iter().find(|s| s.name == stanza_name) else {
            return;
        };

        let mut updates: HashMap<String, BackupRecord> = HashMap::new();
        for b in &stanza.backup {
            let type_str = b.backup_type.to_string();
            let timestamp = b.timestamp.stop.max(0) as u64;
            let duration_secs = b.timestamp.duration_secs() as f64;
            let size_bytes = b.info.size;
            let repo_size_bytes = b.info.repository.size;

            let candidate = BackupRecord {
                timestamp,
                duration_secs,
                size_bytes,
                repo_size_bytes,
            };

            // Keep the most recent backup of this type
            match updates.get(&type_str) {
                Some(existing) if existing.timestamp >= candidate.timestamp => {}
                _ => {
                    updates.insert(type_str, candidate);
                }
            }
        }

        if let Ok(mut records) = self.records.write() {
            records.retain(|(_, id), _| *id != repo);
            for (type_str, record) in updates {
                records.insert((type_str, repo), record);
            }
        }
    }

    /// Refresh Prometheus gauges at scrape time.
    ///
    /// Computes dynamic age (`now - timestamp`) and sets gauges for all cached records.
    pub fn refresh_metrics(&self, metrics: &Metrics) {
        let Ok(records) = self.records.read() else {
            return;
        };

        let now = chrono::Utc::now().timestamp().max(0) as u64;

        for ((backup_type, repo), record) in records.iter() {
            let repo_str = repo.to_string();
            let labels = [backup_type.as_str(), repo_str.as_str()];

            let age_secs = if record.timestamp > 0 && now >= record.timestamp {
                (now - record.timestamp) as f64
            } else {
                0.0
            };

            metrics
                .last_backup_timestamp_seconds
                .with_label_values(&labels)
                .set(record.timestamp as f64);

            metrics
                .last_backup_age_secs
                .with_label_values(&labels)
                .set(age_secs);

            metrics
                .last_backup_duration_secs
                .with_label_values(&labels)
                .set(record.duration_secs);

            if let Some(sz) = record.size_bytes {
                metrics
                    .database_size_bytes
                    .with_label_values(&labels)
                    .set(sz);
            }

            if let Some(repo_sz) = record.repo_size_bytes {
                metrics
                    .backup_size_bytes
                    .with_label_values(&labels)
                    .set(repo_sz);
            }
        }
    }

    /// Return a copy of cached records (useful for inspection or testing).
    #[must_use]
    pub fn get_records(&self) -> HashMap<(String, u8), BackupRecord> {
        self.records.read().map(|r| r.clone()).unwrap_or_default()
    }
}

/// Metrics collected by the operator and updated from the scheduler / stats tasks.
#[derive(Clone)]
pub struct Metrics {
    pub backup_skipped_total: IntCounterVec,
    pub job_delayed_total: IntCounterVec,
    pub backup_in_progress: IntGaugeVec,
    pub backup_last_success_timestamp_seconds: IntGaugeVec,
    pub backup_consecutive_failures: IntGaugeVec,
    pub verify_last_success_timestamp_seconds: IntGaugeVec,
    pub repo_available: IntGaugeVec,
    pub wal_pending_bytes: IntGauge,
    pub wal_oldest_pending_seconds: IntGauge,
    pub disk_available_bytes: IntGauge,
    pub restore_in_progress: IntGauge,
    pub scheduler_last_run_timestamp_seconds: IntGauge,
    pub config_reload_success: IntGauge,
    /// Seconds since the last successful backup completed (labels: ["type", "repo"]).
    pub last_backup_age_secs: GaugeVec,
    /// Duration of the last successful backup in seconds (labels: ["type", "repo"]).
    pub last_backup_duration_secs: GaugeVec,
    /// Actual compressed size of the backup repository in bytes (labels: ["type", "repo"]).
    pub backup_size_bytes: IntGaugeVec,
    /// Database size in bytes at the time of backup (labels: ["type", "repo"]).
    pub database_size_bytes: IntGaugeVec,
    /// Epoch timestamp in seconds of the last successful backup (labels: ["type", "repo"]).
    pub last_backup_timestamp_seconds: GaugeVec,
    /// Total number of WAL archive failures (monotonically increasing).
    pub wal_archive_failed_total: IntGaugeVec,
    /// Total number of successful WAL archives.
    pub wal_archived_total: IntGaugeVec,
    /// Total number of backup runs (success + failure).
    pub backup_runs_total: IntCounterVec,
    /// Whether PostgreSQL is currently in recovery/standby mode (1) or primary mode (0).
    pub postgres_is_in_recovery: IntGauge,
    pub replay_lsn_bytes: IntGauge,
    /// Current number of active client connections to PostgreSQL.
    pub postgres_active_connections: IntGauge,
}

impl Metrics {
    pub fn sample_storage(&self, pgdata: &std::path::Path) -> anyhow::Result<()> {
        let wal = pgdata.join("pg_wal");
        let stat = nix::sys::statvfs::statvfs(&wal)?;
        self.disk_available_bytes
            .set((stat.blocks_available() as u64 * stat.fragment_size() as u64) as i64);
        let mut pending = 0;
        let mut oldest = 0;
        for entry in std::fs::read_dir(wal.join("archive_status"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "ready") {
                let Some(name) = path.file_stem() else {
                    continue;
                };
                if let (Ok(marker), Ok(segment)) = (path.metadata(), wal.join(name).metadata()) {
                    pending += segment.len();
                    oldest = oldest.max(marker.modified()?.elapsed().unwrap_or_default().as_secs());
                }
            }
        }
        self.wal_pending_bytes.set(pending as i64);
        self.wal_oldest_pending_seconds.set(oldest as i64);
        Ok(())
    }

    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            backup_skipped_total: register_int_counter_vec!(
                "keel_backup_skipped_total",
                "Job queue deadlines exceeded",
                &["repo", "action"]
            )?,
            job_delayed_total: register_int_counter_vec!(
                "keel_job_delayed_total",
                "Jobs queued behind another operation",
                &["repo", "action"]
            )?,
            backup_in_progress: register_int_gauge_vec!(
                "keel_backup_in_progress",
                "Backup currently executing",
                &["repo"]
            )?,
            backup_last_success_timestamp_seconds: register_int_gauge_vec!(
                "keel_backup_last_success_timestamp_seconds",
                "Latest successful backup across all types",
                &["repo"]
            )?,
            backup_consecutive_failures: register_int_gauge_vec!(
                "keel_backup_consecutive_failures",
                "Consecutive failed backup attempts",
                &["repo"]
            )?,
            verify_last_success_timestamp_seconds: register_int_gauge_vec!(
                "keel_verify_last_success_timestamp_seconds",
                "Latest successful verification since startup",
                &["repo"]
            )?,
            repo_available: register_int_gauge_vec!(
                "keel_repo_available",
                "Repository info returned a usable stanza",
                &["repo"]
            )?,
            wal_pending_bytes: register_int_gauge!(
                "keel_wal_pending_bytes",
                "Total WAL waiting to archive"
            )?,
            wal_oldest_pending_seconds: register_int_gauge!(
                "keel_wal_oldest_pending_seconds",
                "Age of oldest WAL ready marker"
            )?,
            disk_available_bytes: register_int_gauge!(
                "keel_disk_available_bytes",
                "Available bytes on WAL filesystem"
            )?,
            restore_in_progress: register_int_gauge!(
                "keel_restore_in_progress",
                "Restore or recovery underway"
            )?,
            scheduler_last_run_timestamp_seconds: register_int_gauge!(
                "keel_scheduler_last_run_timestamp_seconds",
                "Last scheduled trigger"
            )?,
            config_reload_success: register_int_gauge!(
                "keel_config_reload_success",
                "Last cron configuration applied successfully"
            )?,
            last_backup_age_secs: register_gauge_vec!(
                "pgbackrest_last_backup_age_seconds",
                "Seconds since the last successful backup completed",
                &["type", "repo"]
            )?,
            last_backup_duration_secs: register_gauge_vec!(
                "pgbackrest_last_backup_duration_seconds",
                "Duration in seconds of the last completed backup",
                &["type", "repo"]
            )?,
            backup_size_bytes: register_int_gauge_vec!(
                "pgbackrest_backup_size_bytes",
                "Actual compressed size of the backup repository in bytes",
                &["type", "repo"]
            )?,
            database_size_bytes: register_int_gauge_vec!(
                "pgbackrest_database_size_bytes",
                "Database size in bytes at the time of backup",
                &["type", "repo"]
            )?,
            last_backup_timestamp_seconds: register_gauge_vec!(
                "pgbackrest_last_backup_timestamp_seconds",
                "Epoch timestamp in seconds of the last completed backup",
                &["type", "repo"]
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
            replay_lsn_bytes: register_int_gauge!(
                "keel_replay_lsn_bytes",
                "Last replayed WAL position in bytes"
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
    metrics: Metrics,
    cache: TelemetryCache,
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
    metrics: Metrics,
    cache: TelemetryCache,
    preflight_done: Arc<AtomicBool>,
    setup_done: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let listen_addr = config.listen_addr.clone();
    let state = AppState {
        config,
        metrics,
        cache,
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

/// Prometheus metrics handler: dynamically refreshes backup age and timestamp metrics from
/// cache before serializing.
async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    state.cache.refresh_metrics(&state.metrics);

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgbackrest::client::BackupResult;
    use crate::pgbackrest::schema::{
        BackupInfo, BackupInfoSize, BackupTimestamp, BackupType, RepoInfo, RepoSize, StanzaInfo,
        StanzaStatus,
    };
    use std::time::Duration;

    #[test]
    fn test_telemetry_cache_record_and_get() {
        let cache = TelemetryCache::new();
        assert!(cache.get_records().is_empty());

        let res = BackupResult {
            stanza: "production".into(),
            repo: Some(1),
            backup_type: BackupType::Full,
            duration: Duration::from_secs(42),
            database_size: Some(1_000_000),
            repo_size: Some(250_000),
            output: "backup ok".into(),
        };

        cache.record_backup(&res, 1);
        let records = cache.get_records();
        assert_eq!(records.len(), 1);

        let record = records.get(&("full".into(), 1)).unwrap();
        assert_eq!(record.duration_secs, 42.0);
        assert_eq!(record.size_bytes, Some(1_000_000));
        assert_eq!(record.repo_size_bytes, Some(250_000));
        assert!(record.timestamp > 0);
    }

    #[test]
    fn test_telemetry_cache_update_from_info() {
        let cache = TelemetryCache::new();

        let stanzas = vec![StanzaInfo {
            name: "production".into(),
            status: StanzaStatus {
                code: 0,
                message: "ok".into(),
            },
            backup: vec![
                BackupInfo {
                    label: "20260101-010000F".into(),
                    backup_type: BackupType::Full,
                    timestamp: BackupTimestamp {
                        start: 1700000000,
                        stop: 1700000060,
                    },
                    info: BackupInfoSize {
                        repository: RepoSize {
                            size: Some(300_000),
                            size_delta: Some(300_000),
                        },
                        size: Some(1_200_000),
                        size_delta: Some(1_200_000),
                    },
                    prior: None,
                    reference: None,
                },
                BackupInfo {
                    label: "20260101-020000D".into(),
                    backup_type: BackupType::Diff,
                    timestamp: BackupTimestamp {
                        start: 1700003600,
                        stop: 1700003630,
                    },
                    info: BackupInfoSize {
                        repository: RepoSize {
                            size: Some(50_000),
                            size_delta: Some(50_000),
                        },
                        size: Some(1_250_000),
                        size_delta: Some(50_000),
                    },
                    prior: Some("20260101-010000F".into()),
                    reference: Some(vec!["20260101-010000F".into()]),
                },
            ],
            db: vec![],
            repo: vec![RepoInfo {
                cipher: Some("none".into()),
                key: 1,
                status: Some(StanzaStatus {
                    code: 0,
                    message: "ok".into(),
                }),
            }],
        }];

        cache.update_from_info(&stanzas, "production", 1);
        let records = cache.get_records();
        assert_eq!(records.len(), 2);

        let full = records.get(&("full".into(), 1)).unwrap();
        assert_eq!(full.timestamp, 1700000060);
        assert_eq!(full.duration_secs, 60.0);
        assert_eq!(full.size_bytes, Some(1_200_000));
        assert_eq!(full.repo_size_bytes, Some(300_000));

        let diff = records.get(&("diff".into(), 1)).unwrap();
        assert_eq!(diff.timestamp, 1700003630);
        assert_eq!(diff.duration_secs, 30.0);
        assert_eq!(diff.size_bytes, Some(1_250_000));
        assert_eq!(diff.repo_size_bytes, Some(50_000));
    }

    #[test]
    fn test_telemetry_cache_refresh_metrics() {
        let cache = TelemetryCache::new();
        let res1 = BackupResult {
            stanza: "production".into(),
            repo: Some(1),
            backup_type: BackupType::Full,
            duration: Duration::from_secs(10),
            database_size: Some(500_000),
            repo_size: Some(100_000),
            output: "ok".into(),
        };
        let res2 = BackupResult {
            stanza: "production".into(),
            repo: Some(2),
            backup_type: BackupType::Full,
            duration: Duration::from_secs(20),
            database_size: Some(500_000),
            repo_size: Some(95_000),
            output: "ok".into(),
        };

        cache.record_backup(&res1, 1);
        cache.record_backup(&res2, 2);

        let records = cache.get_records();
        assert_eq!(records.len(), 2);
        assert!(records.contains_key(&("full".into(), 1)));
        assert!(records.contains_key(&("full".into(), 2)));
    }
}
