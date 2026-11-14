//! Autopgbackrest — Rust PID-1 operator for Docker PostgreSQL containers.
//!
//! # What this does
//!
//! 1. Parses configuration from the environment.
//! 2. If `argv[1] != "postgres"`, immediately `execv`s `docker-entrypoint.sh`
//!    so upstream behavior is preserved for psql, pg_dump, etc.
//! 3. Performs pre-flight:
//!    a. Detects the container state (empty+empty, empty+backup, non-empty, …).
//!    b. If a restore is needed, runs it **before** starting PostgreSQL.
//!    c. Crashes loudly on any safety-violating condition.
//! 4. Writes `pgbackrest.conf` if one doesn't already exist.
//! 5. Writes the SSL certificate.
//! 6. Writes the initdb hook that appends `postgresql.conf` / `pg_hba.conf`.
//! 7. Spawns PostgreSQL via `docker-entrypoint.sh`.
//! 8. Waits for PostgreSQL to be ready, then:
//!    a. Creates/verifies the pgBackRest stanza.
//!    b. Runs an initial full backup if none exists.
//! 9. Starts the embedded cron scheduler (hot-reloadable via inotify).
//! 10. Starts the `/healthz` + `/metrics` HTTP server.
//! 11. Supervises PostgreSQL — forwards signals, reaps zombies, propagates exits.

use std::io::Write;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::sync::watch;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use autopgbackrest::config::{Config, RepoType};
use autopgbackrest::notify;
use autopgbackrest::pgbackrest::client as pgbr;
use autopgbackrest::pgbackrest::schema::BackupType;
use autopgbackrest::postgres;
use autopgbackrest::scheduler;
use autopgbackrest::server::{self, Metrics};
use autopgbackrest::state;
use autopgbackrest::supervisor;

