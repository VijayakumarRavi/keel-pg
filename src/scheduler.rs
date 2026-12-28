//! Embedded cron scheduler for pgBackRest backup jobs.
//!
//! Reads a crontab-formatted file (standard 5-field cron syntax) and
//! schedules `pgbackrest backup` via `tokio-cron-scheduler`.  Watches the
//! file with `notify` for inotify-based hot-reload — no restart required when
//! the schedule changes.
//!
//! ## Crontab format
//!
//! Standard 5-field cron expression followed by a command string.  Only
//! `pgbackrest` commands and `run-backup.sh`-style invocations are accepted;
//! arbitrary shell commands are ignored for security.
//!
//! ```text
//! 0 1 * * 0       pgbackrest --stanza=production --type=full backup
//! 0 1 * * 1-6     pgbackrest --stanza=production --type=diff backup
//! 0 2-23 * * *    pgbackrest --stanza=production --type=incr backup
//! ```

use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

use anyhow::{Context, Result};
use notify::{Config as NotifyConfig, Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, Mutex};
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{error, info, warn};

use crate::notify as notifier;
use crate::pgbackrest::client;
use crate::pgbackrest::schema::BackupType;

/// The scheduled action to perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronAction {
    /// Run a pgBackRest backup of the given type.
    Backup(BackupType),
    /// Run a pgBackRest verify operation to validate repository integrity.
    Verify,
}

impl std::fmt::Display for CronAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Backup(bt) => write!(f, "backup ({})", bt),
            Self::Verify => write!(f, "verify"),
        }
    }
}

/// A single parsed cron entry.
#[derive(Debug, Clone)]
pub struct CronEntry {
    /// 5-field cron expression (e.g. `0 1 * * 0`).
    pub schedule: String,
    /// Action to execute (backup or verify).
    pub action: CronAction,
    /// Original raw command string (for logging).
    pub raw_command: String,
    /// Optional specific repository target (e.g. `--repo=1` or `--repo=2`).
    pub repo: Option<u8>,
}

impl CronEntry {
    /// Convenience helper returning the backup type if this is a backup entry.
    #[must_use]
    pub fn backup_type(&self) -> Option<&BackupType> {
        match &self.action {
            CronAction::Backup(bt) => Some(bt),
            CronAction::Verify => None,
        }
    }
}

/// Parse a crontab file into a list of recognised backup and verify entries.
///
/// Lines that are blank, start with `#`, or contain commands we don't
/// recognise are silently skipped.
///
/// # Errors
/// Returns an error if `path` cannot be read from the filesystem.
pub fn parse_cronfile(path: &Path) -> Result<Vec<CronEntry>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read cronfile {}", path.display()))?;

    let mut entries = Vec::new();

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut fields = line.split_whitespace();
        let schedule = fields.by_ref().take(5).collect::<Vec<_>>().join(" ");
        let command = fields.collect::<Vec<_>>().join(" ");
        anyhow::ensure!(!command.is_empty(), "incomplete cron entry");
        let program = command
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next();
        if !matches!(program, Some("pgbackrest" | "run-backup.sh")) {
            continue;
        }
        expression(&schedule)?;
        let repo = extract_repo(&command);
        if command.contains("--repo") {
            anyhow::ensure!(matches!(repo, Some(1 | 2)), "invalid repository option");
        }
        if let Some(action) = extract_action(&command) {
            if program == Some("pgbackrest") {
                let verb = if action == CronAction::Verify {
                    "verify"
                } else {
                    "backup"
                };
                anyhow::ensure!(
                    command.split_whitespace().any(|v| v == verb),
                    "missing pgbackrest action"
                );
            }
            entries.push(CronEntry {
                schedule,
                action,
                raw_command: command,
                repo,
            });
        } else {
            anyhow::bail!("invalid backup or verify action");
        }
    }

    Ok(entries)
}

/// Execution context and runtime dependencies for scheduled backup jobs.
#[derive(Clone)]
pub struct SchedulerContext {
    pub stanza: String,
    pub instance_name: String,
    pub notification_url: Option<String>,
    pub notification_retries: u32,
    pub configured_repos: Vec<u8>,
    pub metrics: Option<crate::server::Metrics>,
    pub cache: Option<crate::server::TelemetryCache>,
}

