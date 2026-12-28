//! Async wrapper around the `pgbackrest` CLI.
//!
//! All interactions with pgBackRest go through this module.  We never link
//! against pgBackRest as a library — we always invoke it as a subprocess so
//! that the operator binary can be compiled once for all PostgreSQL versions.

use anyhow::{bail, Context, Result};
use std::os::unix::process::CommandExt;
use std::time::Duration;
use tokio::process::Command;
use tracing::{debug, error, info, instrument};

use super::schema::{BackupType, StanzaInfo};

/// Outcome of a backup run.
#[derive(Debug, Clone)]
pub struct BackupResult {
    pub stanza: String,
    pub repo: Option<u8>,
    pub backup_type: BackupType,
    pub duration: Duration,
    pub database_size: Option<i64>,
    pub repo_size: Option<i64>,
    /// Combined stdout + stderr captured from pgbackrest.
    pub output: String,
}

/// Point-in-time restore target.
#[derive(Debug, Clone)]
pub enum RestoreTarget {
    /// Restore to a specific timestamp (RFC 3339 / ISO 8601).
    Time(String),
    /// Restore to a specific LSN.
    Lsn(String),
    /// Restore to a named backup label.
    Name(String),
    /// Restore to the immediate end of the backup (no WAL replay).
    Immediate,
}

// ─────────────────────────────────────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────────────────────────────────────

/// Query `pgbackrest info --output=json` and return the parsed stanza list.
///
/// Returns `Ok(vec![])` when the repository is empty / no stanzas have been
/// created yet.
///
/// # Errors
/// Returns an error if the pgBackRest subprocess exits non-zero or emits invalid JSON.
#[instrument(fields(stanza))]
pub async fn info(stanza: Option<&str>) -> Result<Vec<StanzaInfo>> {
    info_repo(stanza, None).await
}

/// Query `pgbackrest info --output=json` for a specific repository.
///
/// # Errors
/// Returns an error if the pgBackRest subprocess exits non-zero or emits invalid JSON.
#[instrument(fields(stanza, ?repo))]
pub async fn info_repo(stanza: Option<&str>, repo: Option<u8>) -> Result<Vec<StanzaInfo>> {
    info_repo_with_path(stanza, repo, None).await
}

/// Query `pgbackrest info --output=json` for a specific repository with optional path override.
///
/// # Errors
/// Returns an error if the pgBackRest subprocess exits non-zero or emits invalid JSON.
#[instrument(fields(stanza, ?repo, ?repo_path))]
pub async fn info_repo_with_path(
    stanza: Option<&str>,
    repo: Option<u8>,
    repo_path: Option<&std::path::Path>,
) -> Result<Vec<StanzaInfo>> {
    let mut args: Vec<String> = vec!["info".into(), "--output=json".into()];
    if let Some(s) = stanza {
        args.push(format!("--stanza={}", s));
    }
    if let Some(r) = repo {
        args.push(format!("--repo={}", r));
    }
    if let Some(p) = repo_path {
        let repo_idx = repo.unwrap_or(1);
        args.push(format!("--repo{}-path={}", repo_idx, p.display()));
    }

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = run_pgbackrest(&str_args).await?;
    if !out.success {
        bail!(
            "pgbackrest info failed (exit code non-zero): stdout='{}', stderr='{}'",
            out.stdout.trim(),
            out.stderr.trim()
        );
    }
    if out.stdout.trim().is_empty() || out.stdout.trim() == "[]" {
        return Ok(vec![]);
    }

    let stanzas: Vec<StanzaInfo> = serde_json::from_str(&out.stdout)
        .with_context(|| format!("failed to parse pgbackrest info JSON: {}", out.stdout))?;
    Ok(stanzas)
}

/// Create a stanza (`pgbackrest stanza-create`).
///
/// # Errors
/// Returns an error if `pgbackrest stanza-create` fails.
#[instrument(fields(stanza))]
pub async fn stanza_create(stanza: &str) -> Result<()> {
    let stanza_flag = format!("--stanza={}", stanza);
    let out = run_pgbackrest(&[&stanza_flag, "stanza-create"]).await?;
    if !out.success {
        bail!(
            "pgbackrest stanza-create failed for stanza '{}': {}",
            stanza,
            out.error_message()
        );
    }
    Ok(())
}

/// Run a backup of the given type.
///
/// # Errors
/// Returns an error if the backup command exits with a non-zero exit code.
#[instrument(fields(stanza, backup_type = %backup_type))]
pub async fn backup(stanza: &str, backup_type: BackupType) -> Result<BackupResult> {
    backup_repo(stanza, backup_type, None).await
}