#[tokio::main]
async fn main() {
    // Initialise structured logging.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    if let Err(e) = run().await {
        error!(
            error = format!("{:#}", e),
            "operator fatal error — crashing"
        );
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    // ── 1. Configuration ──────────────────────────────────────────────────────
    let cfg = Config::from_env().context("failed to parse configuration from environment")?;
    info!(
        pgdata = %cfg.pgdata.display(),
        stanza = %cfg.pgbackrest_stanza,
        pgport = cfg.pgport,
        "autopgbackrest operator starting"
    );

    // ── 2. Command passthrough ────────────────────────────────────────────────
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first_arg = args.first().map(|s| s.as_str()).unwrap_or("");

    let is_postgres = first_arg == "postgres" || first_arg.starts_with('-') || first_arg.is_empty();

    if !is_postgres {
        info!(
            command = first_arg,
            "non-postgres command — exec'ing docker-entrypoint.sh"
        );
        // exec replaces our process — this never returns on success.
        supervisor::exec_passthrough(&args)?;
    }

    // ── 3. Directory setup ───────────────────────────────────────────────────
    setup_directories(&cfg)?;

    // ── 4. pgBackRest config ─────────────────────────────────────────────────
    write_pgbackrest_conf(&cfg)?;

    // ── 5. SSL certificate ───────────────────────────────────────────────────
    generate_ssl_cert(&cfg)?;

    // ── 6. Pre-flight state machine ──────────────────────────────────────────
    let detection = state::detect_cluster(
        &cfg.pgdata,
        std::path::Path::new(&cfg.pgbackrest_repo1_path),
        &cfg.pgbackrest_stanza,
        cfg.pgbackrest_restore_repo,
        cfg.is_repo2_enabled(),
    )
    .await
    .context("state detection failed")?;

    info!(
        state = %detection.state,
        target_repo = ?detection.target_repo,
        interrupted = detection.restore_interrupted,
        "pre-flight state detected"
    );
    state::decide(&detection.state)?; // crashes on safety-violating states

    // ── 7. Restore (if needed) ───────────────────────────────────────────────
    if matches!(
        detection.state,
        state::ContainerState::EmptyStanzaFound { .. }
    ) {
        let target_repo = detection.target_repo;
        let restore_target = cfg.restore_target();
        info!(
            stanza = %cfg.pgbackrest_stanza,
            target_repo = ?target_repo,
            "initiating automatic restore"
        );

        if let Some(ref url) = cfg.notification_url {
            let _ = notify::send_restore_start(
                url,
                &cfg.instance_name,
                &cfg.pgbackrest_stanza,
                target_repo,
                restore_target.as_ref(),
                cfg.notification_retries,
            )
            .await;
        }

        // Write sentinel before restore begins
        let sentinel_path = cfg.pgdata.join(".autopgbackrest_restore_in_progress");
        std::fs::write(&sentinel_path, "restore in progress")
            .context("failed to write restore sentinel")?;

        let start_time = std::time::Instant::now();
        match pgbr::restore(
            &cfg.pgbackrest_stanza,
            target_repo,
            true,
            restore_target.clone(),
        )
        .await
        {
            Ok(()) => {
                let duration = start_time.elapsed();
                let _ = std::fs::remove_file(&sentinel_path);
                info!(?duration, "restore completed successfully");
                if let Some(ref url) = cfg.notification_url {
                    let _ = notify::send_restore_success(
                        url,
                        &cfg.instance_name,
                        &cfg.pgbackrest_stanza,
                        target_repo,
                        restore_target.as_ref(),
                        duration,
                        cfg.notification_retries,
                    )
                    .await;
                }
            }
            Err(e) => {
                error!(
                    error = %e,
                    "RESTORE FAILED — crashing to prevent starting on partial data"
                );
                if let Some(ref url) = cfg.notification_url {
                    let _ = notify::send_restore_failure(
                        url,
                        &cfg.instance_name,
                        &cfg.pgbackrest_stanza,
                        target_repo,
                        restore_target.as_ref(),
                        &e,
                        cfg.notification_retries,
                    )
                    .await;
                }
                bail!(
                    "RESTORE FAILED — crashing to prevent starting on partial data: {:#}",
                    e
                );
            }
        }
    }

    // ── 8. Configuration files & hooks ──────────────────────────────────────
    if matches!(detection.state, state::ContainerState::EmptyRepoEmpty) {
        write_initdb_hook(&cfg)?;
    } else {
        ensure_postgresql_config(&cfg)?;
    }
    write_cronfile(&cfg)?;

    // ── 9. Shared state for the HTTP server ──────────────────────────────────
    let preflight_done = Arc::new(AtomicBool::new(false));
    let setup_done = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let telemetry_cache = server::TelemetryCache::new();

    // ── 10. Metrics ───────────────────────────────────────────────────────────
    let metrics = Metrics::new().context("failed to initialise Prometheus metrics")?;
    metrics
        .wal_archived_total
        .with_label_values(&[&cfg.pgbackrest_stanza])
        .set(0);
    metrics
        .wal_archive_failed_total
        .with_label_values(&[&cfg.pgbackrest_stanza])
        .set(0);
    for repo in &cfg.configured_repos() {
        let repo_str = repo.to_string();
        metrics
            .last_backup_age_secs
            .with_label_values(&["full", &repo_str])
            .set(0.0);
        metrics
            .last_backup_duration_secs
            .with_label_values(&["full", &repo_str])
            .set(0.0);
        metrics
            .backup_size_bytes
            .with_label_values(&["full", &repo_str])
            .set(0);
        metrics
            .database_size_bytes
            .with_label_values(&["full", &repo_str])
            .set(0);
        metrics
            .last_backup_timestamp_seconds
            .with_label_values(&["full", &repo_str])
            .set(0.0);
    }
    metrics.postgres_is_in_recovery.set(0);
    metrics.postgres_active_connections.set(0);

    // ── 11. HTTP server ───────────────────────────────────────────────────────
    {
        let server_cfg = server::ServerConfig::new(&cfg, "127.0.0.1");
        let pf = preflight_done.clone();
        let sd = setup_done.clone();
        let srx = shutdown_rx.clone();
        let m = metrics.clone();
        let cache = telemetry_cache.clone();
        tokio::spawn(async move {
            if let Err(e) = server::serve(server_cfg, m, cache, pf, sd, srx).await {
                error!(error = %e, "HTTP server exited with error");
            }
        });
    }

    // ── 12. Spawn PostgreSQL ──────────────────────────────────────────────────
    info!("spawning PostgreSQL via docker-entrypoint.sh");
    let pg_args = if args.is_empty() {
        vec!["postgres".to_string()]
    } else if args[0].starts_with('-') {
        let mut a = vec!["postgres".to_string()];
        a.extend(args.clone());
        a
    } else {
        args.clone()
    };

    let handle = supervisor::spawn_postgres(&pg_args)
        .await
        .context("failed to spawn PostgreSQL")?;

    preflight_done.store(true, Ordering::SeqCst);

    // ── 13. Post-start stanza setup (background) ──────────────────────────────
    {
        let stanza = cfg.pgbackrest_stanza.clone();
        let host = "127.0.0.1".to_string();
        let port = cfg.pgport;
        let user = cfg.pguser.clone();
        let database = cfg.pgdatabase.clone();
        let password = cfg.pgpassword.clone();
        let pg_timeout = cfg.pg_readiness_timeout;
        let pg_poll = cfg.pg_readiness_poll_interval;
        let url = cfg.notification_url.clone();
        let instance = cfg.instance_name.clone();
        let retries = cfg.notification_retries;
        let stx = shutdown_tx.clone();
        let sd = setup_done.clone();
        let initial_state = detection.state.clone();
        let configured_repos = cfg.configured_repos();
        let metrics = metrics.clone();
        let cache = telemetry_cache.clone();

        tokio::spawn(async move {
            // Wait until postgres is accepting connections.
            if let Err(e) =
                postgres::probe::wait_for_ready(&host, port, &user, pg_timeout, pg_poll).await
            {
                error!(error = %e, "PostgreSQL did not become ready — crashing container");
                let _ = stx.send(true);
                std::process::exit(1);
            }

            // Wait for PostgreSQL to exit recovery mode (e.g. after a restore or crash recovery).
            let recovery_deadline = tokio::time::Instant::now() + pg_timeout;
            loop {
                match postgres::stats::is_in_recovery(
                    &host,
                    port,
                    &user,
                    &database,
                    password.as_deref(),
                )
                .await
                {
                    Ok(false) => {
                        info!("PostgreSQL is in primary mode (not in recovery)");
                        break;
                    }
                    Ok(true) => {
                        debug!("PostgreSQL is replaying WAL in recovery mode — waiting...");
                    }
                    Err(e) => {
                        debug!(error = %e, "waiting for PostgreSQL query interface to settle...");
                    }
                }

                if tokio::time::Instant::now() >= recovery_deadline {
                    error!(
                        "PostgreSQL did not exit recovery mode within timeout — crashing container"
                    );
                    let _ = stx.send(true);
                    std::process::exit(1);
                }

                tokio::time::sleep(pg_poll).await;
            }

            info!("PostgreSQL is fully ready — executing post-start stanza setup");

            // Query pgBackRest info once on startup after PostgreSQL is ready to populate the cache
            for repo in &configured_repos {
                match pgbr::info_repo(Some(&stanza), Some(*repo)).await {
                    Ok(stanzas) => {
                        cache.update_from_info(&stanzas, &stanza, *repo);
                        info!(
                            stanza = %stanza,
                            repo = *repo,
                            "populated telemetry cache from pgbackrest info"
                        );
                    }
                    Err(e) => {
                        debug!(
                            stanza = %stanza,
                            repo = *repo,
                            error = %e,
                            "could not query pgbackrest info on startup (may be fresh empty repo)"
                        );
                    }
                }
            }

            match initial_state {
                state::ContainerState::EmptyStanzaFound { backup_count } => {
                    info!(
                        stanza = %stanza,
                        backup_count,
                        "cluster restored from existing backup — verifying stanza health"
                    );
                    let mut check_ok = false;
                    let check_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                    while tokio::time::Instant::now() < check_deadline {
                        match pgbr::check(&stanza).await {
                            Ok(()) => {
                                info!(stanza = %stanza, "restored stanza is healthy");
                                check_ok = true;
                                break;
                            }
                            Err(e) => {
                                warn!(error = %e, stanza = %stanza, "pgbackrest check failed, retrying...");
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                        }
                    }
                    if !check_ok {
                        let err = anyhow::anyhow!("pgbackrest check failed after restore");
                        error!(stanza = %stanza, "pgbackrest check failed after restore — crashing container");
                        if let Some(ref u) = url {
                            let _ =
                                notify::send_check_failure(u, &instance, &stanza, &err, retries)
                                    .await;
                        }
                        let _ = stx.send(true);
                        std::process::exit(1);
                    }
                    sd.store(true, Ordering::SeqCst);
                }
                state::ContainerState::EmptyRepoEmpty => {
                    info!(
                        stanza = %stanza,
                        "fresh cluster — creating stanza and triggering initial backup for configured repos"
                    );
                    if let Err(e) = pgbr::stanza_create(&stanza).await {
                        error!(
                            error = %e,
                            stanza = %stanza,
                            "stanza creation failed — crashing container"
                        );
                        let _ = stx.send(true);
                        std::process::exit(1);
                    }
                    for repo in configured_repos {
                        info!(
                            stanza = %stanza,
                            repo,
                            "triggering initial full backup for repo"
                        );
                        match pgbr::backup_repo(&stanza, BackupType::Full, Some(repo)).await {
                            Ok(result) => {
                                info!(
                                    repo,
                                    duration = ?result.duration,
                                    "initial backup completed"
                                );
                                cache.record_backup(&result, repo);
                                metrics
                                    .backup_runs_total
                                    .with_label_values(&["full", "success"])
                                    .inc();
                                if let Some(ref url) = url {
                                    let _ = notify::send_success(url, &instance, &result, retries)
                                        .await;
                                }
                            }
                            Err(e) => {
                                metrics
                                    .backup_runs_total
                                    .with_label_values(&["full", "failure"])
                                    .inc();
                                error!(
                                    repo,
                                    error = %e,
                                    "initial backup failed — crashing container"
                                );
                                if let Some(ref url) = url {
                                    let _ = notify::send_failure(
                                        url,
                                        &instance,
                                        &BackupType::Full,
                                        Some(repo),
                                        &e,
                                        retries,
                                    )
                                    .await;
                                }
                                let _ = stx.send(true);
                                std::process::exit(1);
                            }
                        }
                    }
                    sd.store(true, Ordering::SeqCst);
                }
                state::ContainerState::DataPresent => {
                    // Safe Boot on Existing Data:
                    // When $PGDATA is healthy, marks /healthz ready as soon as PostgreSQL accepts queries!
                    sd.store(true, Ordering::SeqCst);
                    info!(
                        stanza = %stanza,
                        "PostgreSQL is online with existing data — /healthz ready, running async stanza check"
                    );

                    // Runs stanza health check asynchronously with a 60-second backoff window.
                    let check_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
                    let mut check_ok = false;
                    let mut last_err = None;
                    let mut backoff = Duration::from_secs(2);

                    while tokio::time::Instant::now() < check_deadline {
                        match pgbr::check(&stanza).await {
                            Ok(()) => {
                                check_ok = true;
                                break;
                            }
                            Err(e) => {
                                warn!(
                                    error = %e,
                                    stanza = %stanza,
                                    "pgbackrest check failed, retrying in {:?}...",
                                    backoff
                                );
                                last_err = Some(e);
                                tokio::time::sleep(backoff).await;
                                backoff = (backoff * 2).min(Duration::from_secs(10));
                            }
                        }
                    }

                    if check_ok {
                        info!(stanza = %stanza, "pgBackRest stanza is healthy");
                    } else {
                        let err = last_err.unwrap_or_else(|| {
                            anyhow::anyhow!("pgbackrest check timed out after 60s")
                        });
                        error!(
                            error = %err,
                            stanza = %stanza,
                            "stanza check failed on existing data after 60s window — fail-safe engaged: will NOT run destructive stanza-create or unsolicited full backup"
                        );
                        if let Some(ref url) = url {
                            let _ =
                                notify::send_check_failure(url, &instance, &stanza, &err, retries)
                                    .await;
                        }
                    }
                }
                _ => {}
            }
        });
    }

    // ── 14. Cron scheduler ────────────────────────────────────────────────────
    let scheduler_context = scheduler::SchedulerContext {
        stanza: cfg.pgbackrest_stanza.clone(),
        instance_name: cfg.instance_name.clone(),
        notification_url: cfg.notification_url.clone(),
        notification_retries: cfg.notification_retries,
        configured_repos: cfg.configured_repos(),
        metrics: Some(metrics.clone()),
        cache: Some(telemetry_cache.clone()),
    };
    scheduler::start(cfg.cronfile.clone(), scheduler_context)
        .await
        .context("failed to start cron scheduler")?;

    // ── 15. Periodic telemetry & metrics updater ──────────────────────────────
    {
        let metrics = metrics.clone();
        let stanza = cfg.pgbackrest_stanza.clone();
        let host = "127.0.0.1".to_string();
        let port = cfg.pgport;
        let user = cfg.pguser.clone();
        let database = cfg.pgdatabase.clone();
        let password = cfg.pgpassword.clone();
        let notification_url = cfg.notification_url.clone();
        let instance_name = cfg.instance_name.clone();
        let notification_retries = cfg.notification_retries;
        let mut shutdown = shutdown_rx.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            let mut last_archiver_failed: i64 = 0;
            let mut first_archiver_poll = true;

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        // Query consolidated PostgreSQL telemetry in a single lightweight execution
                        // with strict statement and connection timeouts. Never runs pgbackrest subprocesses.
                        match postgres::stats::collect_engine_stats(
                            &host,
                            port,
                            &user,
                            &database,
                            password.as_deref(),
                        ).await {
                            Ok(stats) => {
                                metrics
                                    .wal_archived_total
                                    .with_label_values(&[&stanza])
                                    .set(stats.archiver.archived_count);
                                metrics
                                    .wal_archive_failed_total
                                    .with_label_values(&[&stanza])
                                    .set(stats.archiver.failed_count);
                                metrics
                                    .postgres_is_in_recovery
                                    .set(if stats.is_in_recovery { 1 } else { 0 });
                                metrics
                                    .postgres_active_connections
                                    .set(stats.active_connections);

                                if first_archiver_poll {
                                    last_archiver_failed = stats.archiver.failed_count;
                                    first_archiver_poll = false;
                                } else if stats.archiver.failed_count > last_archiver_failed {
                                    let delta = stats.archiver.failed_count - last_archiver_failed;
                                    last_archiver_failed = stats.archiver.failed_count;
                                    warn!(
                                        stanza = %stanza,
                                        failed_total = stats.archiver.failed_count,
                                        delta,
                                        "WAL archiving failure detected in pg_stat_archiver"
                                    );
                                    if let Some(ref url) = notification_url {
                                        let _ = notify::send_wal_archive_failure(
                                            url,
                                            &instance_name,
                                            &stanza,
                                            stats.archiver.failed_count,
                                            stats.archiver.last_failed_time.as_deref(),
                                            notification_retries,
                                        )
                                        .await;
                                    }
                                } else if stats.archiver.failed_count < last_archiver_failed {
                                    // PostgreSQL stats were reset or database restarted — re-sync baseline
                                    last_archiver_failed = stats.archiver.failed_count;
                                }
                            }
                            Err(e) => {
                                debug!(
                                    error = %e,
                                    "postgres telemetry collection failed or timed out — skipping this tick"
                                );
                            }
                        }
                    }
                    _ = shutdown.changed() => {
                        break;
                    }
                }
            }
        });
    }

    // ── 16. Supervise PostgreSQL (blocks until exit) ───────────────────────────
    let exit_code = supervisor::supervise(handle, shutdown_tx)
        .await
        .context("supervisor error")?;

    info!(exit_code, "PostgreSQL exited — operator shutting down");
    std::process::exit(exit_code);
}

