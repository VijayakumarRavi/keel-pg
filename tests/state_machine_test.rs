//! Unit tests for the container state machine (no Docker required).
//!
//! These tests exercise the pure-logic paths of `state.rs`:
//! - `is_non_empty` filesystem checks
//! - `decide()` safety rules
//! - `ContainerState` display and predicate methods

use keel_pg::state::{decide, ContainerState};

// ─────────────────────────────────────────────────────────────────────────────
// ContainerState predicate tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_pg_data_non_empty_can_start() {
    assert!(ContainerState::DataPresent.can_start_postgres());
}

#[test]
fn test_empty_repo_can_start() {
    assert!(ContainerState::EmptyRepoEmpty.can_start_postgres());
}

#[test]
fn test_stanza_found_can_start() {
    assert!(ContainerState::EmptyStanzaFound { backup_count: 1 }.can_start_postgres());
}

#[test]
fn test_wrong_stanza_cannot_start() {
    let state = ContainerState::EmptyWrongStanza {
        foreign_stanzas: vec!["other".into()],
    };
    assert!(!state.can_start_postgres());
}

#[test]
fn test_repo_failed_cannot_start() {
    let state = ContainerState::EmptyRepoFailed {
        reason: "ECONNREFUSED".into(),
    };
    assert!(!state.can_start_postgres());
}

// ─────────────────────────────────────────────────────────────────────────────
// decide() safety rules
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_decide_pass_through_ok() {
    assert!(decide(&ContainerState::DataPresent).is_ok());
}

#[test]
fn test_decide_fresh_init_ok() {
    assert!(decide(&ContainerState::EmptyRepoEmpty).is_ok());
}

#[test]
fn test_decide_restore_ok() {
    assert!(decide(&ContainerState::EmptyStanzaFound { backup_count: 3 }).is_ok());
}

#[test]
fn test_decide_wrong_stanza_is_safety_abort() {
    let state = ContainerState::EmptyWrongStanza {
        foreign_stanzas: vec!["staging".into(), "dev".into()],
    };
    let err = decide(&state).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("SAFETY ABORT"),
        "expected 'SAFETY ABORT' in: {}",
        msg
    );
    assert!(msg.contains("staging"), "expected stanza name in: {}", msg);
}