/// Run a backup of the given type against a specific repository.
///
/// # Errors
/// Returns an error if the backup command exits with a non-zero exit code.
#[instrument(fields(stanza, backup_type = %backup_type, ?repo))]
pub async fn backup_repo(
    stanza: &str,
    backup_type: BackupType,
    repo: Option<u8>,
) -> Result<BackupResult> {
    let start = std::time::Instant::now();
    let stanza_flag = format!("--stanza={}", stanza);
    let type_flag = format!("--type={}", backup_type);
    let mut args: Vec<String> = vec![stanza_flag, type_flag];
    if let Some(r) = repo {
        args.push(format!("--repo={}", r));
    }
    args.push("backup".into());

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = run_pgbackrest(&str_args).await?;

    if !out.success {
        let repo_str = repo.map(|r| format!(" repo={}", r)).unwrap_or_default();
        bail!(
            "pgbackrest backup ({}{}) failed for stanza '{}': {}",
            backup_type,
            repo_str,
            stanza,
            out.error_message()
        );
    }

    let (database_size, repo_size) = match info_repo(Some(stanza), repo).await {
        Ok(stanzas) => {
            let sizes = stanzas
                .iter()
                .find(|s| s.name == stanza)
                .and_then(|s| s.latest_backup())
                .map(|b| (b.info.size, b.info.repository.size));
            match sizes {
                Some((db, r)) => (db, r),
                None => (None, None),
            }
        }
        Err(_) => (None, None),
    };

    Ok(BackupResult {
        stanza: stanza.to_string(),
        repo,
        backup_type,
        duration: start.elapsed(),
        database_size,
        repo_size,
        output: format!("{}\n{}", out.stdout, out.stderr),
    })
}

/// Restore from the most recent backup (or a specific target).
///
/// Uses `--delta` by default so pgBackRest can diff against any partially
/// written `$PGDATA` files rather than blindly overwriting.
///
/// # Errors
/// Returns an error if the pgBackRest restore command fails.
#[instrument(fields(stanza, ?repo, delta, ?target))]
pub async fn restore(
    stanza: &str,
    repo: Option<u8>,
    delta: bool,
    target: Option<RestoreTarget>,
) -> Result<()> {
    let stanza_flag = format!("--stanza={}", stanza);
    let mut args: Vec<String> = vec![stanza_flag, "restore".into()];

    if let Some(r) = repo {
        args.push(format!("--repo={}", r));
    }

    if delta {
        args.push("--delta".into());
    }

    if let Some(t) = target {
        match t {
            RestoreTarget::Time(ts) => {
                args.push(format!("--target={}", ts));
                args.push("--type=time".into());
            }
            RestoreTarget::Lsn(lsn) => {
                args.push(format!("--target={}", lsn));
                args.push("--type=lsn".into());
            }
            RestoreTarget::Name(label) => {
                args.push(format!("--target={}", label));
                args.push("--type=name".into());
            }
            RestoreTarget::Immediate => {
                args.push("--type=immediate".into());
            }
        }
        args.push("--target-action=promote".into());
    }

    // Log level for restore so it's visible in container logs.
    args.push("--log-level-console=info".into());

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = run_pgbackrest(&str_args).await?;

    if !out.success {
        let repo_str = repo.map(|r| format!(" repo={}", r)).unwrap_or_default();
        bail!(
            "pgbackrest restore{} failed for stanza '{}': {}",
            repo_str,
            stanza,
            out.error_message()
        );
    }

    Ok(())
}

/// Run `pgbackrest check` to verify WAL archiving is working.
///
/// # Errors
/// Returns an error if WAL archiving verification fails.
#[instrument(fields(stanza))]
pub async fn check(stanza: &str) -> Result<()> {
    let stanza_flag = format!("--stanza={}", stanza);
    let out = run_pgbackrest(&[&stanza_flag, "check"]).await?;
    if !out.success {
        bail!(
            "pgbackrest check failed for stanza '{}': {}",
            stanza,
            out.error_message()
        );
    }
    Ok(())
}

/// Run `pgbackrest verify` to validate backup set integrity.
///
/// # Errors
/// Returns an error if backup checksums or repository files fail verification.
#[instrument(fields(stanza))]
pub async fn verify(stanza: &str) -> Result<()> {
    verify_repo(stanza, None).await
}