// ─────────────────────────────────────────────────────────────────────────────
// Setup helpers
// ─────────────────────────────────────────────────────────────────────────────

fn setup_directories(cfg: &Config) -> Result<()> {
    let mut dirs: Vec<&std::path::Path> = vec![
        &cfg.pgdata,
        &cfg.pgback_data,
        std::path::Path::new("/var/log/pgbackrest"),
        std::path::Path::new("/etc/pgbackrest"),
        std::path::Path::new("/tmp/pgbackrest"),
        std::path::Path::new("/var/lib/postgresql/certs"),
    ];

    let default_repo2_posix = std::path::Path::new("/var/lib/pgbackrest2");
    if cfg.is_repo2_enabled() && cfg.pgbackrest_repo2_type == Some(RepoType::Posix) {
        if let Some(ref p) = cfg.pgbackrest_repo2_path {
            dirs.push(std::path::Path::new(p));
        } else {
            dirs.push(default_repo2_posix);
        }
    }

    for dir in &dirs {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("cannot create directory {}", dir.display()))?;
    }

    if nix::unistd::Uid::current().is_root() {
        let ownership = "postgres:postgres";
        let mut chown_args = vec![
            "-R",
            ownership,
            cfg.pgdata.to_str().unwrap_or(""),
            cfg.pgback_data.to_str().unwrap_or(""),
            "/var/log/pgbackrest",
            "/etc/pgbackrest",
            "/tmp/pgbackrest",
            "/var/lib/postgresql/certs",
        ];
        let default_repo2_str = "/var/lib/pgbackrest2";
        if cfg.is_repo2_enabled() && cfg.pgbackrest_repo2_type == Some(RepoType::Posix) {
            if let Some(ref p) = cfg.pgbackrest_repo2_path {
                chown_args.push(p);
            } else {
                chown_args.push(default_repo2_str);
            }
        }
        let _ = std::process::Command::new("chown")
            .args(&chown_args)
            .status();
    }
    Ok(())
}

