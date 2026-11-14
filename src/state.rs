//! Container state machine.
//!
//! Before PostgreSQL is started, the operator inspects the filesystem and the
//! pgBackRest repository to decide exactly one of five states.  Each state
//! maps to a deterministic action — there is no ambiguity.
//!
//! # States and Actions
//!
//! | State                        | `$PGDATA` | Repo             | Action                           |
//! |------------------------------|-----------|------------------|----------------------------------|
//! | `DataPresent`                | non-empty | any              | pass-through (never touch data)  |
//! | `EmptyRepoEmpty`             | empty     | empty            | fresh `initdb`                   |
//! | `EmptyStanzaFound`           | empty     | our stanza + ≥1B | auto-restore                     |
//! | `EmptyWrongStanza`           | empty     | other stanza(s)  | HARD FAIL – prevent overwrite    |
//! | `EmptyRepoFailed`            | empty     | inaccessible     | HARD FAIL – can't verify safety  |
//!
//! The transition from detection → action is performed in `decide()`.

use std::path::Path;

use anyhow::{bail, Context, Result};
use tracing::{error, info, warn};

use crate::pgbackrest::client;
use crate::pgbackrest::schema::StanzaInfo;

/// Every observable container boot state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    /// `$PGDATA` already has content — operator never touches it.
    DataPresent,
    /// `$PGDATA` empty, pgBackRest repository is accessible but has no backups.
    EmptyRepoEmpty,
    /// `$PGDATA` empty, our stanza has ≥ 1 backup → safe to auto-restore.
    EmptyStanzaFound { backup_count: usize },
    /// `$PGDATA` empty, but the repository contains backups for a *different*
    /// stanza.  Proceeding risks overwriting an unrelated cluster.
    EmptyWrongStanza { foreign_stanzas: Vec<String> },
    /// `$PGDATA` empty, pgBackRest info call failed — repo is inaccessible,
    /// misconfigured, or encrypted with the wrong key.
    EmptyRepoFailed { reason: String },
}

impl ContainerState {
    /// True iff the state permits PostgreSQL to start.
    #[must_use]
    pub fn can_start_postgres(&self) -> bool {
        matches!(
            self,
            ContainerState::DataPresent
                | ContainerState::EmptyRepoEmpty
                | ContainerState::EmptyStanzaFound { .. }
        )
    }
}

impl std::fmt::Display for ContainerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DataPresent => write!(f, "DataPresent"),
            Self::EmptyRepoEmpty => write!(f, "EmptyRepoEmpty"),
            Self::EmptyStanzaFound { backup_count } => {
                write!(f, "EmptyStanzaFound(backups={})", backup_count)
            }
            Self::EmptyWrongStanza { foreign_stanzas } => {
                write!(f, "EmptyWrongStanza(foreign={:?})", foreign_stanzas)
            }
            Self::EmptyRepoFailed { reason } => {
                write!(f, "EmptyRepoFailed({})", reason)
            }
        }
    }
}

/// Result of container cluster state detection, including repository routing and sentinel status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionOutcome {
    /// Evaluated container state.
    pub state: ContainerState,
    /// Repository index selected for restore (e.g. `Some(1)` or `Some(2)`), if applicable.
    pub target_repo: Option<u8>,
    /// Whether an interrupted restore was detected via sentinel or missing `pg_control`.
    pub restore_interrupted: bool,
}

/// Determine the current [`ContainerState`] by inspecting the filesystem and
/// the pgBackRest repository.
///
/// Convenience wrapper around [`detect_cluster`].
///
/// # Errors
/// Returns an error on unexpected I/O errors reading `pgdata`.
pub async fn detect(pgdata: &Path, repo_path: &Path, stanza: &str) -> Result<ContainerState> {
    let outcome = detect_cluster(pgdata, repo_path, stanza, None, false).await?;
    Ok(outcome.state)
}

