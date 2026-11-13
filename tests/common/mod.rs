//! Helpers shared by all integration tests.
//!
//! Integration tests use a real pgBackRest binary and a real PostgreSQL
//! instance launched via `testcontainers`.  The environment must have
//! Docker available.

#![allow(dead_code)]

use std::time::Duration;

/// Standard wait timeout for integration-level operations.
pub const OP_TIMEOUT: Duration = Duration::from_secs(120);

/// Returns true when Docker is available in the test environment.
/// Tests that require Docker skip themselves if this returns false.
pub fn docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Macro to skip a test when Docker is unavailable.
#[macro_export]
macro_rules! require_docker {
    () => {
        if !$crate::common::docker_available() {
            eprintln!("SKIP: Docker not available");
            return;
        }
    };
}