fn write_pgbackrest_conf(cfg: &Config) -> Result<()> {
    let conf_path = std::path::Path::new("/etc/pgbackrest/pgbackrest.conf");
    if conf_path.exists() {
        info!("pgbackrest.conf already exists — skipping generation");
        return Ok(());
    }

    let cipher_line =
        if cfg.pgbackrest_repo1_cipher_type != autopgbackrest::config::CipherType::None {
            format!("repo1-cipher-type={}\n", cfg.pgbackrest_repo1_cipher_type)
        } else {
            String::new()
        };

    let diff_retention_line = if let Some(diff) = cfg.pgbackrest_repo1_retention_diff {
        format!("repo1-retention-diff={}\n", diff)
    } else {
        String::new()
    };

    let mut s3_lines = String::new();
    if cfg.pgbackrest_repo1_type == RepoType::S3 {
        if let Some(ref bucket) = cfg.pgbackrest_repo1_s3_bucket {
            s3_lines.push_str(&format!("repo1-s3-bucket={}\n", bucket));
        }
        if let Some(ref endpoint) = cfg.pgbackrest_repo1_s3_endpoint {
            s3_lines.push_str(&format!("repo1-s3-endpoint={}\n", endpoint));
        }
        if let Some(ref region) = cfg.pgbackrest_repo1_s3_region {
            s3_lines.push_str(&format!("repo1-s3-region={}\n", region));
        }
        if let Some(ref key) = cfg.pgbackrest_repo1_s3_key {
            s3_lines.push_str(&format!("repo1-s3-key={}\n", key));
        }
        if let Some(ref secret) = cfg.pgbackrest_repo1_s3_key_secret {
            s3_lines.push_str(&format!("repo1-s3-key-secret={}\n", secret));
        }
        if let Some(ref token) = cfg.pgbackrest_repo1_s3_token {
            s3_lines.push_str(&format!("repo1-s3-token={}\n", token));
        }
        if let Some(ref uri_style) = cfg.pgbackrest_repo1_s3_uri_style {
            s3_lines.push_str(&format!("repo1-s3-uri-style={}\n", uri_style));
        }
        if let Some(ref verify_tls) = cfg.pgbackrest_repo1_s3_verify_tls {
            s3_lines.push_str(&format!("repo1-s3-verify-tls={}\n", verify_tls));
        }
    }

    let mut repo2_lines = String::new();
    if cfg.is_repo2_enabled() {
        let repo2_type = cfg.pgbackrest_repo2_type.unwrap_or(RepoType::Posix);
        let repo2_retention_full = cfg
            .pgbackrest_repo2_retention_full
            .unwrap_or(cfg.pgbackrest_repo1_retention_full);
        let repo2_retention_archive = cfg
            .pgbackrest_repo2_retention_archive
            .unwrap_or(cfg.pgbackrest_repo1_retention_archive);

        repo2_lines.push_str("\nrepo2-bundle=y\nrepo2-block=y\n");
        repo2_lines.push_str(&format!("repo2-type={}\n", repo2_type));

        if let Some(ref path) = cfg.pgbackrest_repo2_path {
            repo2_lines.push_str(&format!("repo2-path={}\n", path));
        } else if repo2_type == RepoType::Posix {
            repo2_lines.push_str("repo2-path=/var/lib/pgbackrest2\n");
        } else {
            repo2_lines.push_str("repo2-path=/\n");
        }

        repo2_lines.push_str(&format!("repo2-retention-full={}\n", repo2_retention_full));
        repo2_lines.push_str(&format!(
            "repo2-retention-archive={}\n",
            repo2_retention_archive
        ));

        if let Some(diff) = cfg.pgbackrest_repo2_retention_diff {
            repo2_lines.push_str(&format!("repo2-retention-diff={}\n", diff));
        }

        if let Some(ref cipher) = cfg.pgbackrest_repo2_cipher_type {
            if *cipher != autopgbackrest::config::CipherType::None {
                repo2_lines.push_str(&format!("repo2-cipher-type={}\n", cipher));
            }
        }

        if repo2_type == RepoType::S3 {
            if let Some(ref bucket) = cfg.pgbackrest_repo2_s3_bucket {
                repo2_lines.push_str(&format!("repo2-s3-bucket={}\n", bucket));
            }
            if let Some(ref endpoint) = cfg.pgbackrest_repo2_s3_endpoint {
                repo2_lines.push_str(&format!("repo2-s3-endpoint={}\n", endpoint));
            }
            if let Some(ref region) = cfg.pgbackrest_repo2_s3_region {
                repo2_lines.push_str(&format!("repo2-s3-region={}\n", region));
            }
            if let Some(ref key) = cfg.pgbackrest_repo2_s3_key {
                repo2_lines.push_str(&format!("repo2-s3-key={}\n", key));
            }
            if let Some(ref secret) = cfg.pgbackrest_repo2_s3_key_secret {
                repo2_lines.push_str(&format!("repo2-s3-key-secret={}\n", secret));
            }
            if let Some(ref token) = cfg.pgbackrest_repo2_s3_token {
                repo2_lines.push_str(&format!("repo2-s3-token={}\n", token));
            }
            if let Some(ref uri_style) = cfg.pgbackrest_repo2_s3_uri_style {
                repo2_lines.push_str(&format!("repo2-s3-uri-style={}\n", uri_style));
            }
            if let Some(ref verify_tls) = cfg.pgbackrest_repo2_s3_verify_tls {
                repo2_lines.push_str(&format!("repo2-s3-verify-tls={}\n", verify_tls));
            }
        }
    }

    let content = format!(
        "[{}]\n\
         pg1-path={}\n\
         pg1-port={}\n\
         pg1-user={}\n\
         pg1-database={}\n\
         \n\
         [global]\n\
         start-fast=y\n\
         archive-async=y\n\
         archive-push-queue-max=5GiB\n\
         compress-type=bz2\n\
         compress-level=9\n\
         process-max=2\n\
         log-level-console=info\n\
         log-level-file=detail\n\
         \n\
         repo1-bundle=y\n\
         repo1-block=y\n\
         repo1-type={}\n\
         repo1-path={}\n\
         repo1-retention-full={}\n\
         repo1-retention-archive={}\n\
         {}{}{}{}",
        cfg.pgbackrest_stanza,
        cfg.pgdata.display(),
        cfg.pgport,
        cfg.pguser,
        cfg.pgdatabase,
        cfg.pgbackrest_repo1_type,
        cfg.pgbackrest_repo1_path,
        cfg.pgbackrest_repo1_retention_full,
        cfg.pgbackrest_repo1_retention_archive,
        cipher_line,
        diff_retention_line,
        s3_lines,
        repo2_lines,
    );

    std::fs::write(conf_path, &content)
        .context("failed to write /etc/pgbackrest/pgbackrest.conf")?;

    // Set permissions: 640, root:postgres.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(conf_path, std::fs::Permissions::from_mode(0o640))
            .context("failed to chmod pgbackrest.conf")?;
    }

    if nix::unistd::Uid::current().is_root() {
        let _ = std::process::Command::new("chown")
            .args(["root:postgres", "/etc/pgbackrest/pgbackrest.conf"])
            .status();
    }

    info!("generated /etc/pgbackrest/pgbackrest.conf");
    Ok(())
}

