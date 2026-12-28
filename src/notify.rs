//! Notification dispatcher using Mercurio.
//!
//! Mercurio is an Apprise-compatible Rust notification library supporting 150+
//! services (Discord, Telegram, Slack, ntfy, Pushover, Gotify, generic webhooks,
//! email, Matrix, etc.) via URL schemes.
//!
//! Multiple notification destinations can be specified as comma-separated
//! or newline-separated URLs in the `NOTIFICATION_URL` environment variable.
//! Notifications are dispatched asynchronously in background tasks and will never
//! block the supervisor or PostgreSQL lifecycle.

use anyhow::{Context, Result};
use mercurio::{AsyncMercurio, Message, NotifyType};
use tracing::{info, warn};

use crate::pgbackrest::client::BackupResult;
use crate::pgbackrest::schema::BackupType;

/// Format raw byte count into a human-readable string (KiB, MiB, GiB).
#[must_use]
pub fn format_bytes(bytes: i64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KiB", b / KIB)
    } else {
        format!("{} B", bytes)
    }
}

/// Send a backup-success notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_success(
    urls: &str,
    instance_name: &str,
    result: &BackupResult,
    retries: u32,
) -> Result<()> {
    let repo_label = match result.repo {
        Some(r) => format!(" (repo{})", r),
        None => String::new(),
    };
    let title = format!(
        "✅ [{}] PostgreSQL Backup Successful{}",
        instance_name, repo_label
    );
    let mut body = format!(
        "Stanza: {}\nRepository: {}\nBackup Type: {}\nDuration: {}s\nStatus: Complete",
        result.stanza,
        result
            .repo
            .map(|r| format!("repo{}", r))
            .unwrap_or_else(|| "default".into()),
        result.backup_type,
        result.duration.as_secs()
    );

    if let Some(db_size) = result.database_size {
        body.push_str(&format!("\nDatabase Size: {}", format_bytes(db_size)));
    }
    if let Some(repo_size) = result.repo_size {
        body.push_str(&format!("\nBackup Size: {}", format_bytes(repo_size)));
    }

    notify(urls, &title, &body, NotifyType::Success, retries).await
}

/// Send a backup-failure notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_failure(
    urls: &str,
    instance_name: &str,
    backup_type: &BackupType,
    repo: Option<u8>,
    err: &anyhow::Error,
    retries: u32,
) -> Result<()> {
    let repo_label = match repo {
        Some(r) => format!(" (repo{})", r),
        None => String::new(),
    };
    let title = format!(
        "🚨 [{}] PostgreSQL Backup FAILED!{}",
        instance_name, repo_label
    );
    let body = format!(
        "Repository: {}\nBackup Type: {}\nError: {:#}\nAction: Inspect container logs immediately",
        repo.map(|r| format!("repo{}", r))
            .unwrap_or_else(|| "default".into()),
        backup_type,
        err
    );

    notify(urls, &title, &body, NotifyType::Failure, retries).await
}

/// Send a restore-start notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_restore_start(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    repo: Option<u8>,
    target: Option<&crate::pgbackrest::client::RestoreTarget>,
    retries: u32,
) -> Result<()> {
    let repo_str = repo
        .map(|r| format!("repo{}", r))
        .unwrap_or_else(|| "default".into());
    let target_str = format_restore_target(target);
    let title = format!(
        "🔄 [{}] PostgreSQL Restore Started ({})",
        instance_name, repo_str
    );
    let body = format!(
        "Stanza: {}\nRepository: {}\nTarget: {}\nStatus: In Progress",
        stanza, repo_str, target_str
    );

    notify(urls, &title, &body, NotifyType::Info, retries).await
}

/// Send a restore-success notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_restore_success(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    repo: Option<u8>,
    target: Option<&crate::pgbackrest::client::RestoreTarget>,
    duration: std::time::Duration,
    retries: u32,
) -> Result<()> {
    let repo_str = repo
        .map(|r| format!("repo{}", r))
        .unwrap_or_else(|| "default".into());
    let target_str = format_restore_target(target);
    let title = format!(
        "✅ [{}] PostgreSQL Restore Successful ({})",
        instance_name, repo_str
    );
    let body = format!(
        "Stanza: {}\nRepository: {}\nDuration: {}s\nTarget: {}\nStatus: Complete",
        stanza,
        repo_str,
        duration.as_secs(),
        target_str
    );

    notify(urls, &title, &body, NotifyType::Success, retries).await
}

/// Send a restore-failure notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_restore_failure(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    repo: Option<u8>,
    target: Option<&crate::pgbackrest::client::RestoreTarget>,
    err: &anyhow::Error,
    retries: u32,
) -> Result<()> {
    let repo_str = repo
        .map(|r| format!("repo{}", r))
        .unwrap_or_else(|| "default".into());
    let target_str = format_restore_target(target);
    let title = format!(
        "🚨 [{}] PostgreSQL Restore FAILED! ({})",
        instance_name, repo_str
    );
    let body = format!(
        "Stanza: {}\nRepository: {}\nTarget: {}\nError: {:#}\nAction: Container will crash to prevent starting on partial data",
        stanza, repo_str, target_str, err
    );

    notify(urls, &title, &body, NotifyType::Failure, retries).await
}