/// Start the scheduler from the given cronfile path.
///
/// Spawns a background task that watches the file for changes and rebuilds
/// the schedule on modification.
pub async fn start(cronfile: PathBuf, context: SchedulerContext) -> Result<()> {
    start_ready(cronfile, context, PathBuf::new(), false).await
}

pub async fn start_ready(
    cronfile: PathBuf,
    context: SchedulerContext,
    pgdata: PathBuf,
    catch_up: bool,
) -> Result<()> {
    let entries = parse_cronfile(&cronfile)?;
    anyhow::ensure!(!entries.is_empty(), "no valid scheduled jobs");
    let op_lock = Arc::new(Mutex::new(()));
    let mut sched = build_with_lock(&entries, &context, &op_lock).await?;
    if let Some(m) = &context.metrics {
        m.config_reload_success.set(1);
    }
    let monitor = context.clone();
    let monitor_lock = op_lock.clone();
    let reconcile = Duration::from_secs(crate::config::positive("KEEL_RECONCILE_SECS", 900)?);
    tokio::spawn(async move {
        let id = if catch_up {
            cluster_id(&pgdata).await
        } else {
            None
        };
        let mut startup = true;
        loop {
            for &repo in &monitor.configured_repos {
                let guard = monitor_lock.lock().await;
                let info = client::info_repo(Some(&monitor.stanza), Some(repo)).await;
                let stanza = info.as_ref().ok().and_then(|list| {
                    list.iter()
                        .find(|s| s.name == monitor.stanza && s.status.is_ok())
                });
                if let Some(m) = &monitor.metrics {
                    let label = repo.to_string();
                    m.repo_available
                        .with_label_values(&[&label])
                        .set(stanza.is_some() as i64);
                    if let Some(st) = stanza {
                        m.backup_last_success_timestamp_seconds
                            .with_label_values(&[&label])
                            .set(st.latest_backup().map_or(0, |b| b.timestamp.stop));
                    }
                }
                if let (Some(cache), Some(st)) = (&monitor.cache, stanza) {
                    cache.update_from_info(std::slice::from_ref(st), &monitor.stanza, repo);
                }
                drop(guard);
                if let (true, Some(system), Some(st)) = (startup, id, stanza) {
                    if st
                        .db
                        .iter()
                        .max_by_key(|db| db.id)
                        .and_then(|d| d.system_id)
                        == Some(system)
                        && st.has_backups()
                    {
                        if let Some(kind) = missed_backup(&entries, repo, st, Utc::now()) {
                            info!(repo, %kind, "catching up missed backup");
                            tokio::spawn(run_job(
                                monitor.clone(),
                                monitor_lock.clone(),
                                CronAction::Backup(kind),
                                repo,
                            ));
                        }
                    }
                }
            }
            startup = false;
            tokio::time::sleep(reconcile).await;
        }
    });

    // File-watcher channel.
    let (tx, mut rx) = mpsc::channel::<()>(8);

    let cronfile_watch = cronfile.clone();
    let cronfile_name = cronfile.file_name().map(|n| n.to_os_string());
    let mut watcher: RecommendedWatcher = Watcher::new(
        move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                use notify::EventKind::*;
                let matches_file = if let Some(ref target_name) = cronfile_name {
                    event
                        .paths
                        .iter()
                        .any(|p| p.file_name() == Some(target_name.as_os_str()))
                } else {
                    true
                };
                if matches_file {
                    match event.kind {
                        Modify(_) | Create(_) | Remove(_) => {
                            let _ = tx.try_send(());
                        }
                        _ => {}
                    }
                }
            }
        },
        NotifyConfig::default(),
    )
    .context("failed to create inotify watcher")?;

    let watch_dir = cronfile_watch
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("/etc/pgbackrest"));

    if watch_dir.exists() {
        if let Err(e) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
            warn!(error = %e, dir = %watch_dir.display(), "failed to watch cronfile directory — inotify hot-reload disabled");
        }
    } else if cronfile_watch.exists() {
        if let Err(e) = watcher.watch(&cronfile_watch, RecursiveMode::NonRecursive) {
            warn!(error = %e, path = %cronfile_watch.display(), "failed to watch cronfile — inotify hot-reload disabled");
        }
    }

    // Keep watcher alive in a background task.
    let reload_context = context.clone();
    tokio::spawn(async move {
        let _watcher = watcher; // keep alive

        while let Some(()) = rx.recv().await {
            tokio::time::sleep(Duration::from_millis(300)).await;
            while rx.try_recv().is_ok() {}
            if let Some(m) = &reload_context.metrics {
                m.config_reload_success.set(0);
            }
            info!(path = %cronfile.display(), "cronfile changed — reloading schedule");
            let new_entries = match parse_cronfile(&cronfile) {
                Ok(e) if !e.is_empty() => e,
                Ok(_) => {
                    error!("empty cronfile rejected, keeping old schedule");
                    continue;
                }
                Err(e) => {
                    error!(error = %e, "failed to parse updated cronfile — keeping old schedule");
                    continue;
                }
            };

            match build_with_lock(&new_entries, &reload_context, &op_lock).await {
                Ok(mut new_sched) => {
                    if let Err(e) = sched.shutdown().await {
                        error!(error = %e, "failed to stop previous scheduler");
                        let _ = new_sched.shutdown().await;
                        continue;
                    }
                    sched = new_sched;
                    if let Some(m) = &reload_context.metrics {
                        m.config_reload_success.set(1);
                    }
                    info!("scheduler reloaded successfully");
                }
                Err(e) => {
                    error!(error = %e, "failed to build new scheduler — keeping old schedule");
                }
            }
        }
    });

    Ok(())
}

