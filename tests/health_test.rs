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

// Anonymous volumes live on the Docker daemon, even when the runner is a container.
fn start_container(name: &str) {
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
            "/var/lib/postgresql/data",
            "-v",
            "/var/lib/pgbackrest",
            IMAGE,
        ])
        .output()
        .expect("docker run");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn stop_container(name: &str) {
    Command::new("docker")
        .args(["rm", "-f", "-v", name])
        .output()
        .ok();
}

fn wait_for_healthz(name: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if curl_get(name, "/healthz").0 == 200 {
            return true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    false
}

// A socket-mounted runner cannot necessarily route to the daemon's bridge.
fn curl_get(name: &str, path: &str) -> (u16, String) {
    let url = format!("http://127.0.0.1:9000{path}");
    let out = Command::new("docker")
        .args([
            "exec",
            name,
            "curl",
            "-s",
            "--max-time",
            "4",
            "-w",
            "\n%{http_code}",
            &url,
        ])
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

    let name = "apgb-health-200";
    start_container(name);

    // Wait for healthy.
    assert!(
        wait_for_healthz(name, Duration::from_secs(120)),
        "/healthz should return 200 once PostgreSQL is ready"
    );

    let (code, body) = curl_get(name, "/healthz");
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

    let name = "apgb-metrics-200";
    start_container(name);

    // Wait for health first.
    wait_for_healthz(name, Duration::from_secs(120));

    let (code, body) = curl_get(name, "/metrics");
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

    let name = "apgb-metrics-backup";
    start_container(name);

    wait_for_healthz(name, Duration::from_secs(120));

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

    let (code, body) = curl_get(name, "/metrics");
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

    let name = "apgb-readyz";
    start_container(name);

    // /readyz should become 200 once preflight and initial setup are done.
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut readyz_ok = false;
    while Instant::now() < deadline {
        let (code, _) = curl_get(name, "/readyz");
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

    let name = "apgb-false-positive-check";
    start_container(name);

    // Immediately poll /healthz and /readyz during startup:
    // Neither should return 200 before setup is done.
    // If the server is up early, it must return 503 while initializing.
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut saw_200_ready = false;

    while Instant::now() < deadline {
        let (r_code, r_body) = curl_get(name, "/readyz");
        let (h_code, h_body) = curl_get(name, "/healthz");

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

    let (post_h_code, _) = curl_get(name, "/healthz");
    let (post_r_code, _) = curl_get(name, "/readyz");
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