#[test]
fn test_decide_repo_failed_is_safety_abort() {
    let state = ContainerState::EmptyRepoFailed {
        reason: "permission denied".into(),
    };
    let err = decide(&state).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("SAFETY ABORT"),
        "expected 'SAFETY ABORT' in: {}",
        msg
    );
    assert!(
        msg.contains("permission denied"),
        "expected reason in: {}",
        msg
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Display format
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_display_non_empty() {
    assert_eq!(ContainerState::DataPresent.to_string(), "DataPresent");
}

#[test]
fn test_display_stanza_found_includes_count() {
    let s = ContainerState::EmptyStanzaFound { backup_count: 7 }.to_string();
    assert!(s.contains("7"), "expected count in: {}", s);
}

#[test]
fn test_display_repo_failed_includes_reason() {
    let s = ContainerState::EmptyRepoFailed {
        reason: "ssl error".into(),
    }
    .to_string();
    assert!(s.contains("ssl error"), "expected reason in: {}", s);
}

// ─────────────────────────────────────────────────────────────────────────────
// Cluster detection & safety sentinels
// ─────────────────────────────────────────────────────────────────────────────

fn setup_valid_pgdata(dir: &std::path::Path) {
    let initdb = std::process::Command::new("initdb")
        .args(["-D", dir.to_str().unwrap(), "--no-sync"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    if let Ok(s) = initdb {
        if s.success() {
            return;
        }
    }

    // Fallback if initdb is not installed
    std::fs::write(dir.join("PG_VERSION"), "16").unwrap();
    std::fs::create_dir_all(dir.join("global")).unwrap();
    let dummy_control = vec![0u8; 8192];
    std::fs::write(dir.join("global/pg_control"), &dummy_control).unwrap();
}

#[tokio::test]
async fn test_detect_cluster_healthy_pgdata() {
    let pgdata = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    setup_valid_pgdata(pgdata.path());

    let outcome =
        keel_pg::state::detect_cluster(pgdata.path(), repo.path(), "production", None, false)
            .await
            .unwrap();

    assert_eq!(outcome.state, ContainerState::DataPresent);
    assert!(!outcome.restore_interrupted);
    assert_eq!(outcome.target_repo, None);
}

#[tokio::test]
async fn test_detect_cluster_corrupt_pg_control_rejects_data_present() {
    let pgdata = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    // PG_VERSION exists, but pg_control is filled with zeroes (CRC error)
    std::fs::write(pgdata.path().join("PG_VERSION"), "16").unwrap();
    std::fs::create_dir_all(pgdata.path().join("global")).unwrap();
    let zeroed_control = vec![0u8; 8192];
    std::fs::write(pgdata.path().join("global/pg_control"), &zeroed_control).unwrap();

    let has_controldata = std::process::Command::new("pg_controldata")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !has_controldata {
        return;
    }
    let error =
        keel_pg::state::detect_cluster(pgdata.path(), repo.path(), "production", None, false)
            .await
            .unwrap_err();
    assert!(error.to_string().contains("SAFETY ABORT"));
}

#[tokio::test]
async fn test_detect_cluster_truncated_pg_control_rejects_data_present() {
    let pgdata = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    // PG_VERSION exists, but pg_control is truncated (< 512 bytes)
    std::fs::write(pgdata.path().join("PG_VERSION"), "16").unwrap();
    std::fs::create_dir_all(pgdata.path().join("global")).unwrap();
    std::fs::write(pgdata.path().join("global/pg_control"), b"short").unwrap();

    let error =
        keel_pg::state::detect_cluster(pgdata.path(), repo.path(), "production", None, false)
            .await
            .unwrap_err();
    assert!(error.to_string().contains("SAFETY ABORT"));
}

#[tokio::test]
async fn test_detect_cluster_sentinel_rejects_data_present_even_with_valid_files() {
    let pgdata = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    setup_valid_pgdata(pgdata.path());
    std::fs::write(
        pgdata.path().join(keel_pg::state::RESTORE_SENTINEL_NAME),
        "restore in progress",
    )
    .unwrap();

    let outcome =
        keel_pg::state::detect_cluster(pgdata.path(), repo.path(), "production", None, false)
            .await
            .unwrap();

    assert_ne!(outcome.state, ContainerState::DataPresent);
    assert!(outcome.restore_interrupted);
}

#[tokio::test]
async fn test_detect_cluster_repo1_failed_with_empty_repo2_aborts_safely() {
    let pgdata = tempfile::tempdir().unwrap();
    let corrupt_repo1 = tempfile::tempdir().unwrap();

    // Create a regular file where the backup directory is expected, so pgbackrest info fails
    std::fs::write(corrupt_repo1.path().join("backup"), "corrupt-file-not-dir").unwrap();

    let outcome = keel_pg::state::detect_cluster(
        pgdata.path(),
        corrupt_repo1.path(),
        "production",
        None,
        true, // repo2 enabled
    )
    .await
    .unwrap();

    // Must NOT be EmptyRepoEmpty! If Repo 1 failed and Repo 2 has no backups, must safety-abort!
    assert!(
        matches!(outcome.state, ContainerState::EmptyRepoFailed { .. }),
        "expected EmptyRepoFailed, got: {:?}",
        outcome.state
    );
}

#[tokio::test]
async fn test_detect_cluster_fallback_ordering_when_repo_override_set() {
    let pgdata = tempfile::tempdir().unwrap();
    let repo1 = tempfile::tempdir().unwrap();

    // Repo 1 is empty, repo_override is 1 with repo2 enabled.
    // It queries Repo 1 first, then falls back to check Repo 2.
    // When Repo 2 query fails (e.g. key 2 not configured or unreachable S3),
    // the safety fail-safe ensures it aborts rather than overwriting history with initdb.
    let outcome = keel_pg::state::detect_cluster(
        pgdata.path(),
        repo1.path(),
        "production",
        Some(1), // prefer 1
        true,    // repo2 enabled
    )
    .await
    .unwrap();

    assert!(matches!(
        outcome.state,
        ContainerState::EmptyRepoFailed { .. }
    ));
}

#[tokio::test]
async fn interrupted_restore_requires_an_available_backup() {
    let data = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("backup.manifest"), "partial").unwrap();
    let outcome =
        keel_pg::state::detect_cluster(data.path(), repo.path(), "production", None, false)
            .await
            .unwrap();
    assert!(outcome.restore_interrupted);
    assert!(!outcome.state.can_start_postgres());
}
