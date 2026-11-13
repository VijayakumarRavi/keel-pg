//! Unit tests for the container state machine (no Docker required).
//!
//! These tests exercise the pure-logic paths of `state.rs`:
//! - `is_non_empty` filesystem checks
//! - `decide()` safety rules
//! - `ContainerState` display and predicate methods

use autopgbackrest::state::{decide, ContainerState};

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
