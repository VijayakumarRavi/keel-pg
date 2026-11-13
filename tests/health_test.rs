//! Health endpoint and metrics tests.
//!
//! These test the HTTP /healthz and /metrics endpoints exposed by the
//! operator.  They require the `autopgbackrest:test` Docker image.
//!
//! Run with:
//! ```sh
//! cargo test --test health_test -- --test-threads=1 --nocapture
//! ```

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const IMAGE: &str = "autopgbackrest:test";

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
        eprintln!("SKIP: image '{}' not found", IMAGE);
    }
    !avail
}

/// Start a container and return the name + a free host port for the HTTP server.
fn start_container(name: &str, pgdata: &str, pgback: &str, host_port: u16) -> String {
    let pgdata_path = format!("{}:/var/lib/postgresql/data", pgdata);
    let pgback_path = format!("{}:/var/lib/pgbackrest", pgback);
    let port_map = format!("{}:9000", host_port);

    Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            name,
            "-e",
            "POSTGRES_USER=postgres",
            "-e",
            "POSTGRES_PASSWORD=testpass",
            "-e",
            "PGDATA=/var/lib/postgresql/data",
            "-v",
            &pgdata_path,
            "-v",
            &pgback_path,
            "-p",
            &port_map,
            IMAGE,
        ])
        .output()
        .expect("docker run");

    name.to_string()
}

fn stop_container(name: &str) {
    Command::new("docker")
        .args(["rm", "-f", name])
        .output()
        .ok();
}

/// Get the URL for the container's HTTP server.
/// Uses the container's network IP (works inside Docker containers/CI) or falls back to localhost:port.
fn get_target_url(name: &str, port: u16, path: &str) -> String {
    if cfg!(target_os = "macos") {
        return format!("http://127.0.0.1:{}{}", port, path);
    }

    let ip = Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
            name,
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    if !ip.is_empty() {
        format!("http://{}:9000{}", ip, path)
    } else {
        format!("http://127.0.0.1:{}{}", port, path)
    }
}

/// Wait until `GET /healthz` returns 200.
fn wait_for_healthz(name: &str, port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let url = get_target_url(name, port, "/healthz");
    loop {
        let out = Command::new("curl")
            .args(["-sf", "-o", "/dev/null", "-w", "%{http_code}", &url])
            .output();

        if let Ok(out) = out {
            let code = String::from_utf8_lossy(&out.stdout);
            if code.trim() == "200" {
                return true;
            }
        }

        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// GET a URL from localhost/container and return the status code + body.
fn curl_get(name: &str, port: u16, path: &str) -> (u16, String) {
    let url = get_target_url(name, port, path);
    let out = Command::new("curl")
        .args(["-s", "-o", "-", "-w", "\n%{http_code}", &url])
        .output();

    let out = match out {
        Ok(o) => o,
        Err(_) => return (0, String::new()),
    };

    let combined = String::from_utf8_lossy(&out.stdout).into_owned();
    let lines: Vec<&str> = combined.lines().collect();
    let code = lines
        .last()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = lines[..lines.len().saturating_sub(1)].join("\n");
    (code, body)
}

#[test]
fn test_healthz_returns_200_when_postgres_up() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let pgdata = tempfile::TempDir::new().unwrap();
    let pgback = tempfile::TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", pgdata.path().to_str().unwrap()])
        .status()
        .ok();
    Command::new("chmod")
        .args(["777", pgback.path().to_str().unwrap()])
        .status()
        .ok();

    let name = "apgb-health-200";
    let port = 19000u16;

    start_container(
        name,
        pgdata.path().to_str().unwrap(),
        pgback.path().to_str().unwrap(),
        port,
    );

    // Wait for healthy.
    assert!(
        wait_for_healthz(name, port, Duration::from_secs(120)),
        "/healthz should return 200 once PostgreSQL is ready"
    );

    let (code, body) = curl_get(name, port, "/healthz");
    assert_eq!(
        code, 200,
        "expected 200 from /healthz, got {}: {}",
        code, body
    );

    stop_container(name);
}

#[test]
fn test_metrics_endpoint_returns_200() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let pgdata = tempfile::TempDir::new().unwrap();
    let pgback = tempfile::TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", pgdata.path().to_str().unwrap()])
        .status()
        .ok();
    Command::new("chmod")
        .args(["777", pgback.path().to_str().unwrap()])
        .status()
        .ok();

    let name = "apgb-metrics-200";
    let port = 19001u16;

    start_container(
        name,
        pgdata.path().to_str().unwrap(),
        pgback.path().to_str().unwrap(),
        port,
    );

    // Wait for health first.
    wait_for_healthz(name, port, Duration::from_secs(120));

    let (code, body) = curl_get(name, port, "/metrics");
    assert_eq!(code, 200, "expected 200 from /metrics: {}", body);
    // Basic Prometheus format check.
    assert!(
        body.contains("# HELP") || body.contains("# TYPE") || body.is_empty(),
        "metrics body should be prometheus format: {}",
        body
    );

    stop_container(name);
}

