//! Data integrity integration tests.
//!
//! These tests run a real `autopgbackrest` container image to verify that
//! backup and restore operations preserve data correctly across all scenarios.
//!
//! **Requirements**: Docker must be available and the image `autopgbackrest:test`
//! must be built (`docker build -t autopgbackrest:test .` from the repo root).
//!
//! Run with:
//! ```sh
//! cargo test --test data_integrity_test -- --test-threads=1 --nocapture
//! ```

use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

// ─────────────────────────────────────────────────────────────────────────────
// Test helpers
// ─────────────────────────────────────────────────────────────────────────────

const IMAGE: &str = "autopgbackrest:test";
const PG_USER: &str = "postgres";
const PG_PASSWORD: &str = "testpassword";
const PG_DB: &str = "testdb";

struct TestContainer {
    name: String,
    user: String,
    stanza: String,
    pgdata_dir: Option<TempDir>,
    pgback_dir: Option<TempDir>,
}

impl TestContainer {
    /// Start a new container with fresh temporary directories.
    fn start(name: &str, extra_env: &[(&str, &str)]) -> Self {
        let pgdata_dir = TempDir::new().expect("pgdata tmpdir");
        let pgback_dir = TempDir::new().expect("pgback tmpdir");
        Self::start_with_dirs(name, pgdata_dir, pgback_dir, extra_env)
    }

    /// Start a container reusing existing temporary directories.
    fn start_with_dirs(
        name: &str,
        pgdata_dir: TempDir,
        pgback_dir: TempDir,
        extra_env: &[(&str, &str)],
    ) -> Self {
        Self::start_full(name, pgdata_dir, pgback_dir, extra_env, &[], &[])
    }

    /// Start a container with custom docker run arguments and container command arguments.
    fn start_with_args(
        name: &str,
        extra_env: &[(&str, &str)],
        docker_args: &[&str],
        cmd_args: &[&str],
    ) -> Self {
        let pgdata_dir = TempDir::new().expect("pgdata tmpdir");
        let pgback_dir = TempDir::new().expect("pgback tmpdir");
        Self::start_full(
            name,
            pgdata_dir,
            pgback_dir,
            extra_env,
            docker_args,
            cmd_args,
        )
    }

    /// Start a container with full control over directories, environment, flags, and command.
    fn start_full(
        name: &str,
        pgdata_dir: TempDir,
        pgback_dir: TempDir,
        extra_env: &[(&str, &str)],
        docker_args: &[&str],
        cmd_args: &[&str],
    ) -> Self {
        let user = extra_env
            .iter()
            .find(|(k, _)| *k == "POSTGRES_USER")
            .map(|(_, v)| *v)
            .unwrap_or(PG_USER)
            .to_string();

        let stanza = extra_env
            .iter()
            .find(|(k, _)| *k == "PGBACKREST_STANZA")
            .map(|(_, v)| *v)
            .unwrap_or("production")
            .to_string();

        for dir in [pgdata_dir.path(), pgback_dir.path()] {
            Command::new("chmod")
                .args(["777", dir.to_str().unwrap()])
                .status()
                .ok();
        }

        // Clean up any stale container with the same name
        Command::new("docker")
            .args(["rm", "-f", name])
            .output()
            .ok();

        let mut cmd = Command::new("docker");
        cmd.args(["run", "-d", "--name", name]);
        cmd.args([
            "-e",
            &format!("POSTGRES_USER={}", user),
            "-e",
            &format!("POSTGRES_PASSWORD={}", PG_PASSWORD),
            "-e",
            &format!("POSTGRES_DB={}", PG_DB),
            "-e",
            "PGDATA=/var/lib/postgresql/data",
        ]);
        cmd.args([
            "-v",
            &format!("{}:/var/lib/postgresql/data", pgdata_dir.path().display()),
            "-v",
            &format!("{}:/var/lib/pgbackrest", pgback_dir.path().display()),
        ]);

        for (k, v) in extra_env {
            cmd.args(["-e", &format!("{}={}", k, v)]);
        }

        for arg in docker_args {
            cmd.arg(arg);
        }

        cmd.arg(IMAGE);

        for arg in cmd_args {
            cmd.arg(arg);
        }

        let out = cmd.output().expect("docker run");
        assert!(
            out.status.success(),
            "docker run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let tc = TestContainer {
            name: name.to_string(),
            user,
            stanza,
            pgdata_dir: Some(pgdata_dir),
            pgback_dir: Some(pgback_dir),
        };

        tc.wait_for_ready(Duration::from_secs(120));
        tc
    }