fn generate_ssl_cert(_cfg: &Config) -> Result<()> {
    let cert_dir = std::path::Path::new("/var/lib/postgresql/certs");
    let key = cert_dir.join("server.key");
    let cert = cert_dir.join("server.crt");

    if key.exists() && cert.exists() {
        info!("SSL certificate already exists — skipping generation");
        return Ok(());
    }

    info!("generating self-signed SSL certificate");
    let status = std::process::Command::new("openssl")
        .args(["req", "-new", "-x509", "-days", "3650", "-nodes", "-text"])
        .arg("-out")
        .arg(&cert)
        .arg("-keyout")
        .arg(&key)
        .arg("-subj")
        .arg("/CN=postgres-server")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("failed to run openssl — is it installed?")?;

    if !status.success() {
        bail!("openssl exited with non-zero status generating SSL certificate");
    }

    // 600 permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o600))?;
    }

    if nix::unistd::Uid::current().is_root() {
        let _ = std::process::Command::new("chown")
            .arg("postgres:postgres")
            .arg(&key)
            .arg(&cert)
            .status();
    }

    info!("SSL certificate generated successfully");
    Ok(())
}

fn write_initdb_hook(cfg: &Config) -> Result<()> {
    std::fs::create_dir_all("/docker-entrypoint-initdb.d")
        .context("cannot create /docker-entrypoint-initdb.d")?;

    let hook_path = "/docker-entrypoint-initdb.d/99_pgbackrest_config.sh";
    let stanza = &cfg.pgbackrest_stanza;

    let content = format!(
        r#"#!/bin/bash
# Auto-generated by autopgbackrest operator. Do not edit manually.
echo "Appending pgbackrest config to postgresql.conf..."
cat >> "$PGDATA/postgresql.conf" <<CONF
archive_mode = on
archive_command = 'pgbackrest --stanza={stanza} archive-push %p'
archive_timeout = 300
wal_level = replica
max_wal_senders = 10

ssl=on
ssl_cert_file = '/var/lib/postgresql/certs/server.crt'
ssl_key_file = '/var/lib/postgresql/certs/server.key'
CONF

cat >> "$PGDATA/pg_hba.conf" <<CONF
local   all             all                                     trust
host    all             all             127.0.0.1/32            trust
host    all             all             ::1/128                 trust
hostssl all             all             all                     scram-sha-256
host    all             all             all                     scram-sha-256
CONF
"#,
        stanza = stanza
    );

    std::fs::write(hook_path, &content).context("failed to write initdb hook")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(hook_path, std::fs::Permissions::from_mode(0o755))?;
    }

    info!(path = hook_path, "wrote initdb hook script");
    Ok(())
}