#[test]
fn test_metrics_contains_pgbackrest_backup_age_after_backup() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let pgdata = tempfile::TempDir::new().unwrap();
    let pgback = tempfile::TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", pgdata.path().to_str().unwrap()])
        .status()
        .ok();
    Command::new("chmod")
        .args(["777", pgback.path().to_str().unwrap()])
        .status()
        .ok();

    let name = "apgb-metrics-backup";
    let port = 19002u16;

    start_container(
        name,
        pgdata.path().to_str().unwrap(),
        pgback.path().to_str().unwrap(),
        port,
    );

    wait_for_healthz(name, port, Duration::from_secs(120));

    // Trigger a backup.
    Command::new("docker")
        .args([
            "exec",
            name,
            "pgbackrest",
            "--stanza=production",
            "--type=full",
            "backup",
        ])
        .output()
        .ok();

    // Wait a moment for metrics to update.
    std::thread::sleep(Duration::from_secs(5));

    let (code, body) = curl_get(name, port, "/metrics");
    assert_eq!(code, 200);
    assert!(
        body.contains("pgbackrest_last_backup_age_seconds"),
        "metrics should include pgbackrest_last_backup_age_seconds after a backup: {}",
        body
    );

    stop_container(name);
}

#[test]
fn test_readyz_returns_200_after_preflight() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let pgdata = tempfile::TempDir::new().unwrap();
    let pgback = tempfile::TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", pgdata.path().to_str().unwrap()])
        .status()
        .ok();
    Command::new("chmod")
        .args(["777", pgback.path().to_str().unwrap()])
        .status()
        .ok();

    let name = "apgb-readyz";
    let port = 19003u16;

    start_container(
        name,
        pgdata.path().to_str().unwrap(),
        pgback.path().to_str().unwrap(),
        port,
    );

    // /readyz should become 200 once preflight and initial setup are done.
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut readyz_ok = false;
    while Instant::now() < deadline {
        let (code, _) = curl_get(name, port, "/readyz");
        if code == 200 {
            readyz_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }

    assert!(
        readyz_ok,
        "/readyz should return 200 after preflight completes"
    );

    stop_container(name);
}

#[test]
fn test_readyz_and_healthz_no_false_positives_during_init() {
    if skip_if_no_docker() || skip_if_no_image() {
        return;
    }

    let pgdata = tempfile::TempDir::new().unwrap();
    let pgback = tempfile::TempDir::new().unwrap();
    Command::new("chmod")
        .args(["777", pgdata.path().to_str().unwrap()])
        .status()
        .ok();
    Command::new("chmod")
        .args(["777", pgback.path().to_str().unwrap()])
        .status()
        .ok();

    let name = "apgb-false-positive-check";
    let port = 19004u16;

    start_container(
        name,
        pgdata.path().to_str().unwrap(),
        pgback.path().to_str().unwrap(),
        port,
    );

    // Immediately poll /healthz and /readyz during startup:
    // Neither should return 200 before setup is done.
    // If the server is up early, it must return 503 while initializing.
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut saw_200_ready = false;

    while Instant::now() < deadline {
        let (h_code, h_body) = curl_get(name, port, "/healthz");
        let (r_code, r_body) = curl_get(name, port, "/readyz");

        if h_code == 200 && r_code == 200 {
            assert_eq!(h_body.trim(), "ok", "/healthz should report ok when ready");
            assert_eq!(r_body.trim(), "ready", "/readyz should report ready");
            saw_200_ready = true;
            break;
        }

        // If readyz returns 200 while healthz is not ready, that's a false positive!
        if r_code == 200 {
            assert_eq!(
                h_code, 200,
                "readyz reported 200 before healthz was ready: h={h_code} r={r_code}"
            );
        }

        std::thread::sleep(Duration::from_millis(500));
    }

    assert!(
        saw_200_ready,
        "container should eventually become healthy and ready"
    );

    // Now verify that if the container is stopped, probes do not return 200:
    Command::new("docker")
        .args(["stop", "-t", "2", name])
        .output()
        .ok();

    let (post_h_code, _) = curl_get(name, port, "/healthz");
    let (post_r_code, _) = curl_get(name, port, "/readyz");
    assert_ne!(
        post_h_code, 200,
        "healthz must not return 200 after container stop"
    );
    assert_ne!(
        post_r_code, 200,
        "readyz must not return 200 after container stop"
    );

    stop_container(name);
}