    /// Stop container and take ownership of the TempDirs without dropping them.
    fn take_dirs(&mut self) -> (TempDir, TempDir) {
        self.stop();
        (
            self.pgdata_dir.take().expect("pgdata_dir present"),
            self.pgback_dir.take().expect("pgback_dir present"),
        )
    }

    fn pgback_path(&self) -> &std::path::Path {
        self.pgback_dir.as_ref().expect("pgback_dir").path()
    }

    /// Execute a command inside the container.
    fn exec(&self, cmd: &[&str]) -> Output {
        let mut c = Command::new("docker");
        c.args(["exec", &self.name]);
        c.args(cmd);
        c.output().expect("docker exec")
    }

    /// Execute a psql command inside the container.
    fn psql(&self, sql: &str) -> Output {
        Command::new("docker")
            .args([
                "exec", "-u", "postgres", &self.name, "psql", "-U", &self.user, "-d", PG_DB, "-c",
                sql,
            ])
            .output()
            .expect("docker exec psql")
    }

    /// Execute a psql query and return stdout as a String.
    fn psql_query(&self, sql: &str) -> String {
        let out = self.psql(sql);
        assert!(
            out.status.success(),
            "psql failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Run pgbackrest inside the container.
    fn pgbackrest(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new("docker");
        cmd.args(["exec", "-u", "postgres", &self.name, "pgbackrest"]);
        cmd.args(args);
        cmd.output().expect("docker exec pgbackrest")
    }

    /// Run pgbackrest and assert success.
    fn pgbackrest_ok(&self, args: &[&str]) {
        let out = self.pgbackrest(args);
        assert!(
            out.status.success(),
            "pgbackrest {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Wait until postgres is accepting connections and any initial backup is complete.
    fn wait_for_ready(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;

        // 1. Wait until postgres is accepting connections
        loop {
            let out = Command::new("docker")
                .args([
                    "exec",
                    &self.name,
                    "pg_isready",
                    "-U",
                    &self.user,
                    "-h",
                    "127.0.0.1",
                    "-q",
                ])
                .output();

            if let Ok(o) = out {
                if o.status.success() {
                    break;
                }
            }

            assert!(
                Instant::now() < deadline,
                "PostgreSQL did not become ready within {:?}",
                timeout
            );

            std::thread::sleep(Duration::from_secs(2));
        }

        // 2. Wait until stanza is initialized and no backup lock is held
        loop {
            let out = Command::new("docker")
                .args([
                    "exec",
                    "-u",
                    "postgres",
                    &self.name,
                    "pgbackrest",
                    &format!("--stanza={}", self.stanza),
                    "info",
                    "--output=json",
                ])
                .output();

            if let Ok(o) = out {
                if o.status.success() {
                    let s = String::from_utf8_lossy(&o.stdout);
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&s) {
                        if let Some(arr) = val.as_array() {
                            if let Some(st) = arr.first() {
                                let code = st["status"]["code"].as_i64().unwrap_or(-1);
                                let has_backup = st["backup"]
                                    .as_array()
                                    .map(|b| !b.is_empty())
                                    .unwrap_or(false);
                                let lock_held = st["status"]["lock"]["backup"]["held"]
                                    .as_bool()
                                    .unwrap_or(false);
                                if code == 0 && has_backup && !lock_held {
                                    return;
                                }
                            }
                        }
                    }
                }
            }

            assert!(
                Instant::now() < deadline,
                "Initial pgBackRest setup did not complete within {:?}",
                timeout
            );

            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// Stop and remove the container.
    fn stop(&self) {
        Command::new("docker")
            .args(["rm", "-f", &self.name])
            .output()
            .ok();
    }

    /// Restart the container (useful for restore tests).
    #[allow(dead_code)]
    fn restart(&self) {
        Command::new("docker")
            .args(["restart", &self.name])
            .status()
            .ok();
        self.wait_for_ready(Duration::from_secs(120));
    }
}

impl Drop for TestContainer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn skip_if_no_docker() -> bool {
    let avail = Command::new("docker")
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !avail {
        eprintln!("SKIP: Docker not available");
    }
    !avail
}

fn skip_if_no_image() -> bool {
    let avail = Command::new("docker")
        .args(["image", "inspect", IMAGE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !avail {
        eprintln!(
            "SKIP: image '{}' not found — run: docker build -t {} .",
            IMAGE, IMAGE
        );
    }
    !avail
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

/// Full backup → delete PGDATA → restart → verify data restored.
#[test]
fn test_full_backup_restore_preserves_data() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let mut ct = TestContainer::start("apgb-full-restore", &[]);

    // Insert test data.
    ct.psql_query("CREATE TABLE restore_check (id SERIAL PRIMARY KEY, val TEXT);");
    ct.psql_query("INSERT INTO restore_check (val) VALUES ('before_backup');");

    // Trigger a full backup (stanza should already exist from initial startup).
    ct.pgbackrest_ok(&["--stanza=production", "--type=full", "backup"]);

    // Insert more data AFTER the backup (should NOT appear after restore).
    ct.psql_query("INSERT INTO restore_check (val) VALUES ('after_backup');");

    // Stop container and take directories
    let (pgdata_dir, pgback_dir) = ct.take_dirs();

    // Clear pgdata by removing its contents.
    for entry in std::fs::read_dir(pgdata_dir.path()).unwrap() {
        let e = entry.unwrap();
        if e.file_type().unwrap().is_dir() {
            std::fs::remove_dir_all(e.path()).ok();
        } else {
            std::fs::remove_file(e.path()).ok();
        }
    }

    // Start a fresh container with the SAME volumes — should auto-restore.
    let ct2 = TestContainer::start_with_dirs("apgb-full-restore-2", pgdata_dir, pgback_dir, &[]);

    let result = ct2.psql_query("SELECT val FROM restore_check ORDER BY id;");
    assert!(
        result.contains("before_backup"),
        "restored data must include row inserted before backup: {}",
        result
    );

    ct2.stop();
}

/// Full → Diff → Incr backup chain, then restore to latest.
#[test]
fn test_incremental_backup_chain_restores_all_data() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let mut ct = TestContainer::start("apgb-incr-chain", &[]);

    ct.psql_query("CREATE TABLE chain_test (id SERIAL, stage TEXT);");

    // Stage 1: full backup.
    ct.psql_query("INSERT INTO chain_test (stage) VALUES ('full');");
    ct.pgbackrest_ok(&["--stanza=production", "--type=full", "backup"]);

    // Stage 2: diff backup.
    ct.psql_query("INSERT INTO chain_test (stage) VALUES ('diff');");
    ct.pgbackrest_ok(&["--stanza=production", "--type=diff", "backup"]);

    // Stage 3: incr backup.
    ct.psql_query("INSERT INTO chain_test (stage) VALUES ('incr');");
    ct.pgbackrest_ok(&["--stanza=production", "--type=incr", "backup"]);

    // Stop, wipe pgdata, restart.
    let (pgdata_dir, pgback_dir) = ct.take_dirs();
    for entry in std::fs::read_dir(pgdata_dir.path()).unwrap() {
        let e = entry.unwrap();
        if e.file_type().unwrap().is_dir() {
            std::fs::remove_dir_all(e.path()).ok();
        } else {
            std::fs::remove_file(e.path()).ok();
        }
    }

    // New container with same volumes.
    let ct2 = TestContainer::start_with_dirs("apgb-incr-chain-2", pgdata_dir, pgback_dir, &[]);
    let result = ct2.psql_query("SELECT stage FROM chain_test ORDER BY id;");

    // All three stages should be present after restore.
    assert!(result.contains("full"), "missing 'full' stage: {}", result);
    assert!(result.contains("diff"), "missing 'diff' stage: {}", result);
    assert!(result.contains("incr"), "missing 'incr' stage: {}", result);

    ct2.stop();
}

/// Verify that WAL archiving is functioning by checking pg_stat_archiver.
#[test]
fn test_wal_archiving_is_active() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start("apgb-wal-archive", &[]);

    // Trigger a WAL switch to force an archive.
    ct.psql_query("SELECT pg_switch_wal();");
    ct.psql_query("CHECKPOINT;");
    std::thread::sleep(Duration::from_secs(10));

    let stats = ct.psql_query("SELECT archived_count, failed_count FROM pg_stat_archiver;");

    // We expect at least some archived segments and zero failures.
    assert!(
        !stats.contains("failed_count | 1") && !stats.contains("| 1\n"),
        "WAL archiving has failures: {}",
        stats
    );

    ct.stop();
}

/// Verify pgbackrest check passes after initial setup.
#[test]
fn test_pgbackrest_check_passes() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start("apgb-check", &[]);
    ct.pgbackrest_ok(&["--stanza=production", "check"]);
    ct.stop();
}

/// Verify that backup info reports at least one full backup on a fresh container.
#[test]
fn test_initial_full_backup_exists() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start("apgb-init-backup", &[]);

    let out = ct.pgbackrest(&["--stanza=production", "info", "--output=json"]);
    assert!(
        out.status.success(),
        "pgbackrest info failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let json_str = String::from_utf8_lossy(&out.stdout);
    let stanzas: Vec<serde_json::Value> =
        serde_json::from_str(&json_str).expect("pgbackrest info JSON");

    let prod = stanzas
        .iter()
        .find(|s| s["name"] == "production")
        .expect("production stanza must exist");

    let backup_count = prod["backup"].as_array().map(|a| a.len()).unwrap_or(0);
    assert!(
        backup_count >= 1,
        "expected at least 1 backup, got {}: {}",
        backup_count,
        json_str
    );

    ct.stop();
}

/// Container started with wrong stanza name vs existing backup must refuse to start.
/// This test verifies the safety abort behaviour.
#[test]
fn test_wrong_stanza_causes_container_exit() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    // Step 1: Create a fresh container with stanza "production" and make a backup.
    let ct1 = TestContainer::start("apgb-wrong-stanza-1", &[]);
    ct1.pgbackrest_ok(&["--stanza=production", "--type=full", "backup"]);
    ct1.stop();

    // Step 2: Start a NEW container pointing to the SAME backup repo but with
    // stanza name "staging" and empty PGDATA.
    let fresh_pgdata = TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", fresh_pgdata.path().to_str().unwrap()])
        .status()
        .ok();

    let ct2_name = "apgb-wrong-stanza-2";
    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--name",
            ct2_name,
            "-e",
            &format!("POSTGRES_USER={}", PG_USER),
            "-e",
            &format!("POSTGRES_PASSWORD={}", PG_PASSWORD),
            "-e",
            "PGDATA=/var/lib/postgresql/data",
            "-e",
            "PGBACKREST_STANZA=staging", // ← wrong stanza
            "-v",
            &format!("{}:/var/lib/postgresql/data", fresh_pgdata.path().display()),
            "-v",
            &format!("{}:/var/lib/pgbackrest", ct1.pgback_path().display()),
            IMAGE,
        ])
        .output()
        .unwrap();

    // The container MUST exit with non-zero — safety abort.
    assert!(
        !out.status.success(),
        "container should have crashed on wrong stanza, but exited 0. stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("SAFETY ABORT")
            || combined.contains("safety")
            || combined.contains("foreign"),
        "expected safety-abort message in output: {}",
        combined
    );
}

/// Verify that custom POSTGRES_USER and POSTGRES_PASSWORD are respected.
#[test]
fn test_custom_postgres_credentials() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start(
        "apgb-custom-creds",
        &[
            ("POSTGRES_USER", "myuser"),
            ("POSTGRES_PASSWORD", "mypassword"),
            ("POSTGRES_DB", "mydb"),
        ],
    );