/// Build a fresh [`JobScheduler`] from the given entries.
pub async fn build_scheduler(
    entries: &[CronEntry],
    context: &SchedulerContext,
) -> Result<JobScheduler> {
    build_with_lock(entries, context, &Arc::new(Mutex::new(()))).await
}

async fn build_with_lock(
    entries: &[CronEntry],
    context: &SchedulerContext,
    op_lock: &Arc<Mutex<()>>,
) -> Result<JobScheduler> {
    let sched = JobScheduler::new()
        .await
        .context("failed to create JobScheduler")?;

    if entries.is_empty() {
        warn!("no cron entries found — no backups will be scheduled");
        sched.start().await?;
        return Ok(sched);
    }

    for entry in entries {
        let repos = if let Some(repo) = entry.repo {
            anyhow::ensure!(
                context.configured_repos.contains(&repo),
                "unconfigured repository {repo}"
            );
            vec![repo]
        } else if context.configured_repos.is_empty() {
            vec![1]
        } else {
            context.configured_repos.clone()
        };
        let action = entry.action.clone();
        let ctx = context.clone();
        let lock = op_lock.clone();
        let quartz_expr = format!("0 {}", entry.schedule);
        let job = Job::new_async(quartz_expr.as_str(), move |_, _| {
            let mut jobs = tokio::task::JoinSet::new();
            for &repo in &repos {
                jobs.spawn(run_job(ctx.clone(), lock.clone(), action.clone(), repo));
            }
            Box::pin(async move {
                while let Some(result) = jobs.join_next().await {
                    if let Err(e) = result {
                        error!(error=%e,"scheduled job failed");
                    }
                }
            })
        })
        .with_context(|| format!("invalid cron expression: {quartz_expr}"))?;

        sched
            .add(job)
            .await
            .context("failed to add job to scheduler")?;
        info!(schedule = %entry.schedule, action = %entry.action, ?entry.repo, "scheduled cron job");
    }

    sched.start().await.context("failed to start scheduler")?;
    Ok(sched)
}

#[must_use]
pub fn default_schedule(stanza: &str) -> String {
    format!(
        "# Backup schedule managed by Keel-PG\n\
        0 1 * * 0 pgbackrest --stanza={stanza} --type=full backup\n\
        0 1 * * 1-6 pgbackrest --stanza={stanza} --type=diff backup\n\
        0 2-23 * * * pgbackrest --stanza={stanza} --type=incr backup\n\
        30 4 * * 0 pgbackrest --stanza={stanza} verify\n"
    )
}

fn expression(schedule: &str) -> Result<croner::Cron> {
    Ok(croner::parser::CronParser::builder()
        .dom_and_dow(true)
        .build()
        .parse(schedule)?)
}

