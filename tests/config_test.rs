//! Unit tests for Config parsing.

use autopgbackrest::config::Config;
use std::sync::Mutex;

static ENV_MUTEX: Mutex<()> = Mutex::new(());

/// Run a closure with a temporary set of env vars, cleaning up afterward.
/// Serialized with ENV_MUTEX so tests can run concurrently without race conditions.
fn with_env<F: FnOnce() -> R, R>(vars: &[(&str, &str)], f: F) -> R {
    let _lock = ENV_MUTEX.lock().unwrap();
    // Save existing values so we restore exact state
    let saved: Vec<(&str, Option<String>)> = vars
        .iter()
        .map(|(k, _)| (*k, std::env::var(k).ok()))
        .collect();

    for (k, v) in vars {
        unsafe { std::env::set_var(k, v) };
    }
    let result = f();
    for (k, prev) in saved {
        match prev {
            Some(v) => unsafe { std::env::set_var(k, v) },
            None => unsafe { std::env::remove_var(k) },
        }
    }
    result
}

#[test]
fn test_default_config_is_valid() {
    let _lock = ENV_MUTEX.lock().unwrap();
    // Ensure cipher pass is not set from container env
    let prev_pass = std::env::var("PGBACKREST_REPO1_CIPHER_PASS").ok();
    let prev_cipher = std::env::var("PGBACKREST_REPO1_CIPHER_TYPE").ok();
    unsafe {
        std::env::remove_var("PGBACKREST_REPO1_CIPHER_PASS");
        std::env::remove_var("PGBACKREST_REPO1_CIPHER_TYPE");
    }

    let cfg = Config::from_env().expect("default config should parse");
    assert_eq!(cfg.pguser, "postgres");
    assert_eq!(cfg.pgport, 5432);
    assert_eq!(cfg.pgbackrest_stanza, "production");
    assert_eq!(cfg.pgbackrest_repo1_type, "posix");
    assert_eq!(cfg.pgbackrest_repo1_cipher_type, "none");
    assert!(cfg.pgbackrest_repo1_cipher_pass.is_none());
    assert_eq!(cfg.pgbackrest_repo1_retention_full, 2);
    assert_eq!(cfg.pgbackrest_repo1_retention_archive, 2);
    assert_eq!(cfg.instance_name, "postgres");
    assert_eq!(cfg.http_listen_addr, "0.0.0.0:9000");

    if let Some(p) = prev_pass {
        unsafe { std::env::set_var("PGBACKREST_REPO1_CIPHER_PASS", p) };
    }
    if let Some(c) = prev_cipher {
        unsafe { std::env::set_var("PGBACKREST_REPO1_CIPHER_TYPE", c) };
    }
}

#[test]
fn test_pguser_from_postgres_user_env() {
    with_env(&[("POSTGRES_USER", "myuser")], || {
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.pguser, "myuser");
    });
}

#[test]
fn test_pgdatabase_defaults_to_pguser() {
    with_env(&[("POSTGRES_USER", "appdb")], || {
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.pgdatabase, "appdb");
    });
}

#[test]
fn test_pgdatabase_explicit_override() {
    with_env(
        &[("POSTGRES_USER", "admin"), ("POSTGRES_DB", "myapp")],
        || {
            let cfg = Config::from_env().unwrap();
            assert_eq!(cfg.pgdatabase, "myapp");
        },
    );
}

#[test]
fn test_cipher_type_auto_when_pass_set() {
    with_env(&[("PGBACKREST_REPO1_CIPHER_PASS", "hunter2")], || {
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.pgbackrest_repo1_cipher_type, "aes-256-cbc");
        assert_eq!(cfg.pgbackrest_repo1_cipher_pass.as_deref(), Some("hunter2"));
    });
}

#[test]
fn test_custom_stanza_name() {
    with_env(&[("PGBACKREST_STANZA", "myapp-prod")], || {
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.pgbackrest_stanza, "myapp-prod");
    });
}

#[test]
fn test_invalid_port_is_error() {
    with_env(&[("PGPORT", "not_a_number")], || {
        assert!(Config::from_env().is_err());
    });
}

