//! Embedded cron scheduler for pgBackRest backup jobs.
//!
//! Reads a crontab-formatted file (same format that supercronic accepted) and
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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use notify::{Config as NotifyConfig, Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, Mutex};
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{debug, error, info, warn};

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

        // Split into at most 6 tokens: 5 cron fields + the rest is the command.
        let parts: Vec<&str> = line.splitn(6, ' ').collect();
        if parts.len() < 6 {
            warn!(
                line,
                "skipping malformed crontab line (fewer than 6 fields)"
            );
            continue;
        }

        let schedule = parts[0..5].join(" ");
        let command = parts[5].trim();
        let repo = extract_repo(command);

        // Recognise backup or verify actions.
        if let Some(action) = extract_action(command) {
            entries.push(CronEntry {
                schedule,
                action,
                raw_command: command.to_string(),
                repo,
            });
        } else {
            debug!(command, "skipping non-pgbackrest crontab entry");
        }
    }

    Ok(entries)
}

/// Start the scheduler from the given cronfile path.
///
/// Spawns a background task that watches the file for changes and rebuilds
/// the schedule on modification.
#[allow(clippy::too_many_arguments)]
pub async fn start(
    cronfile: PathBuf,
    stanza: String,
    notification_url: Option<String>,
    instance_name: String,
    notification_retries: u32,
    configured_repos: Vec<u8>,
    metrics: Option<crate::server::Metrics>,
    cache: Option<crate::server::TelemetryCache>,
) -> Result<()> {
    // Initial load.
    let entries = parse_cronfile(&cronfile).unwrap_or_else(|e| {
        warn!(error = %e, "could not parse cronfile — using built-in defaults");
        default_entries()
    });

    let repos = configured_repos.clone();
    let m_init = metrics.clone();
    let c_init = cache.clone();
    let sched = Arc::new(Mutex::new(
        build_scheduler(
            &entries,
            stanza.clone(),
            notification_url.clone(),
            &instance_name,
            notification_retries,
            &repos,
            m_init,
            c_init,
        )
        .await?,
    ));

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
    tokio::spawn(async move {
        let _watcher = watcher; // keep alive

        while let Some(()) = rx.recv().await {
            info!(path = %cronfile.display(), "cronfile changed — reloading schedule");
            let new_entries = match parse_cronfile(&cronfile) {
                Ok(e) => e,
                Err(e) => {
                    error!(error = %e, "failed to parse updated cronfile — keeping old schedule");
                    continue;
                }
            };

            match build_scheduler(
                &new_entries,
                stanza.clone(),
                notification_url.clone(),
                &instance_name,
                notification_retries,
                &repos,
                metrics.clone(),
                cache.clone(),
            )
            .await
            {
                Ok(new_sched) => {
                    let mut lock = sched.lock().await;
                    *lock = new_sched;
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
#[allow(clippy::too_many_arguments)]
pub async fn build_scheduler(
    entries: &[CronEntry],
    stanza: String,
    notification_url: Option<String>,
    instance_name: &str,
    notification_retries: u32,
    configured_repos: &[u8],
    metrics: Option<crate::server::Metrics>,
    cache: Option<crate::server::TelemetryCache>,
) -> Result<JobScheduler> {
    let sched = JobScheduler::new()
        .await
        .context("failed to create JobScheduler")?;

    if entries.is_empty() {
        warn!("no cron entries found — no backups will be scheduled");
        sched.start().await?;
        return Ok(sched);
    }

    // Shared concurrency guard: prevents concurrent scheduled jobs from colliding on pgBackRest lock files.
    let op_lock = Arc::new(Mutex::new(()));
    let repos_list: Vec<u8> = configured_repos.to_vec();

    for entry in entries {
        let action = entry.action.clone();
        let stanza = stanza.clone();
        let url = notification_url.clone();
        let instance = instance_name.to_string();
        let retries = notification_retries;
        let schedule = entry.schedule.clone();
        let job_lock = op_lock.clone();
        let entry_repo = entry.repo;
        let active_repos = repos_list.clone();
        let job_metrics = metrics.clone();
        let job_cache = cache.clone();

        // tokio-cron-scheduler uses quartz-style 7-field OR standard 5-field.
        // We use the 5-field form with a leading `0` second field.
        let quartz_expr = format!("0 {}", schedule);

        let job = Job::new_async(quartz_expr.as_str(), move |_uuid, _lock| {
            let act = action.clone();
            let stanza = stanza.clone();
            let url = url.clone();
            let instance = instance.clone();
            let lock = job_lock.clone();
            let repos = active_repos.clone();
            let m = job_metrics.clone();
            let c = job_cache.clone();

            Box::pin(async move {
                let Ok(_guard) = lock.try_lock() else {
                    warn!(
                        action = %act,
                        stanza = %stanza,
                        "another backup or verify operation is currently in progress — skipping scheduled run"
                    );
                    return;
                };

                let target_repos: Vec<Option<u8>> = match entry_repo {
                    Some(r) => vec![Some(r)],
                    None => {
                        if repos.is_empty() {
                            vec![None]
                        } else {
                            repos.iter().map(|&r| Some(r)).collect()
                        }
                    }
                };

                match act {
                    CronAction::Backup(bt) => {
                        for repo in target_repos {
                            info!(?bt, ?repo, stanza = %stanza, "cron-triggered backup starting");
                            match client::backup_repo(&stanza, bt.clone(), repo).await {
                                Ok(result) => {
                                    info!(
                                        ?repo,
                                        duration = ?result.duration,
                                        "backup completed successfully"
                                    );
                                    if let Some(ref cache) = c {
                                        cache.record_backup(&result, repo.unwrap_or(1));
                                    }
                                    if let Some(ref metrics) = m {
                                        metrics
                                            .backup_runs_total
                                            .with_label_values(&[&bt.to_string(), "success"])
                                            .inc();
                                    }
                                    if let Some(ref url) = url {
                                        let _ = notifier::send_success(url, &instance, &result, retries).await;
                                    }
                                }
                                Err(e) => {
                                    error!(?repo, error = %e, "cron-triggered backup failed");
                                    if let Some(ref metrics) = m {
                                        metrics
                                            .backup_runs_total
                                            .with_label_values(&[&bt.to_string(), "failure"])
                                            .inc();
                                    }
                                    if let Some(ref url) = url {
                                        let _ = notifier::send_failure(url, &instance, &bt, repo, &e, retries).await;
                                    }
                                }
                            }
                        }
                    }
                    CronAction::Verify => {
                        for repo in target_repos {
                            info!(?repo, stanza = %stanza, "cron-triggered backup verification starting");
                            match client::verify_repo(&stanza, repo).await {
                                Ok(()) => {
                                    info!(?repo, stanza = %stanza, "cron-triggered verification completed successfully");
                                    if let Some(ref url) = url {
                                        let _ = notifier::send_verify_success(url, &instance, &stanza, repo, retries).await;
                                    }
                                }
                                Err(e) => {
                                    error!(?repo, error = %e, stanza = %stanza, "cron-triggered verification failed");
                                    if let Some(ref url) = url {
                                        let _ = notifier::send_verify_failure(url, &instance, &stanza, repo, &e, retries).await;
                                    }
                                }
                            }
                        }
                    }
                }
            })
        })
        .with_context(|| format!("invalid cron expression: {}", quartz_expr))?;

        sched
            .add(job)
            .await
            .context("failed to add job to scheduler")?;
        info!(schedule = %entry.schedule, action = %entry.action, ?entry.repo, "scheduled cron job");
    }

    sched.start().await.context("failed to start scheduler")?;
    Ok(sched)
}

/// Default backup and verify schedule (mirrors production standard defaults).
fn default_entries() -> Vec<CronEntry> {
    vec![
        CronEntry {
            schedule: "0 1 * * 0".into(),
            action: CronAction::Backup(BackupType::Full),
            raw_command: "pgbackrest --stanza=production --type=full backup".into(),
            repo: None,
        },
        CronEntry {
            schedule: "0 1 * * 1-6".into(),
            action: CronAction::Backup(BackupType::Diff),
            raw_command: "pgbackrest --stanza=production --type=diff backup".into(),
            repo: None,
        },
        CronEntry {
            schedule: "0 2-23 * * *".into(),
            action: CronAction::Backup(BackupType::Incr),
            raw_command: "pgbackrest --stanza=production --type=incr backup".into(),
            repo: None,
        },
        CronEntry {
            schedule: "0 4 * * 0".into(),
            action: CronAction::Verify,
            raw_command: "pgbackrest --stanza=production verify".into(),
            repo: None,
        },
    ]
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
        let defaults = default_entries();
        assert_eq!(defaults.len(), 4);
        assert_eq!(defaults[0].action, CronAction::Backup(BackupType::Full));
        assert_eq!(defaults[3].action, CronAction::Verify);
    }
}