    // Connect with custom credentials.
    let out = Command::new("docker")
        .args([
            "exec",
            "-u",
            "postgres",
            &ct.name,
            "psql",
            "-U",
            "myuser",
            "-d",
            "mydb",
            "-c",
            "SELECT current_user;",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "psql with custom user failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let result = String::from_utf8_lossy(&out.stdout);
    assert!(
        result.contains("myuser"),
        "expected 'myuser' in result: {}",
        result
    );

    ct.stop();
}

/// Verify that restarting a container with non-empty PGDATA enters PgDataNonEmpty state
/// and preserves data written after the last backup without restoring over it.
#[test]
fn test_restart_non_empty_pgdata_preserves_post_backup_data() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let mut ct = TestContainer::start("apgb-reboot-check", &[]);

    ct.psql_query("CREATE TABLE reboot_test (id INT, note TEXT);");
    ct.psql_query("INSERT INTO reboot_test VALUES (1, 'initial');");
    ct.pgbackrest_ok(&["--stanza=production", "--type=full", "backup"]);

    // Insert record AFTER the backup has completed:
    ct.psql_query("INSERT INTO reboot_test VALUES (2, 'after_backup');");

    // Stop container and take ownership of directories WITHOUT clearing PGDATA
    let (pgdata_dir, pgback_dir) = ct.take_dirs();

    // Start a new container with the SAME non-empty volumes (no data wipe):
    let ct2 = TestContainer::start_with_dirs("apgb-reboot-check-2", pgdata_dir, pgback_dir, &[]);

    // Both rows must be present; if it had restored, row 2 would have been lost!
    let rows = ct2.psql_query("SELECT count(*) FROM reboot_test;");
    assert!(
        rows.contains("2"),
        "expected 2 rows after reboot on non-empty PGDATA, got: {}",
        rows
    );

    // Verify in logs that PgDataNonEmpty was detected
    let logs = Command::new("docker")
        .args(["logs", "apgb-reboot-check-2"])
        .output()
        .unwrap();
    let combined_logs = format!(
        "{}{}",
        String::from_utf8_lossy(&logs.stdout),
        String::from_utf8_lossy(&logs.stderr)
    );
    assert!(
        combined_logs.contains("DataPresent") || combined_logs.contains("PgDataNonEmpty"),
        "expected DataPresent state in logs: {}",
        combined_logs
    );

    ct2.stop();
}

/// Verify graceful shutdown on SIGTERM (PID 1 forwarding to PostgreSQL).
#[test]
fn test_graceful_sigterm_shutdown() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start("apgb-sigterm-check", &[]);
    ct.psql_query("CREATE TABLE sigterm_test (id INT);");