#[test]
fn test_invalid_retention_is_error() {
    with_env(&[("PGBACKREST_REPO1_RETENTION_FULL", "abc")], || {
        assert!(Config::from_env().is_err());
    });
}

#[test]
fn test_notification_url_optional() {
    let _lock = ENV_MUTEX.lock().unwrap();
    let prev = std::env::var("NOTIFICATION_URL").ok();
    unsafe { std::env::remove_var("NOTIFICATION_URL") };

    // No NOTIFICATION_URL set → None.
    let cfg = Config::from_env().unwrap();
    assert!(cfg.notification_url.is_none());

    // With NOTIFICATION_URL set.
    unsafe { std::env::set_var("NOTIFICATION_URL", "https://hooks.slack.com/xxx") };
    let cfg = Config::from_env().unwrap();
    assert_eq!(
        cfg.notification_url.as_deref(),
        Some("https://hooks.slack.com/xxx")
    );

    match prev {
        Some(v) => unsafe { std::env::set_var("NOTIFICATION_URL", v) },
        None => unsafe { std::env::remove_var("NOTIFICATION_URL") },
    }
}

#[test]
fn test_custom_http_listen_addr() {
    with_env(&[("HTTP_LISTEN_ADDR", "127.0.0.1:8080")], || {
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.http_listen_addr, "127.0.0.1:8080");
    });
}

#[test]
fn test_repo2_config_parsed() {
    with_env(
        &[
            ("PGBACKREST_REPO2_TYPE", "s3"),
            ("PGBACKREST_REPO2_S3_BUCKET", "prod-backups"),
            ("PGBACKREST_REPO2_S3_REGION", "eu-central-1"),
            ("PGBACKREST_RESTORE_REPO", "1"),
        ],
        || {
            let cfg = Config::from_env().unwrap();
            assert!(cfg.is_repo2_enabled());
            assert_eq!(cfg.pgbackrest_repo2_type.as_ref().unwrap(), &"s3");
            assert_eq!(
                cfg.pgbackrest_repo2_s3_bucket.as_deref(),
                Some("prod-backups")
            );
            assert_eq!(
                cfg.pgbackrest_repo2_s3_region.as_deref(),
                Some("eu-central-1")
            );
            assert_eq!(cfg.pgbackrest_restore_repo, Some(1));
        },
    );
}

#[test]
fn test_invalid_restore_repo() {
    with_env(&[("PGBACKREST_RESTORE_REPO", "9")], || {
        assert!(Config::from_env().is_err());
    });
}

#[test]
fn test_zero_retention_is_error() {
    with_env(&[("PGBACKREST_REPO1_RETENTION_FULL", "0")], || {
        assert!(Config::from_env().is_err());
    });
    with_env(&[("PGBACKREST_REPO1_RETENTION_ARCHIVE", "0")], || {
        assert!(Config::from_env().is_err());
    });
    with_env(&[("PGBACKREST_REPO1_RETENTION_DIFF", "0")], || {
        assert!(Config::from_env().is_err());
    });
}

#[test]
fn test_zero_retention_repo2_is_error() {
    with_env(&[("PGBACKREST_REPO2_RETENTION_FULL", "0")], || {
        assert!(Config::from_env().is_err());
    });
    with_env(&[("PGBACKREST_REPO2_RETENTION_ARCHIVE", "0")], || {
        assert!(Config::from_env().is_err());
    });
    with_env(&[("PGBACKREST_REPO2_RETENTION_DIFF", "0")], || {
        assert!(Config::from_env().is_err());
    });
}

#[test]
fn test_secret_file_missing_is_hard_error() {
    with_env(
        &[("POSTGRES_PASSWORD_FILE", "/nonexistent/secret/path/123")],
        || {
            assert!(Config::from_env().is_err());
        },
    );
    with_env(
        &[(
            "PGBACKREST_REPO1_CIPHER_PASS_FILE",
            "/nonexistent/cipher/123",
        )],
        || {
            assert!(Config::from_env().is_err());
        },
    );
}

#[test]
fn test_restore_repo_2_without_repo2_configured_is_error() {
    with_env(&[("PGBACKREST_RESTORE_REPO", "2")], || {
        assert!(Config::from_env().is_err());
    });
}
