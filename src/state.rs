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

/// Determine the current [`ContainerState`] by inspecting the filesystem and
/// the pgBackRest repository.
///
/// # Errors
/// Only returns `Err` for unexpected I/O errors reading `pgdata`.  The
/// "dangerous" states (`WrongStanza`, `RepoFailed`) are returned as `Ok`
/// variants so the caller can emit a structured log and exit with an
/// appropriate code.
pub async fn detect(pgdata: &Path, repo_path: &Path, stanza: &str) -> Result<ContainerState> {
    // 1. Is $PGDATA non-empty?
    if is_non_empty(pgdata)? {
        info!(path = %pgdata.display(), "PGDATA is non-empty — passing through");
        return Ok(ContainerState::DataPresent);
    }

    info!(path = %pgdata.display(), stanza, "PGDATA is empty — querying pgBackRest repository");

    // 2. Query the entire repository (all stanzas).
    let all_stanzas: Vec<StanzaInfo> = match client::info(None).await {
        Ok(s) => s,
        Err(e) => {
            let reason = format!("{:#}", e);
            warn!(%reason, "pgbackrest info failed — repository inaccessible or misconfigured");
            return Ok(ContainerState::EmptyRepoFailed { reason });
        }
    };

    // 3. Find our stanza.
    let our_stanza = all_stanzas.iter().find(|s| s.name == stanza);

    // 4. Find foreign stanzas that have backups (excluding empty/broken ones).
    let mut foreign_with_backups: Vec<String> = all_stanzas
        .iter()
        .filter(|s| s.name != stanza && s.has_backups())
        .map(|s| s.name.clone())
        .collect();

    // In a posix repository, check disk for any foreign stanza directories containing backup.info
    // that may not have been listed in pgbackrest.conf.
    let backup_dir = repo_path.join("backup");
    if let Ok(entries) = std::fs::read_dir(&backup_dir) {
        for entry in entries.flatten() {
            if let Ok(file_type) = entry.file_type() {
                if file_type.is_dir() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name != stanza
                        && entry.path().join("backup.info").exists()
                        && !foreign_with_backups.contains(&name)
                    {
                        foreign_with_backups.push(name);
                    }
                }
            }
        }
    }

    match our_stanza {
        Some(s) if s.has_backups() => {
            let backup_count = s.backup.len();
            info!(
                stanza,
                backup_count, "found backups for our stanza — will restore"
            );
            Ok(ContainerState::EmptyStanzaFound { backup_count })
        }
        _ => {
            // Our stanza has no backups (or doesn't exist yet).
            if !foreign_with_backups.is_empty() {
                // Other stanzas have backups — refuse to continue.
                error!(
                    ?foreign_with_backups,
                    "repository contains backups for foreign stanzas but none for '{}' — refusing to init a fresh cluster to prevent data loss",
                    stanza
                );
                return Ok(ContainerState::EmptyWrongStanza {
                    foreign_stanzas: foreign_with_backups,
                });
            }
            info!(
                stanza,
                "repository is empty — will initialize a fresh cluster"
            );
            Ok(ContainerState::EmptyRepoEmpty)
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
}