/// Run `pgbackrest verify` for a specific repository.
///
/// # Errors
/// Returns an error if backup checksums or repository files fail verification.
#[instrument(fields(stanza, ?repo))]
pub async fn verify_repo(stanza: &str, repo: Option<u8>) -> Result<()> {
    let stanza_flag = format!("--stanza={}", stanza);
    let mut args: Vec<String> = vec![stanza_flag];
    if let Some(r) = repo {
        args.push(format!("--repo={}", r));
    }
    args.push("verify".into());

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = run_pgbackrest(&str_args).await?;
    if !out.success {
        let repo_str = repo.map(|r| format!(" repo={}", r)).unwrap_or_default();
        bail!(
            "pgbackrest verify{} failed for stanza '{}': {}",
            repo_str,
            stanza,
            out.error_message()
        );
    }
    info!(stanza, ?repo, "pgbackrest verify completed successfully");
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Internal helpers
// ─────────────────────────────────────────────────────────────────────────────

struct PgBackRestOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

impl PgBackRestOutput {
    fn error_message(&self) -> String {
        let err = self.stderr.trim();
        let out = self.stdout.trim();
        if !err.is_empty() && !out.is_empty() {
            format!("{}: {}", err, out)
        } else if !err.is_empty() {
            err.to_string()
        } else if !out.is_empty() {
            out.to_string()
        } else {
            "unknown pgbackrest error (no output)".to_string()
        }
    }
}

async fn run_bounded(mut cmd: Command, limit: Duration) -> Result<(bool, String, String)> {
    use nix::{
        sys::signal::{killpg, Signal},
        unistd::Pid,
    };
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    cmd.as_std_mut().process_group(0);
    let mut child = cmd
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = Pid::from_raw(child.id().context("missing child PID")? as i32);
    let mut out = child.stdout.take().context("missing stdout")?;
    let mut err = child.stderr.take().context("missing stderr")?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let capture = async {
        tokio::try_join!(
            child.wait(),
            out.read_to_end(&mut stdout),
            err.read_to_end(&mut stderr)
        )
    };
    let status = match tokio::time::timeout(limit, capture).await {
        Ok(result) => result?.0,
        Err(_) => {
            // Workers share the command's process group. Tini collects orphaned workers.
            let _ = killpg(pid, Signal::SIGKILL);
            child.wait().await?;
            bail!("operation timed out after {limit:?}");
        }
    };
    Ok((
        status.success(),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    ))
}

/// Execute `pgbackrest` with the given arguments as the current user.
///
/// pgBackRest is expected to be on `$PATH` (installed via apt in the Docker
/// image).  stdout and stderr are captured separately.
async fn run_pgbackrest(args: &[&str]) -> Result<PgBackRestOutput> {
    debug!(?args, "executing pgbackrest");

    let is_root = nix::unistd::Uid::current().is_root();
    let mut cmd = if is_root {
        let mut c = Command::new("setpriv");
        c.args([
            "--reuid=postgres",
            "--regid=postgres",
            "--init-groups",
            "--",
            "pgbackrest",
        ]);
        c
    } else {
        Command::new("pgbackrest")
    };

    crate::config::configure_child(&mut cmd);
    cmd.env_remove("PGBACKREST_STANZA").args(args);
    let action = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .context("missing pgBackRest command")?;
    let variable = format!(
        "KEEL_{}_TIMEOUT_SECS",
        action.replace('-', "_").to_ascii_uppercase()
    );
    let (key, default) = crate::config::COMMAND_TIMEOUTS
        .iter()
        .find(|(key, _)| *key == variable)
        .context("unsupported pgBackRest operation")?;
    let limit = Duration::from_secs(crate::config::positive(key, *default)?);
    let (success, stdout, stderr) = run_bounded(cmd, limit)
        .await
        .with_context(|| format!("pgbackrest {action}"))?;

    if !success {
        error!(
            args = ?args,
            stdout = %stdout,
            stderr = %stderr,
            "pgbackrest exited with non-zero status"
        );
    } else {
        debug!(%stdout, %stderr, "pgbackrest succeeded");
    }

    Ok(PgBackRestOutput {
        success,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_stops_worker_with_open_pipes() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & wait"]);
        let error = run_bounded(cmd, Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timed out"));
    }

    // Unit tests for the client helpers that don't require a running pgBackRest.
    // Integration tests that actually invoke the binary live in tests/.

    #[test]
    fn test_backup_type_display_round_trip() {
        assert_eq!(BackupType::Full.to_string(), "full");
        assert_eq!(BackupType::Diff.to_string(), "diff");
        assert_eq!(BackupType::Incr.to_string(), "incr");
    }
}