/// Determine the [`DetectionOutcome`] by inspecting the filesystem, sentinel,
/// and available pgBackRest repositories (Repo 1 and optional Repo 2).
///
/// # Errors
/// Returns an error on unexpected I/O errors reading `pgdata`.
pub async fn detect_cluster(
    pgdata: &Path,
    repo1_path: &Path,
    stanza: &str,
    restore_repo_override: Option<u8>,
    repo2_enabled: bool,
) -> Result<DetectionOutcome> {
    let sentinel = pgdata.join(".autopgbackrest_restore_in_progress");
    let sentinel_exists = sentinel.exists();
    let non_empty = is_non_empty(pgdata)?;

    let mut restore_interrupted = false;

    if sentinel_exists {
        warn!(
            path = %sentinel.display(),
            "interrupted restore detected via sentinel — will repair using pgbackrest restore --delta"
        );
        restore_interrupted = true;
    } else if non_empty {
        if verify_pg_control(pgdata).await {
            info!(path = %pgdata.display(), "PGDATA is healthy and non-empty — passing through");
            return Ok(DetectionOutcome {
                state: ContainerState::DataPresent,
                target_repo: None,
                restore_interrupted: false,
            });
        } else {
            warn!(
                path = %pgdata.display(),
                "PGDATA is non-empty but global/pg_control is missing or corrupt — rejecting DataPresent pass-through, will attempt delta restore"
            );
            restore_interrupted = true;
        }
    }

    info!(
        path = %pgdata.display(),
        stanza,
        interrupted = restore_interrupted,
        "querying pgBackRest repositories for backups"
    );

    let repos_to_check: Vec<u8> = match restore_repo_override {
        Some(1) => {
            if repo2_enabled {
                vec![1, 2]
            } else {
                vec![1]
            }
        }
        Some(2) => {
            if repo2_enabled {
                vec![2, 1]
            } else {
                vec![2]
            }
        }
        _ => {
            if repo2_enabled {
                vec![1, 2]
            } else {
                vec![1]
            }
        }
    };

    let mut repo_errors: Vec<(u8, String)> = Vec::new();
    let mut all_foreign: Vec<String> = Vec::new();
    let mut any_repo_queried = false;

    for &repo in &repos_to_check {
        info!(repo, "querying repository for stanzas");
        let query_res = query_repo_stanzas(repo, repo1_path, stanza).await;
        match query_res {
            Ok(stanzas) => {
                any_repo_queried = true;
                let our_stanza = stanzas.iter().find(|s| s.name == stanza);
                let foreign_with_backups: Vec<String> = stanzas
                    .iter()
                    .filter(|s| s.name != stanza && s.has_backups())
                    .map(|s| s.name.clone())
                    .collect();

                for f in foreign_with_backups {
                    if !all_foreign.contains(&f) {
                        all_foreign.push(f);
                    }
                }

                if let Some(s) = our_stanza {
                    if s.has_backups() {
                        let backup_count = s.backup.len();
                        info!(
                            stanza,
                            repo,
                            backup_count,
                            "found backups for stanza in repository — selected for restore"
                        );
                        return Ok(DetectionOutcome {
                            state: ContainerState::EmptyStanzaFound { backup_count },
                            target_repo: Some(repo),
                            restore_interrupted,
                        });
                    }
                }
            }
            Err(e) => {
                let err_msg = format!("{:#}", e);
                warn!(repo, error = %err_msg, "failed to query repository");
                repo_errors.push((repo, err_msg));
            }
        }
    }

    // If foreign stanzas with backups exist and none for our stanza:
    if !all_foreign.is_empty() {
        error!(
            ?all_foreign,
            "repository contains backups for foreign stanzas but none for '{}' — refusing to init a fresh cluster to prevent data loss",
            stanza
        );
        return Ok(DetectionOutcome {
            state: ContainerState::EmptyWrongStanza {
                foreign_stanzas: all_foreign,
            },
            target_repo: None,
            restore_interrupted,
        });
    }

    // If restore was interrupted or PGDATA was incomplete, but no backups exist:
    if restore_interrupted {
        error!(
            stanza,
            "PGDATA is incomplete/interrupted, but no backups exist in repositories to repair from"
        );
        return Ok(DetectionOutcome {
            state: ContainerState::EmptyRepoFailed {
                reason: "PGDATA is incomplete/interrupted, but no backups exist in repositories to repair from".into(),
            },
            target_repo: None,
            restore_interrupted: true,
        });
    }

    // If any checked repository failed and we found no backups to restore from:
    // SAFETY FAIL-SAFE: If any configured repo failed with an error,
    // we cannot be certain the repository is truly empty. Refuse to init a fresh cluster!
    if !repo_errors.is_empty() {
        let err_summary = repo_errors
            .iter()
            .map(|(r, e)| format!("repo{}: {}", r, e))
            .collect::<Vec<_>>()
            .join("; ");
        error!(
            errors = %err_summary,
            "one or more repository queries failed and no valid backups found in any repository — aborting to prevent data loss"
        );
        return Ok(DetectionOutcome {
            state: ContainerState::EmptyRepoFailed {
                reason: err_summary,
            },
            target_repo: None,
            restore_interrupted,
        });
    }

    // If no repository was successfully queried:
    if !any_repo_queried {
        let reason = "all configured repositories inaccessible".into();
        return Ok(DetectionOutcome {
            state: ContainerState::EmptyRepoFailed { reason },
            target_repo: None,
            restore_interrupted: false,
        });
    }

    // Repository is accessible and empty:
    info!(
        stanza,
        "repositories checked and contain no backups — initializing fresh cluster"
    );
    Ok(DetectionOutcome {
        state: ContainerState::EmptyRepoEmpty,
        target_repo: None,
        restore_interrupted: false,
    })
}