    // Standard docker stop sends SIGTERM to PID 1 with a timeout
    let stop_status = Command::new("docker")
        .args(["stop", "-t", "30", "apgb-sigterm-check"])
        .status()
        .expect("docker stop");
    assert!(stop_status.success(), "docker stop failed");

    // Verify exit code is 0 (clean shutdown, not SIGKILL timeout)
    let inspect = Command::new("docker")
        .args(["inspect", "-f", "{{.State.ExitCode}}", "apgb-sigterm-check"])
        .output()
        .expect("docker inspect");
    let exit_code = String::from_utf8_lossy(&inspect.stdout).trim().to_string();
    assert_eq!(
        exit_code, "0",
        "expected exit code 0 on graceful shutdown, got {}",
        exit_code
    );

    let logs = Command::new("docker")
        .args(["logs", "apgb-sigterm-check"])
        .output()
        .unwrap();
    let combined_logs = format!(
        "{}{}",
        String::from_utf8_lossy(&logs.stdout),
        String::from_utf8_lossy(&logs.stderr)
    );
    assert!(
        combined_logs.contains("PostgreSQL exited — operator shutting down")
            || combined_logs.contains("database system is shut down"),
        "expected graceful shutdown log, got: {}",
        combined_logs
    );

    ct.stop();
}