async fn cluster_id(pgdata: &Path) -> Option<u64> {
    let output = timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("pg_controldata")
            .env("LC_ALL", "C")
            .arg(pgdata)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            line.strip_prefix("Database system identifier:")?
                .trim()
                .parse()
                .ok()
        })
}

fn missed_backup(
    entries: &[CronEntry],
    repo: u8,
    st: &crate::pgbackrest::schema::StanzaInfo,
    now: chrono::DateTime<Utc>,
) -> Option<BackupType> {
    // A stronger backup satisfies weaker schedules up to its completion.
    for kind in [BackupType::Full, BackupType::Diff, BackupType::Incr] {
        let last = st
            .backup
            .iter()
            .filter(|b| {
                b.backup_type == BackupType::Full
                    || b.backup_type == kind
                    || kind == BackupType::Incr
            })
            .map(|b| b.timestamp.stop)
            .max()?;
        let overdue = entries
            .iter()
            .filter(|e| e.repo.map_or(true, |r| r == repo) && e.backup_type() == Some(&kind))
            .any(|entry| {
                expression(&entry.schedule)
                    .ok()
                    .and_then(|cron| cron.find_previous_occurrence(&now, true).ok())
                    .is_some_and(|t| t.timestamp() > last)
            });
        if overdue {
            return Some(kind);
        }
    }
    None
}

fn transient(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}").to_lowercase();
    [
        "timed out",
        "timeout",
        "connection refused",
        "connection reset",
        "temporarily unavailable",
        "could not acquire lock",
        "unable to acquire lock",
        "service unavailable",
        "slowdown",
        "network is unreachable",
        "[503]",
        "[429]",
    ]
    .iter()
    .any(|text| message.contains(text))
}

async fn run_job(ctx: SchedulerContext, lock: Arc<Mutex<()>>, action: CronAction, repo: u8) {
    let label = repo.to_string();
    let labels = &[label.as_str()];
    let job_label = action.to_string();
    let mut backoff = [60, 300, 900, 1800].into_iter();
    if let Some(m) = &ctx.metrics {
        m.scheduler_last_run_timestamp_seconds
            .set(Utc::now().timestamp());
    }
    loop {
        let guard = match lock.try_lock() {
            Ok(g) => g,
            Err(_) => {
                if let Some(m) = &ctx.metrics {
                    m.job_delayed_total
                        .with_label_values(&[&label, &job_label])
                        .inc();
                }
                let Ok(g) = timeout(Duration::from_secs(1800), lock.lock()).await else {
                    if let Some(m) = &ctx.metrics {
                        m.backup_skipped_total
                            .with_label_values(&[&label, &job_label])
                            .inc();
                    }
                    warn!(repo,%action,"job queue deadline exceeded");
                    return;
                };
                g
            }
        };
        let result = match &action {
            CronAction::Backup(kind) => {
                info!(repo,%kind, "cron-triggered backup starting");
                if let Some(m) = &ctx.metrics {
                    m.backup_in_progress.with_label_values(labels).set(1);
                }
                let result = client::backup_repo(&ctx.stanza, kind.clone(), Some(repo)).await;
                if let Some(m) = &ctx.metrics {
                    m.backup_in_progress.with_label_values(labels).set(0);
                    let failed = m.backup_consecutive_failures.with_label_values(labels);
                    let outcome = if result.is_ok() {
                        m.backup_last_success_timestamp_seconds
                            .with_label_values(labels)
                            .set(Utc::now().timestamp());
                        failed.set(0);
                        "success"
                    } else {
                        failed.inc();
                        "failure"
                    };
                    m.backup_runs_total
                        .with_label_values(&[&kind.to_string(), outcome])
                        .inc();
                }
                if let (Some(cache), Ok(record)) = (&ctx.cache, &result) {
                    cache.record_backup(record, repo);
                }
                result.map(Some)
            }
            CronAction::Verify => {
                let result = client::verify_repo(&ctx.stanza, Some(repo)).await;
                if let (Some(m), Ok(())) = (&ctx.metrics, &result) {
                    m.verify_last_success_timestamp_seconds
                        .with_label_values(labels)
                        .set(Utc::now().timestamp());
                }
                result.map(|_| None)
            }
        };
        drop(guard);
        if let Err(e) = &result {
            error!(repo,%action,error=%e,"scheduled operation failed");
            if matches!(action, CronAction::Backup(_)) && transient(e) {
                if let Some(delay) = backoff.next() {
                    warn!(repo, delay, "retrying transient backup failure");
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    continue;
                }
            }
        }
        if let Some(url) = &ctx.notification_url {
            let retries = ctx.notification_retries;
            let instance = &ctx.instance_name;
            let _ = match (&action, result) {
                (_, Ok(Some(record))) => {
                    notifier::send_success(url, instance, &record, retries).await
                }
                (_, Ok(None)) => {
                    notifier::send_verify_success(url, instance, &ctx.stanza, Some(repo), retries)
                        .await
                }
                (CronAction::Backup(kind), Err(e)) => {
                    notifier::send_failure(url, instance, kind, Some(repo), &e, retries).await
                }
                (CronAction::Verify, Err(e)) => {
                    notifier::send_verify_failure(
                        url,
                        instance,
                        &ctx.stanza,
                        Some(repo),
                        &e,
                        retries,
                    )
                    .await
                }
            };
        }
        break;
    }
}