/// Helper to query stanzas for a specific repository, with disk inspection fallback for posix repo 1.
async fn query_repo_stanzas(repo: u8, repo1_path: &Path, stanza: &str) -> Result<Vec<StanzaInfo>> {
    if repo == 1 && repo1_path.exists() && !repo1_path.is_dir() {
        bail!(
            "repository 1 path '{}' is a file, not a directory",
            repo1_path.display()
        );
    }

    let repo_path_override = if repo == 1 { Some(repo1_path) } else { None };
    let mut stanzas = client::info_repo_with_path(None, Some(repo), repo_path_override)
        .await
        .with_context(|| format!("pgbackrest info failed for repo {}", repo))?;

    // Verify stanza and repository status integrity — reject error status codes (e.g. code 99 corrupt/PathOpenError)
    for s in &stanzas {
        if !s.status.is_clean_empty() {
            bail!(
                "repository {} stanza '{}' status error: {} (code {})",
                repo,
                s.name,
                s.status.message,
                s.status.code
            );
        }
        for r in &s.repo {
            if let Some(ref st) = r.status {
                if !st.is_clean_empty() {
                    bail!(
                        "repository {} status error: {} (code {})",
                        r.key,
                        st.message,
                        st.code
                    );
                }
            }
        }
    }

    if repo == 1 {
        let backup_dir = repo1_path.join("backup");
        if let Ok(entries) = std::fs::read_dir(&backup_dir) {
            for entry in entries.flatten() {
                if let Ok(file_type) = entry.file_type() {
                    if file_type.is_dir() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name != stanza
                            && entry.path().join("backup.info").exists()
                            && !stanzas.iter().any(|s| s.name == name)
                        {
                            stanzas.push(StanzaInfo {
                                name,
                                status: crate::pgbackrest::schema::StanzaStatus {
                                    code: 0,
                                    message: "ok".into(),
                                },
                                backup: vec![crate::pgbackrest::schema::BackupInfo {
                                    label: "synthetic-disk-backup".into(),
                                    backup_type: crate::pgbackrest::schema::BackupType::Full,
                                    timestamp: crate::pgbackrest::schema::BackupTimestamp {
                                        start: 0,
                                        stop: 0,
                                    },
                                    info: crate::pgbackrest::schema::BackupInfoSize {
                                        repository: crate::pgbackrest::schema::RepoSize {
                                            size: None,
                                            size_delta: None,
                                        },
                                        size: None,
                                        size_delta: None,
                                    },
                                    prior: None,
                                    reference: None,
                                }],
                                db: vec![],
                                repo: vec![],
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(stanzas)
}

/// Validate the presence and integrity of `global/pg_control` in `$PGDATA`.
///
/// Returns `true` if `global/pg_control` exists, has valid minimum size,
/// and passes `pg_controldata` verification if the tool is present.
pub async fn verify_pg_control(pgdata: &Path) -> bool {
    let pg_control = pgdata.join("global").join("pg_control");
    if !pg_control.is_file() {
        warn!(path = %pg_control.display(), "global/pg_control is missing");
        return false;
    }

    match std::fs::metadata(&pg_control) {
        Ok(meta) => {
            if meta.len() < 512 {
                warn!(
                    size = meta.len(),
                    "global/pg_control is too small / truncated"
                );
                return false;
            }
        }
        Err(e) => {
            warn!(error = %e, "failed to read metadata of global/pg_control");
            return false;
        }
    }

    // If pg_controldata is available on the system, run it to verify internal control data checksum/structure.
    // Note: pg_controldata can exit with status 0 even when it reports CRC mismatch or corruption warnings!
    // We must inspect stderr and stdout to ensure the control data is truly valid.
    // We explicitly set LC_ALL=C so output string parsing is locale-independent.
    match tokio::process::Command::new("pg_controldata")
        .arg(pgdata)
        .env("LC_ALL", "C")
        .output()
        .await
    {
        Ok(out) => {
            if !out.status.success() {
                warn!(
                    exit_code = ?out.status.code(),
                    "pg_controldata execution failed for global/pg_control"
                );
                return false;
            }

            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);

            if stderr.contains("warning:")
                || stderr.contains("error:")
                || stderr.contains("corrupt")
                || stderr.contains("checksum does not match")
                || stdout.contains("corrupt")
                || stdout.contains("checksum does not match")
            {
                warn!(
                    %stderr,
                    "pg_controldata detected corruption in global/pg_control"
                );
                return false;
            }

            if !stdout.contains("Database cluster state:") {
                warn!("pg_controldata output missing cluster state");
                return false;
            }

            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // pg_controldata is not in PATH; basic file checks passed
            true
        }
        Err(e) => {
            warn!(error = %e, "error executing pg_controldata");
            false
        }
    }
}

/// Decide what to do given the detected state and return an error (which
/// terminates the operator) for the two hard-fail states.
///
/// For actionable states, this function just logs and returns.  Callers
/// perform the actual work (restore, init) after calling this.
///
/// # Errors
/// Returns an error on safety-violating conditions (`EmptyWrongStanza`, `EmptyRepoFailed`)
/// to trigger immediate crash looping and prevent data loss.
pub fn decide(state: &ContainerState) -> Result<()> {
    match state {
        ContainerState::DataPresent => {
            info!("Action: PASS-THROUGH (PGDATA non-empty, no intervention needed)");
        }
        ContainerState::EmptyRepoEmpty => {
            info!("Action: FRESH-INIT (empty PGDATA + empty repo)");
        }
        ContainerState::EmptyStanzaFound { backup_count } => {
            info!(
                backup_count,
                "Action: RESTORE (empty PGDATA, {} backup(s) found)", backup_count
            );
        }
        ContainerState::EmptyWrongStanza { foreign_stanzas } => {
            bail!(
                "SAFETY ABORT: PGDATA is empty but the pgBackRest repository contains \
                 backups for stanza(s) {:?} and none for the configured stanza. \
                 Starting PostgreSQL would create a fresh cluster and overwrite the \
                 backup store. Fix your configuration or restore manually.",
                foreign_stanzas
            );
        }
        ContainerState::EmptyRepoFailed { reason } => {
            bail!(
                "SAFETY ABORT: PGDATA is empty but the pgBackRest repository is \
                 inaccessible ({}). Cannot verify that no backups exist. \
                 Refusing to start to prevent data loss. \
                 Fix repository connectivity/credentials and retry.",
                reason
            );
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Returns `true` if `dir` exists and contains at least one non-system, non-dot entry.
///
/// Filesystem mount artifacts such as `lost+found` (common on ext4/xfs mounts)
/// and dotfiles (`.DS_Store`, `.snapshot`, etc.) are ignored so that newly mounted
/// persistent volumes are correctly recognized as empty clusters.
fn is_non_empty(dir: &Path) -> Result<bool> {
    if !dir.exists() {
        return Ok(false);
    }
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read directory {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read entry in {}", dir.display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "lost+found" || name_str.starts_with('.') {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_non_empty_dir() {
        let tmp = TempDir::new().unwrap();
        // Write a file into the temp dir.
        std::fs::write(tmp.path().join("PG_VERSION"), "16").unwrap();
        assert!(is_non_empty(tmp.path()).unwrap());
    }

    #[test]
    fn test_dir_with_lost_and_found_and_dotfiles_is_considered_empty() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("lost+found")).unwrap();
        std::fs::write(tmp.path().join(".DS_Store"), "").unwrap();
        assert!(!is_non_empty(tmp.path()).unwrap());

        // When a real cluster file is written, it is recognized as non-empty.
        std::fs::write(tmp.path().join("PG_VERSION"), "16").unwrap();
        assert!(is_non_empty(tmp.path()).unwrap());
    }

    #[test]
    fn test_empty_dir() {
        let tmp = TempDir::new().unwrap();
        assert!(!is_non_empty(tmp.path()).unwrap());
    }

    #[test]
    fn test_non_existent_dir() {
        let dir = std::path::Path::new("/tmp/__does_not_exist_autopgbackrest_test__");
        assert!(!is_non_empty(dir).unwrap());
    }

    #[test]
    fn test_state_can_start_postgres() {
        assert!(ContainerState::DataPresent.can_start_postgres());
        assert!(ContainerState::EmptyRepoEmpty.can_start_postgres());
        assert!(ContainerState::EmptyStanzaFound { backup_count: 3 }.can_start_postgres());
        assert!(!ContainerState::EmptyWrongStanza {
            foreign_stanzas: vec!["other".into()]
        }
        .can_start_postgres());
        assert!(!ContainerState::EmptyRepoFailed {
            reason: "timeout".into()
        }
        .can_start_postgres());
    }

    #[test]
    fn test_decide_aborts_on_wrong_stanza() {
        let state = ContainerState::EmptyWrongStanza {
            foreign_stanzas: vec!["staging".into()],
        };
        assert!(decide(&state).is_err());
        let err = decide(&state).unwrap_err();
        assert!(err.to_string().contains("SAFETY ABORT"));
        assert!(err.to_string().contains("staging"));
    }

    #[test]
    fn test_decide_aborts_on_repo_failed() {
        let state = ContainerState::EmptyRepoFailed {
            reason: "connection refused".into(),
        };
        assert!(decide(&state).is_err());
        let err = decide(&state).unwrap_err();
        assert!(err.to_string().contains("SAFETY ABORT"));
        assert!(err.to_string().contains("connection refused"));
    }

    #[test]
    fn test_decide_ok_for_pass_through() {
        assert!(decide(&ContainerState::DataPresent).is_ok());
    }

    #[test]
    fn test_decide_ok_for_fresh_init() {
        assert!(decide(&ContainerState::EmptyRepoEmpty).is_ok());
    }

    #[test]
    fn test_decide_ok_for_restore() {
        assert!(decide(&ContainerState::EmptyStanzaFound { backup_count: 1 }).is_ok());
    }

    #[test]
    fn test_state_display() {
        assert_eq!(
            ContainerState::EmptyStanzaFound { backup_count: 5 }.to_string(),
            "EmptyStanzaFound(backups=5)"
        );
        assert_eq!(ContainerState::DataPresent.to_string(), "DataPresent");
        assert_eq!(ContainerState::EmptyRepoEmpty.to_string(), "EmptyRepoEmpty");
        assert!(ContainerState::EmptyRepoFailed {
            reason: "oops".into()
        }
        .to_string()
        .contains("oops"));
    }

    #[tokio::test]
    async fn test_verify_pg_control() {
        let tmp = TempDir::new().unwrap();
        // Missing global/pg_control
        assert!(!verify_pg_control(tmp.path()).await);

        // Truncated global/pg_control
        let global_dir = tmp.path().join("global");
        std::fs::create_dir(&global_dir).unwrap();
        let pg_control = global_dir.join("pg_control");
        std::fs::write(&pg_control, b"short").unwrap();
        assert!(!verify_pg_control(tmp.path()).await);

        // Corrupt global/pg_control (8192 bytes of zeroes with invalid CRC)
        let fake_control = vec![0u8; 8192];
        std::fs::write(&pg_control, &fake_control).unwrap();
        let has_controldata = std::process::Command::new("pg_controldata")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        if has_controldata {
            assert!(
                !verify_pg_control(tmp.path()).await,
                "corrupt zeroes must be rejected by pg_controldata"
            );
        }
    }

    #[tokio::test]
    async fn test_sentinel_rejects_data_present() {
        let pgdata_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();

        // Write a valid file to pgdata so it is non-empty
        std::fs::write(pgdata_tmp.path().join("PG_VERSION"), "16").unwrap();
        // Write the sentinel
        std::fs::write(
            pgdata_tmp
                .path()
                .join(".autopgbackrest_restore_in_progress"),
            "in progress",
        )
        .unwrap();

        // When detect_cluster runs, sentinel causes restore_interrupted = true
        // And if repo is inaccessible / empty, it will NOT pass through to DataPresent!
        let outcome = detect_cluster(
            pgdata_tmp.path(),
            repo_tmp.path(),
            "production",
            None,
            false,
        )
        .await
        .unwrap();

        assert_ne!(outcome.state, ContainerState::DataPresent);
        assert!(outcome.restore_interrupted);
    }
}