/// Send a WAL archiving failure notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_wal_archive_failure(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    failed_count: i64,
    last_failed_time: Option<&str>,
    retries: u32,
) -> Result<()> {
    let title = format!("🚨 [{}] PostgreSQL WAL Archiving FAILED!", instance_name);
    let body = format!(
        "Stanza: {}\nFailed Archive Count: {}\nLast Failure Time: {}\nAction: Inspect PostgreSQL archive_command logs immediately to avoid disk exhaustion",
        stanza,
        failed_count,
        last_failed_time.unwrap_or("unknown")
    );

    notify(urls, &title, &body, NotifyType::Failure, retries).await
}

/// Send a stanza health check failure notification on existing data.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_check_failure(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    err: &anyhow::Error,
    retries: u32,
) -> Result<()> {
    let title = format!(
        "⚠️ [{}] pgBackRest Stanza Check FAILED on Existing Data",
        instance_name
    );
    let body = format!(
        "Stanza: {}\nError: {:#}\nStatus: Production database remains online\nAction: Verify archive_command and pgBackRest repository configuration",
        stanza, err
    );

    notify(urls, &title, &body, NotifyType::Warning, retries).await
}

fn format_restore_target(target: Option<&crate::pgbackrest::client::RestoreTarget>) -> String {
    match target {
        Some(crate::pgbackrest::client::RestoreTarget::Time(ts)) => format!("time: {}", ts),
        Some(crate::pgbackrest::client::RestoreTarget::Lsn(lsn)) => format!("lsn: {}", lsn),
        Some(crate::pgbackrest::client::RestoreTarget::Name(n)) => format!("backup: {}", n),
        Some(crate::pgbackrest::client::RestoreTarget::Immediate) => "immediate".to_string(),
        None => "latest".to_string(),
    }
}

/// Send a verification-success notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_verify_success(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    repo: Option<u8>,
    retries: u32,
) -> Result<()> {
    let repo_label = match repo {
        Some(r) => format!(" (repo{})", r),
        None => String::new(),
    };
    let title = format!(
        "✅ [{}] pgBackRest Verify Successful{}",
        instance_name, repo_label
    );
    let body = format!(
        "Stanza: {}\nRepository: {}\nStatus: Repository integrity and backup checksums verified successfully",
        stanza,
        repo.map(|r| format!("repo{}", r))
            .unwrap_or_else(|| "default".into())
    );

    notify(urls, &title, &body, NotifyType::Success, retries).await
}

/// Send a verification-failure notification.
///
/// # Errors
/// Returns an error if all notification delivery attempts fail.
pub async fn send_verify_failure(
    urls: &str,
    instance_name: &str,
    stanza: &str,
    repo: Option<u8>,
    err: &anyhow::Error,
    retries: u32,
) -> Result<()> {
    let repo_label = match repo {
        Some(r) => format!(" (repo{})", r),
        None => String::new(),
    };
    let title = format!(
        "🚨 [{}] pgBackRest Verify FAILED!{}",
        instance_name, repo_label
    );
    let body = format!(
        "Stanza: {}\nRepository: {}\nError: {:#}\nAction: Check pgBackRest repository immediately for corruption",
        stanza,
        repo.map(|r| format!("repo{}", r))
            .unwrap_or_else(|| "default".into()),
        err
    );

    notify(urls, &title, &body, NotifyType::Failure, retries).await
}

/// Dispatch a notification message to all configured target URLs using Mercurio.
async fn notify(urls: &str, title: &str, body: &str, kind: NotifyType, retries: u32) -> Result<()> {
    let targets: Vec<&str> = urls
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if targets.is_empty() {
        return Ok(());
    }

    let attempts = retries.max(1);
    let mut last_err = anyhow::anyhow!("notification delivery failed");

    for attempt in 1..=attempts {
        let mut m = AsyncMercurio::new();
        for target in &targets {
            m.add(target)
                .context("failed to register notification URL")?;
        }

        let msg = Message::new(body).title(title).kind(kind);
        let delivered = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let report = m.notify(&msg).await;
            m.close().await;
            report.is_success()
        })
        .await;
        if matches!(delivered, Ok(true)) {
            info!(
                targets = targets.len(),
                attempt, "notifications delivered successfully"
            );
            return Ok(());
        }
        warn!(
            attempt,
            timeout = delivered.is_err(),
            "notification delivery attempt failed"
        );
        last_err = anyhow::anyhow!(
            "one or more notification targets failed on attempt {}/{}",
            attempt,
            attempts
        );

        if attempt < attempts {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }

    Err(last_err)
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_empty_urls_does_nothing() {
        // Validation that splitting logic handles empty / whitespace safely
        let urls = "  , \n  ";
        let targets: Vec<&str> = urls
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        assert!(targets.is_empty());
    }

    #[test]
    fn test_multiple_urls_split() {
        let urls = "discord://123/abc, ntfy://topic \n slack://tokenA/tokenB/tokenC";
        let targets: Vec<&str> = urls
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0], "discord://123/abc");
        assert_eq!(targets[1], "ntfy://topic");
        assert_eq!(targets[2], "slack://tokenA/tokenB/tokenC");
    }
}
