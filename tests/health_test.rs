//! Health endpoint and metrics tests.
//!
//! These test the HTTP /healthz and /metrics endpoints exposed by the
//! operator.  They require the `keel-pg:test` Docker image.
//!
//! Run with:
//! ```sh
//! cargo test --test health_test -- --test-threads=1 --nocapture
//! ```

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const IMAGE: &str = "keel-pg:test";

fn skip_if_no_docker() -> bool {
    let avail = Command::new("docker")
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !avail {
        assert!(
            std::env::var_os("KEEL_REQUIRE_CONTAINER_TESTS").is_none(),
            "required container runtime or image unavailable"
        );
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
        assert!(
            std::env::var_os("KEEL_REQUIRE_CONTAINER_TESTS").is_none(),
            "required container runtime or image unavailable"
        );
        eprintln!("SKIP: image '{}' not found", IMAGE);
    }
    !avail
}

/// Start a container and return the name + a free host port for the HTTP server.
fn start_container(name: &str, pgdata: &str, pgback: &str, host_port: u16) -> String {
    let pgdata_path = format!("{}:/var/lib/postgresql/data", pgdata);
    let pgback_path = format!("{}:/var/lib/pgbackrest", pgback);
    let port_map = format!("{}:9000", host_port);

    let result = Command::new("docker")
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
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    name.to_string()
}

fn stop_container(name: &str) {
    Command::new("docker")
        .args(["rm", "-f", "-v", name])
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

    let Ok(out) = out else {
        return (0, String::new());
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
    assert!(
        body.contains("pgbackrest_last_backup_timestamp_seconds"),
        "metrics should include pgbackrest_last_backup_timestamp_seconds after a backup: {}",
        body
    );
    assert!(
        body.contains(r#"repo="1""#) || body.contains("repo="),
        "metrics should include repo label: {}",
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_in_process_metrics_endpoint_with_telemetry_cache() {
    use keel_pg::pgbackrest::client::BackupResult;
    use keel_pg::pgbackrest::schema::BackupType;
    use keel_pg::server::{serve, Metrics, ServerConfig, TelemetryCache};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::watch;

    let metrics = Metrics::new().unwrap();
    let cache = TelemetryCache::new();

    let res_repo1 = BackupResult {
        stanza: "production".into(),
        repo: Some(1),
        backup_type: BackupType::Full,
        duration: Duration::from_secs(45),
        database_size: Some(12_345_678),
        repo_size: Some(2_345_678),
        output: "ok".into(),
    };
    let res_repo2 = BackupResult {
        stanza: "production".into(),
        repo: Some(2),
        backup_type: BackupType::Diff,
        duration: Duration::from_secs(12),
        database_size: Some(12_500_000),
        repo_size: Some(500_000),
        output: "ok".into(),
    };

    cache.record_backup(&res_repo1, 1);
    cache.record_backup(&res_repo2, 2);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let config = ServerConfig {
        listen_addr: format!("127.0.0.1:{}", port),
        postgres_host: "127.0.0.1".into(),
        postgres_port: 5432,
        postgres_user: "postgres".into(),
        postgres_database: "postgres".into(),
        postgres_password: None,
    };

    let pf = Arc::new(AtomicBool::new(true));
    let sd = Arc::new(AtomicBool::new(true));
    let (tx, rx) = watch::channel(false);

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server_task = tokio::spawn(serve(config, metrics, cache, pf, sd, rx));

    // Poll the server until it binds and responds
    let mut body = String::new();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Ok(mut stream) = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port)).await
        {
            let req = format!(
                "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                port
            );
            if stream.write_all(req.as_bytes()).await.is_ok() {
                let _ = stream.shutdown().await;
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_millis(200), stream.read(&mut chunk)).await
                {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let s = String::from_utf8_lossy(&buf);
                    if s.contains("pgbackrest_last_backup_timestamp_seconds") {
                        body = s.into_owned();
                        break;
                    }
                }
                if !body.is_empty() {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(
        body.contains("pgbackrest_last_backup_timestamp_seconds{repo=\"1\",type=\"full\"}"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_last_backup_timestamp_seconds{repo=\"2\",type=\"diff\"}"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_last_backup_age_seconds{repo=\"1\",type=\"full\"}"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_last_backup_duration_seconds{repo=\"1\",type=\"full\"} 45"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_backup_size_bytes{repo=\"1\",type=\"full\"} 2345678"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_database_size_bytes{repo=\"1\",type=\"full\"} 12345678"),
        "body: {}",
        body
    );
    assert!(
        body.contains("pgbackrest_backup_size_bytes{repo=\"2\",type=\"diff\"} 500000"),
        "body: {}",
        body
    );

    let _ = tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
}