fn write_cronfile(cfg: &Config) -> Result<()> {
    if cfg.cronfile.exists() {
        info!("cronfile already exists — skipping generation");
        return Ok(());
    }

    let stanza = &cfg.pgbackrest_stanza;
    let content = format!(
        "# pgBackRest backup schedule — managed by autopgbackrest\n\
         0 1 * * 0 pgbackrest --stanza={stanza} --type=full backup\n\
         0 1 * * 1-6 pgbackrest --stanza={stanza} --type=diff backup\n\
         0 2-23 * * * pgbackrest --stanza={stanza} --type=incr backup\n\
         0 4 * * 0 pgbackrest --stanza={stanza} verify\n",
        stanza = stanza
    );

    std::fs::write(&cfg.cronfile, &content)
        .with_context(|| format!("failed to write cronfile {}", cfg.cronfile.display()))?;

    if nix::unistd::Uid::current().is_root() {
        let _ = std::process::Command::new("chown")
            .arg("postgres:postgres")
            .arg(&cfg.cronfile)
            .status();
    }

    info!(path = %cfg.cronfile.display(), "wrote default cronfile");
    Ok(())
}

fn ensure_postgresql_config(cfg: &Config) -> Result<()> {
    let conf_path = cfg.pgdata.join("postgresql.conf");
    if conf_path.exists() {
        let content =
            std::fs::read_to_string(&conf_path).context("failed to read postgresql.conf")?;
        let stanza_str = format!("--stanza={}", cfg.pgbackrest_stanza);
        let mut to_append = String::new();

        if !content.contains("archive_command") || !content.contains(&stanza_str) {
            info!("configuring existing postgresql.conf for pgBackRest archiving");
            to_append.push_str(&format!(
                "\n# Added by autopgbackrest (archiving)\n\
                 archive_mode = on\n\
                 archive_command = 'pgbackrest --stanza={stanza} archive-push %p'\n\
                 archive_timeout = 300\n\
                 wal_level = replica\n\
                 max_wal_senders = 10\n",
                stanza = cfg.pgbackrest_stanza
            ));
        }

        if !content.contains("ssl_cert_file") {
            info!("configuring existing postgresql.conf for SSL");
            to_append.push_str(
                "\n# Added by autopgbackrest (SSL)\n\
                 ssl = on\n\
                 ssl_cert_file = '/var/lib/postgresql/certs/server.crt'\n\
                 ssl_key_file = '/var/lib/postgresql/certs/server.key'\n",
            );
        }

        if !to_append.is_empty() {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&conf_path)
                .context("failed to open postgresql.conf for appending")?;
            f.write_all(to_append.as_bytes())?;
        }
    }

    let hba_path = cfg.pgdata.join("pg_hba.conf");
    if hba_path.exists() {
        let content = std::fs::read_to_string(&hba_path).context("failed to read pg_hba.conf")?;

        let has_loopback = content.lines().any(|l| {
            let parts: Vec<&str> = l.split_whitespace().collect();
            parts.len() >= 5
                && parts[0] == "host"
                && parts[1] == "all"
                && parts[2] == "all"
                && parts[3] == "127.0.0.1/32"
                && parts[4] == "trust"
        });

        let has_hostssl_scram = content.lines().any(|l| {
            let parts: Vec<&str> = l.split_whitespace().collect();
            parts.len() >= 5
                && parts[0] == "hostssl"
                && parts[1] == "all"
                && parts[2] == "all"
                && parts[3] == "all"
                && parts[4] == "scram-sha-256"
        });

        let has_host_scram = content.lines().any(|l| {
            let parts: Vec<&str> = l.split_whitespace().collect();
            parts.len() >= 5
                && parts[0] == "host"
                && parts[1] == "all"
                && parts[2] == "all"
                && parts[3] == "all"
                && parts[4] == "scram-sha-256"
        });

        let mut prepend = String::new();
        let mut append = String::new();

        if !has_loopback {
            prepend.push_str(
                "# Added by autopgbackrest (loopback trust)\n\
                 local   all             all                                     trust\n\
                 host    all             all             127.0.0.1/32            trust\n\
                 host    all             all             ::1/128                 trust\n\n",
            );
        }

        if !has_hostssl_scram {
            append.push_str(
                "\n# Added by autopgbackrest (hybrid TLS auth)\n\
                 hostssl all             all             all                     scram-sha-256\n",
            );
        }

        if !has_host_scram {
            append.push_str(
                "\n# Added by autopgbackrest (hybrid non-SSL auth)\n\
                 host    all             all             all                     scram-sha-256\n",
            );
        }

        if !prepend.is_empty() || !append.is_empty() {
            info!("updating existing pg_hba.conf with required authentication rules");
            let updated = format!("{}{}{}", prepend, content, append);
            std::fs::write(&hba_path, updated).context("failed to write updated pg_hba.conf")?;
        }
    }
    Ok(())
}