/// Extract optional `--repo` argument from command string.
#[must_use]
pub fn extract_repo(command: &str) -> Option<u8> {
    if let Some(pos) = command.find("--repo=") {
        let rest = &command[pos + 7..];
        let token = rest.split_whitespace().next()?;
        return token.parse::<u8>().ok();
    }
    None
}

/// Extract the action (backup type or verify) from a crontab command string.
pub fn extract_action(command: &str) -> Option<CronAction> {
    // 1. Verify operation
    if command.contains("verify")
        && (command.contains("pgbackrest") || command.contains("run-backup.sh"))
    {
        return Some(CronAction::Verify);
    }

    // 2. Backup operation
    extract_backup_type(command).map(CronAction::Backup)
}

/// Extract the backup type from a crontab command string.
///
/// Accepts patterns:
/// - `pgbackrest ... --type=full backup`
/// - `run-backup.sh full`
fn extract_backup_type(command: &str) -> Option<BackupType> {
    // Pattern 1: --type=<kind>
    if let Some(pos) = command.find("--type=") {
        let rest = &command[pos + 7..];
        let kind = rest.split_whitespace().next()?;
        return match kind {
            "full" => Some(BackupType::Full),
            "diff" => Some(BackupType::Diff),
            "incr" => Some(BackupType::Incr),
            _ => None,
        };
    }

    // Pattern 2: run-backup.sh <kind>
    if command.contains("run-backup.sh") {
        let words: Vec<&str> = command.split_whitespace().collect();
        for (i, w) in words.iter().enumerate() {
            if w.ends_with("run-backup.sh") {
                if let Some(kind) = words.get(i + 1) {
                    return match *kind {
                        "full" => Some(BackupType::Full),
                        "diff" => Some(BackupType::Diff),
                        "incr" => Some(BackupType::Incr),
                        _ => None,
                    };
                }
            }
        }
    }

    // Pattern 3: bare `pgbackrest backup` defaults to incr.
    if command.contains("pgbackrest") && command.contains("backup") {
        return Some(BackupType::Incr);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn retries_only_transient_errors() {
        assert!(transient(&anyhow::anyhow!("connection reset by peer")));
        assert!(!transient(&anyhow::anyhow!("invalid cipher passphrase")));
    }

    #[test]
    fn catch_up_observes_repo_and_completed_full() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "0\t1  * * * pgbackrest --repo=2 --type=diff backup",
        )
        .unwrap();
        let entries = parse_cronfile(file.path()).unwrap();
        let st = serde_json::from_str(r#"{"name":"production","status":{"code":0,"message":"ok"},
            "backup":[{"label":"a","type":"full","timestamp":{"start":0,"stop":4000},"info":{"repository":{}}}]}"#).unwrap();
        let today = chrono::DateTime::from_timestamp(5000, 0).unwrap();
        let tomorrow = today + chrono::Duration::days(1);
        assert_eq!(missed_backup(&entries, 2, &st, today), None);
        assert_eq!(missed_backup(&entries, 1, &st, tomorrow), None);
        assert_eq!(
            missed_backup(&entries, 2, &st, tomorrow),
            Some(BackupType::Diff)
        );
    }

    #[test]
    fn test_extract_backup_type_type_flag() {
        assert_eq!(
            extract_backup_type("pgbackrest --stanza=prod --type=full backup"),
            Some(BackupType::Full)
        );
        assert_eq!(
            extract_backup_type("pgbackrest --stanza=prod --type=diff backup"),
            Some(BackupType::Diff)
        );
        assert_eq!(
            extract_backup_type("pgbackrest --stanza=prod --type=incr backup"),
            Some(BackupType::Incr)
        );
    }

    #[test]
    fn test_extract_backup_type_run_backup_sh() {
        assert_eq!(
            extract_backup_type("/usr/local/bin/run-backup.sh full"),
            Some(BackupType::Full)
        );
        assert_eq!(
            extract_backup_type("run-backup.sh diff"),
            Some(BackupType::Diff)
        );
    }

    #[test]
    fn test_extract_backup_type_unrecognised() {
        assert_eq!(extract_backup_type("echo hello"), None);
        assert_eq!(extract_backup_type("pgbackrest verify"), None);
    }

    #[test]
    fn test_extract_action() {
        assert_eq!(
            extract_action("pgbackrest --stanza=prod --type=full backup"),
            Some(CronAction::Backup(BackupType::Full))
        );
        assert_eq!(
            extract_action("pgbackrest --stanza=prod verify"),
            Some(CronAction::Verify)
        );
        assert_eq!(
            extract_action("/usr/local/bin/run-backup.sh verify"),
            Some(CronAction::Verify)
        );
        assert_eq!(extract_action("echo hello"), None);
    }

    #[test]
    fn test_parse_cronfile_basic() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "# comment line").unwrap();
        writeln!(f, "0 1 * * 0 /usr/local/bin/run-backup.sh full").unwrap();
        writeln!(f, "0 1 * * 1-6 /usr/local/bin/run-backup.sh diff").unwrap();
        writeln!(f, "0 2-23 * * * /usr/local/bin/run-backup.sh incr").unwrap();
        writeln!(f, "0 4 * * 0 pgbackrest --stanza=production verify").unwrap();

        let entries = parse_cronfile(f.path()).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].action, CronAction::Backup(BackupType::Full));
        assert_eq!(entries[1].action, CronAction::Backup(BackupType::Diff));
        assert_eq!(entries[2].action, CronAction::Backup(BackupType::Incr));
        assert_eq!(entries[3].action, CronAction::Verify);
        assert_eq!(entries[0].backup_type(), Some(&BackupType::Full));
        assert_eq!(entries[3].backup_type(), None);
    }

    #[test]
    fn test_parse_cronfile_empty_file() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "# only comments").unwrap();
        let entries = parse_cronfile(f.path()).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_parse_cronfile_missing_file() {
        let result = parse_cronfile(std::path::Path::new("/tmp/__no_such_cronfile__"));
        assert!(result.is_err());
    }

    #[test]
    fn test_extract_repo() {
        assert_eq!(
            extract_repo("pgbackrest --stanza=prod --type=full --repo=1 backup"),
            Some(1)
        );
        assert_eq!(
            extract_repo("pgbackrest --stanza=prod --type=diff --repo=2 backup"),
            Some(2)
        );
        assert_eq!(
            extract_repo("pgbackrest --stanza=prod --type=incr backup"),
            None
        );
    }

    #[test]
    fn test_parse_cronfile_with_repo() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            "0 1 * * 0 pgbackrest --stanza=prod --repo=2 --type=full backup"
        )
        .unwrap();
        let entries = parse_cronfile(f.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].repo, Some(2));
    }

    #[test]
    fn test_default_entries_are_sane() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(file.path(), default_schedule("production")).unwrap();
        let defaults = parse_cronfile(file.path()).unwrap();
        assert_eq!(defaults.len(), 4);
        assert_eq!(defaults[0].action, CronAction::Backup(BackupType::Full));
        assert_eq!(defaults[3].action, CronAction::Verify);
    }
}