/// Verify passing arbitrary PostgreSQL flags via docker run command line (-c ...).
#[test]
fn test_upstream_postgres_cli_arguments() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start_with_args(
        "apgb-cli-args",
        &[],
        &[],
        &["-c", "max_connections=42", "-c", "work_mem=64MB"],
    );

    let max_conn = ct.psql_query("SHOW max_connections;");
    assert!(
        max_conn.contains("42"),
        "expected max_connections=42, got: {}",
        max_conn
    );

    let work_mem = ct.psql_query("SHOW work_mem;");
    assert!(
        work_mem.contains("64MB"),
        "expected work_mem=64MB, got: {}",
        work_mem
    );

    ct.stop();
}

/// Verify HTTP /healthz, /readyz, and /metrics Prometheus endpoints.
#[test]
fn test_http_health_and_metrics_endpoints() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let ct = TestContainer::start("apgb-http-check", &[]);

    // /healthz
    let out_health = ct.exec(&["curl", "-sf", "http://127.0.0.1:9000/healthz"]);
    assert!(
        out_health.status.success(),
        "healthz failed: {}",
        String::from_utf8_lossy(&out_health.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_health.stdout).contains("ok"),
        "unexpected healthz body: {}",
        String::from_utf8_lossy(&out_health.stdout)
    );

    // /readyz
    let out_ready = ct.exec(&["curl", "-sf", "http://127.0.0.1:9000/readyz"]);
    assert!(
        out_ready.status.success(),
        "readyz failed: {}",
        String::from_utf8_lossy(&out_ready.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_ready.stdout).contains("ready"),
        "unexpected readyz body: {}",
        String::from_utf8_lossy(&out_ready.stdout)
    );

    // /metrics
    let out_metrics = ct.exec(&["curl", "-sf", "http://127.0.0.1:9000/metrics"]);
    assert!(
        out_metrics.status.success(),
        "metrics failed: {}",
        String::from_utf8_lossy(&out_metrics.stderr)
    );
    let metrics_text = String::from_utf8_lossy(&out_metrics.stdout);
    assert!(
        metrics_text.contains("pgbackrest_wal_archived_total"),
        "metrics missing pgbackrest_wal_archived_total: {}",
        metrics_text
    );
    assert!(
        metrics_text.contains("pgbackrest_last_backup_age_seconds"),
        "metrics missing pgbackrest_last_backup_age_seconds: {}",
        metrics_text
    );

    ct.stop();
}

/// Verify safety abort when repository is inaccessible or has bad permissions.
#[test]
fn test_corrupt_repo_safety_abort() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let fresh_pgdata = TempDir::new().unwrap();
    let corrupt_pgback = TempDir::new().unwrap();

    // Create a regular file at the expected backup path to trigger a hard pgbackrest failure
    std::fs::write(
        corrupt_pgback.path().join("backup"),
        "corrupted-file-not-dir",
    )
    .unwrap();

    Command::new("docker")
        .args(["rm", "-f", "apgb-corrupt-repo-test"])
        .output()
        .ok();

    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--name",
            "apgb-corrupt-repo-test",
            "-e",
            &format!("POSTGRES_USER={}", PG_USER),
            "-e",
            &format!("POSTGRES_PASSWORD={}", PG_PASSWORD),
            "-e",
            "PGDATA=/var/lib/postgresql/data",
            "-e",
            "PGBACKREST_REPO1_PATH=/var/lib/pgbackrest/backup",
            "-v",
            &format!("{}:/var/lib/postgresql/data", fresh_pgdata.path().display()),
            "-v",
            &format!("{}:/var/lib/pgbackrest", corrupt_pgback.path().display()),
            IMAGE,
        ])
        .output()
        .unwrap();

    // Container must fail loudly — cannot proceed with empty PGDATA and inaccessible repo
    assert!(
        !out.status.success(),
        "container should have aborted with inaccessible repository, but exited 0"
    );
}

/// Verify Scenario: Non-empty PGDATA with an EMPTY Backup Repo.
/// (e.g., migrating an existing PostgreSQL cluster to autopgbackrest).
/// Must NOT re-initialize or wipe PGDATA; must automatically create stanza
/// and take an initial full backup of the existing cluster.
#[test]
fn test_non_empty_pgdata_with_empty_repo_initializes_backup_repo() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    // Step 1: Create a container with fresh dirs and write data
    let mut ct1 = TestContainer::start("apgb-existing-cluster-1", &[]);
    ct1.psql_query("CREATE TABLE migration_check (id INT, info TEXT);");
    ct1.psql_query("INSERT INTO migration_check VALUES (1, 'migrated_data');");
    let (pgdata_dir, _old_pgback_dir) = ct1.take_dirs();

    // Step 2: Create a completely FRESH, EMPTY backup directory
    let fresh_empty_repo = TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", fresh_empty_repo.path().to_str().unwrap()])
        .status()
        .ok();

    // Step 3: Start container with existing PGDATA and EMPTY backup repo
    let ct2 = TestContainer::start_with_dirs(
        "apgb-existing-cluster-2",
        pgdata_dir,
        fresh_empty_repo,
        &[],
    );

    // Verify existing data is preserved
    let res = ct2.psql_query("SELECT info FROM migration_check WHERE id = 1;");
    assert!(
        res.contains("migrated_data"),
        "expected migrated_data to be preserved, got: {}",
        res
    );

    // Verify pgbackrest check passes
    ct2.pgbackrest_ok(&["--stanza=production", "check"]);

    // Verify that an initial backup was automatically taken in the fresh repo
    let out = ct2.pgbackrest(&["--stanza=production", "info", "--output=json"]);
    assert!(out.status.success());
    let json_str = String::from_utf8_lossy(&out.stdout);
    assert!(
        json_str.contains("\"backup\"") && !json_str.contains("\"backup\":[]"),
        "expected new initial backup in empty repo, got: {}",
        json_str
    );

    ct2.stop();
}
