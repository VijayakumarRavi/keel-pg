//! Configuration: parsed from environment variables at startup.
//!
//! All fields are read once at startup and stored in an immutable [`Config`].
//! Nothing reads environment variables after `Config::from_env()` returns.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

/// pgBackRest repository storage backend type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepoType {
    /// Local POSIX filesystem directory (default).
    #[default]
    Posix,
    /// Amazon S3 or S3-compatible object store (MinIO, Cloudflare R2, Ceph).
    S3,
    /// Google Cloud Storage.
    Gcs,
    /// Azure Blob Storage.
    Azure,
}

impl RepoType {
    /// Returns the static string representation of this repository type.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Posix => "posix",
            Self::S3 => "s3",
            Self::Gcs => "gcs",
            Self::Azure => "azure",
        }
    }
}

impl std::fmt::Display for RepoType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for RepoType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "posix" | "local" => Ok(Self::Posix),
            "s3" => Ok(Self::S3),
            "gcs" => Ok(Self::Gcs),
            "azure" => Ok(Self::Azure),
            other => bail!(
                "invalid repository type '{}', expected 'posix', 's3', 'gcs', or 'azure'",
                other
            ),
        }
    }
}

impl PartialEq<&str> for RepoType {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other || (matches!(self, Self::Posix) && *other == "local")
    }
}

/// pgBackRest repository encryption cipher type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CipherType {
    /// No repository encryption (default).
    #[default]
    None,
    /// AES-256-CBC encryption.
    Aes256Cbc,
}

impl CipherType {
    /// Returns the static string representation of this cipher type.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Aes256Cbc => "aes-256-cbc",
        }
    }
}

impl std::fmt::Display for CipherType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for CipherType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "none" => Ok(Self::None),
            "aes-256-cbc" => Ok(Self::Aes256Cbc),
            other => bail!(
                "invalid cipher type '{}', expected 'none' or 'aes-256-cbc'",
                other
            ),
        }
    }
}

impl PartialEq<&str> for CipherType {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// S3 URI addressing style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum S3UriStyle {
    /// Virtual-hosted-style addressing (e.g. `bucket.s3.amazonaws.com`).
    #[default]
    Host,
    /// Path-style addressing (e.g. `s3.amazonaws.com/bucket` for MinIO/Ceph).
    Path,
}

impl S3UriStyle {
    /// Returns the static string representation of this URI style.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Path => "path",
        }
    }
}

impl std::fmt::Display for S3UriStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for S3UriStyle {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "host" => Ok(Self::Host),
            "path" => Ok(Self::Path),
            other => bail!(
                "invalid S3 URI style '{}', expected 'host' or 'path'",
                other
            ),
        }
    }
}

impl PartialEq<&str> for S3UriStyle {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Point-in-time recovery target mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestoreType {
    /// Point-in-time recovery to a specific timestamp (default).
    #[default]
    Time,
    /// Point-in-time recovery to a specific log sequence number (LSN).
    Lsn,
    /// Point-in-time recovery to a named backup set label.
    Name,
    /// Restore to the immediate end of the backup without replaying WALs.
    Immediate,
}

impl RestoreType {
    /// Returns the static string representation of this restore type.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::Lsn => "lsn",
            Self::Name => "name",
            Self::Immediate => "immediate",
        }
    }
}

impl std::fmt::Display for RestoreType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for RestoreType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "time" => Ok(Self::Time),
            "lsn" => Ok(Self::Lsn),
            "name" => Ok(Self::Name),
            "immediate" => Ok(Self::Immediate),
            other => bail!(
                "invalid PGBACKREST_RESTORE_TYPE '{}', expected 'time', 'lsn', 'name', or 'immediate'",
                other
            ),
        }
    }
}

impl PartialEq<&str> for RestoreType {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Top-level operator configuration, derived entirely from the environment.
#[derive(Clone)]
pub struct Config {
    // ── PostgreSQL ────────────────────────────────────────────────────────────
    /// Directory that holds the live PostgreSQL cluster (`$PGDATA`).
    pub pgdata: PathBuf,
    /// TCP port PostgreSQL listens on (default: 5432).
    pub pgport: u16,
    /// Superuser name used for health checks (default: `postgres`).
    pub pguser: String,
    /// Superuser password (optional — may be absent for trust/peer auth).
    pub pgpassword: Option<String>,
    /// Default database name (default: same as `pguser`).
    pub pgdatabase: String,

    // ── pgBackRest ────────────────────────────────────────────────────────────
    /// Root directory of the pgBackRest repository (default: `/var/lib/pgbackrest`).
    pub pgback_data: PathBuf,
    /// Stanza name to use for backup/restore (default: `production`).
    pub pgbackrest_stanza: String,
    /// Repository type (`posix`, `s3`, `gcs`, `azure`; default: `posix`).
    pub pgbackrest_repo1_type: RepoType,
    /// Repository path (resolved by pgBackRest itself).
    pub pgbackrest_repo1_path: String,
    /// Encryption passphrase (None → no encryption).
    pub pgbackrest_repo1_cipher_pass: Option<String>,
    /// Cipher type (default: `aes-256-cbc` when cipher_pass is set, else `none`).
    pub pgbackrest_repo1_cipher_type: CipherType,
    /// Number of full backups to retain (default: 2).
    pub pgbackrest_repo1_retention_full: u32,
    /// Number of archive segments to retain (default: 2).
    pub pgbackrest_repo1_retention_archive: u32,
    /// Number of differential backups to retain (optional).
    pub pgbackrest_repo1_retention_diff: Option<u32>,
    /// Optional Point-In-Time Recovery target (timestamp, LSN, or backup name).
    pub pgbackrest_restore_target: Option<String>,
    /// Optional restore type (`time`, `lsn`, `name`, `immediate`; default: `time`).
    pub pgbackrest_restore_type: Option<RestoreType>,

    // ── Cloud Object Storage (S3 / MinIO / R2) ────────────────────────────────
    /// S3 bucket name.
    pub pgbackrest_repo1_s3_bucket: Option<String>,
    /// S3 endpoint hostname (e.g. `s3.amazonaws.com` or MinIO host).
    pub pgbackrest_repo1_s3_endpoint: Option<String>,
    /// S3 region (e.g. `us-east-1`).
    pub pgbackrest_repo1_s3_region: Option<String>,
    /// S3 access key / AWS_ACCESS_KEY_ID.
    pub pgbackrest_repo1_s3_key: Option<String>,
    /// S3 secret access key / AWS_SECRET_ACCESS_KEY.
    pub pgbackrest_repo1_s3_key_secret: Option<String>,
    /// S3 session token / AWS_SESSION_TOKEN (optional).
    pub pgbackrest_repo1_s3_token: Option<String>,
    /// S3 URI style (`host` or `path`).
    pub pgbackrest_repo1_s3_uri_style: Option<S3UriStyle>,
    /// S3 verify TLS (`y` or `n`).
    pub pgbackrest_repo1_s3_verify_tls: Option<String>,

    // ── pgBackRest Repo 2 (Remote Object Store / Secondary POSIX) ─────────────
    /// Repository 2 type (`posix`, `s3`, `gcs`, `azure`).
    pub pgbackrest_repo2_type: Option<RepoType>,
    /// Repository 2 path.
    pub pgbackrest_repo2_path: Option<String>,
    /// Repository 2 encryption passphrase.
    pub pgbackrest_repo2_cipher_pass: Option<String>,
    /// Repository 2 cipher type (default: `aes-256-cbc` when cipher_pass is set, else `none`).
    pub pgbackrest_repo2_cipher_type: Option<CipherType>,
    /// Repository 2 full backup retention count.
    pub pgbackrest_repo2_retention_full: Option<u32>,
    /// Repository 2 archive retention count.
    pub pgbackrest_repo2_retention_archive: Option<u32>,
    /// Repository 2 differential backup retention count.
    pub pgbackrest_repo2_retention_diff: Option<u32>,
    /// Repository 2 S3 bucket name.
    pub pgbackrest_repo2_s3_bucket: Option<String>,
    /// Repository 2 S3 endpoint hostname.
    pub pgbackrest_repo2_s3_endpoint: Option<String>,
    /// Repository 2 S3 region.
    pub pgbackrest_repo2_s3_region: Option<String>,
    /// Repository 2 S3 access key.
    pub pgbackrest_repo2_s3_key: Option<String>,
    /// Repository 2 S3 secret access key.
    pub pgbackrest_repo2_s3_key_secret: Option<String>,
    /// Repository 2 S3 session token.
    pub pgbackrest_repo2_s3_token: Option<String>,
    /// Repository 2 S3 URI style (`host` or `path`).
    pub pgbackrest_repo2_s3_uri_style: Option<S3UriStyle>,
    /// Repository 2 S3 verify TLS (`y` or `n`).
    pub pgbackrest_repo2_s3_verify_tls: Option<String>,

    /// Explicit repository to restore from (`1` or `2`).
    pub pgbackrest_restore_repo: Option<u8>,

    // ── Scheduler ────────────────────────────────────────────────────────────
    /// Path to the crontab file (default: `/etc/pgbackrest/cronjob`).
    pub cronfile: PathBuf,

    // ── Notifications ─────────────────────────────────────────────────────────
    /// Shoutrrr-compatible URL for push notifications (optional).
    pub notification_url: Option<String>,
    /// Human-readable instance label used in notification messages.
    pub instance_name: String,
    /// How many times to retry a failed notification HTTP POST.
    pub notification_retries: u32,

    // ── HTTP server ───────────────────────────────────────────────────────────
    /// Bind address for the /healthz + /metrics server (default: `0.0.0.0:9000`).
    pub http_listen_addr: String,

    // ── Timeouts / tuning ────────────────────────────────────────────────────
    /// How long to wait for PostgreSQL to become ready after starting it.
    pub pg_readiness_timeout: Duration,
    pub recovery_timeout: Duration,
    /// Polling interval while waiting for PostgreSQL.
    pub pg_readiness_poll_interval: Duration,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("pgdata", &self.pgdata)
            .field("pgport", &self.pgport)
            .field("pguser", &self.pguser)
            .field("pgpassword", &self.pgpassword.as_ref().map(|_| "********"))
            .field("pgdatabase", &self.pgdatabase)
            .field("pgback_data", &self.pgback_data)
            .field("pgbackrest_stanza", &self.pgbackrest_stanza)
            .field("pgbackrest_repo1_type", &self.pgbackrest_repo1_type)
            .field("pgbackrest_repo1_path", &self.pgbackrest_repo1_path)
            .field(
                "pgbackrest_repo1_cipher_pass",
                &self
                    .pgbackrest_repo1_cipher_pass
                    .as_ref()
                    .map(|_| "********"),
            )
            .field(
                "pgbackrest_repo1_cipher_type",
                &self.pgbackrest_repo1_cipher_type,
            )
            .field(
                "pgbackrest_repo1_retention_full",
                &self.pgbackrest_repo1_retention_full,
            )
            .field(
                "pgbackrest_repo1_retention_archive",
                &self.pgbackrest_repo1_retention_archive,
            )
            .field(
                "pgbackrest_repo1_retention_diff",
                &self.pgbackrest_repo1_retention_diff,
            )
            .field("pgbackrest_restore_target", &self.pgbackrest_restore_target)
            .field("pgbackrest_restore_type", &self.pgbackrest_restore_type)
            .field(
                "pgbackrest_repo1_s3_bucket",
                &self.pgbackrest_repo1_s3_bucket,
            )
            .field(
                "pgbackrest_repo1_s3_endpoint",
                &self.pgbackrest_repo1_s3_endpoint,
            )
            .field(
                "pgbackrest_repo1_s3_region",
                &self.pgbackrest_repo1_s3_region,
            )
            .field("pgbackrest_repo1_s3_key", &self.pgbackrest_repo1_s3_key)
            .field(
                "pgbackrest_repo1_s3_key_secret",
                &self
                    .pgbackrest_repo1_s3_key_secret
                    .as_ref()
                    .map(|_| "********"),
            )
            .field(
                "pgbackrest_repo1_s3_token",
                &self.pgbackrest_repo1_s3_token.as_ref().map(|_| "********"),
            )
            .field(
                "pgbackrest_repo1_s3_uri_style",
                &self.pgbackrest_repo1_s3_uri_style,
            )
            .field(
                "pgbackrest_repo1_s3_verify_tls",
                &self.pgbackrest_repo1_s3_verify_tls,
            )
            .field("pgbackrest_repo2_type", &self.pgbackrest_repo2_type)
            .field("pgbackrest_repo2_path", &self.pgbackrest_repo2_path)
            .field(
                "pgbackrest_repo2_cipher_pass",
                &self
                    .pgbackrest_repo2_cipher_pass
                    .as_ref()
                    .map(|_| "********"),
            )
            .field(
                "pgbackrest_repo2_cipher_type",
                &self.pgbackrest_repo2_cipher_type,
            )
            .field(
                "pgbackrest_repo2_retention_full",
                &self.pgbackrest_repo2_retention_full,
            )
            .field(
                "pgbackrest_repo2_retention_archive",
                &self.pgbackrest_repo2_retention_archive,
            )
            .field(
                "pgbackrest_repo2_retention_diff",
                &self.pgbackrest_repo2_retention_diff,
            )
            .field(
                "pgbackrest_repo2_s3_bucket",
                &self.pgbackrest_repo2_s3_bucket,
            )
            .field(
                "pgbackrest_repo2_s3_endpoint",
                &self.pgbackrest_repo2_s3_endpoint,
            )
            .field(
                "pgbackrest_repo2_s3_region",
                &self.pgbackrest_repo2_s3_region,
            )
            .field("pgbackrest_repo2_s3_key", &self.pgbackrest_repo2_s3_key)
            .field(
                "pgbackrest_repo2_s3_key_secret",
                &self
                    .pgbackrest_repo2_s3_key_secret
                    .as_ref()
                    .map(|_| "********"),
            )
            .field(
                "pgbackrest_repo2_s3_token",
                &self.pgbackrest_repo2_s3_token.as_ref().map(|_| "********"),
            )
            .field(
                "pgbackrest_repo2_s3_uri_style",
                &self.pgbackrest_repo2_s3_uri_style,
            )
            .field(
                "pgbackrest_repo2_s3_verify_tls",
                &self.pgbackrest_repo2_s3_verify_tls,
            )
            .field("pgbackrest_restore_repo", &self.pgbackrest_restore_repo)
            .field("cronfile", &self.cronfile)
            .field(
                "notification_url",
                &self
                    .notification_url
                    .as_ref()
                    .map(|u| mercurio::redact_url(u)),
            )
            .field("instance_name", &self.instance_name)
            .field("notification_retries", &self.notification_retries)
            .field("http_listen_addr", &self.http_listen_addr)
            .field("pg_readiness_timeout", &self.pg_readiness_timeout)
            .field(
                "pg_readiness_poll_interval",
                &self.pg_readiness_poll_interval,
            )
            .finish()
    }
}

fn read_secret_field(direct_var: &str, file_var: &str) -> Result<Option<String>> {
    if let Ok(path) = std::env::var(file_var) {
        if !path.trim().is_empty() {
            let p = std::path::PathBuf::from(path.trim());
            let content = std::fs::read_to_string(&p).with_context(|| {
                format!(
                    "failed to read secret from file specified by {} ({})",
                    file_var,
                    p.display()
                )
            })?;
            return Ok(Some(content.trim_end().to_string()));
        }
    }
    match std::env::var(direct_var) {
        Ok(val) if !val.is_empty() => Ok(Some(val)),
        _ => Ok(None),
    }
}

fn read_secret_with_fallback(
    primary_direct: &str,
    primary_file: &str,
    fallback_direct: Option<&str>,
    fallback_file: Option<&str>,
) -> Result<Option<String>> {
    if let Ok(path) = std::env::var(primary_file) {
        if !path.trim().is_empty() {
            let p = std::path::PathBuf::from(path.trim());
            let content = std::fs::read_to_string(&p).with_context(|| {
                format!(
                    "failed to read secret from file specified by {} ({})",
                    primary_file,
                    p.display()
                )
            })?;
            return Ok(Some(content.trim_end().to_string()));
        }
    }
    if let Some(ff) = fallback_file {
        if let Ok(path) = std::env::var(ff) {
            if !path.trim().is_empty() {
                let p = std::path::PathBuf::from(path.trim());
                let content = std::fs::read_to_string(&p).with_context(|| {
                    format!(
                        "failed to read secret from file specified by {} ({})",
                        ff,
                        p.display()
                    )
                })?;
                return Ok(Some(content.trim_end().to_string()));
            }
        }
    }
    if let Ok(val) = std::env::var(primary_direct) {
        if !val.is_empty() {
            return Ok(Some(val));
        }
    }
    if let Some(fd) = fallback_direct {
        if let Ok(val) = std::env::var(fd) {
            if !val.is_empty() {
                return Ok(Some(val));
            }
        }
    }
    Ok(None)
}

pub(crate) const COMMAND_TIMEOUTS: [(&str, u64); 6] = [
    ("KEEL_INFO_TIMEOUT_SECS", 60),
    ("KEEL_STANZA_CREATE_TIMEOUT_SECS", 120),
    ("KEEL_CHECK_TIMEOUT_SECS", 300),
    ("KEEL_BACKUP_TIMEOUT_SECS", 21600),
    ("KEEL_RESTORE_TIMEOUT_SECS", 43200),
    ("KEEL_VERIFY_TIMEOUT_SECS", 43200),
];

pub(crate) fn positive(name: &str, default: u64) -> Result<u64> {
    let Some(raw) = std::env::var_os(name) else {
        return Ok(default);
    };
    let value = raw
        .to_string_lossy()
        .parse::<u32>()
        .with_context(|| format!("{name} must be a positive integer"))?;
    anyhow::ensure!(value > 0, "{name} must be positive");
    Ok(value.into())
}

fn validate_target(kind: Option<RestoreType>, target: Option<&str>) -> Result<()> {
    if kind == Some(RestoreType::Immediate) {
        anyhow::ensure!(
            target.is_none(),
            "immediate recovery does not accept PGBACKREST_RESTORE_TARGET"
        );
        return Ok(());
    }
    if kind.is_none() && target.is_none() {
        return Ok(());
    }
    let value = target
        .filter(|v| !v.trim().is_empty() && !v.contains(['\r', '\n']))
        .context("PGBACKREST_RESTORE_TARGET is required")?;
    match kind.unwrap_or_default() {
        RestoreType::Time => {
            let valid = chrono::DateTime::parse_from_rfc3339(value).is_ok()
                || chrono::DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f%#z").is_ok()
                || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").is_ok();
            anyhow::ensure!(valid, "invalid recovery timestamp");
        }
        RestoreType::Lsn => {
            let (hi, lo) = value.split_once('/').context("expected recovery LSN X/Y")?;
            for part in [hi, lo] {
                anyhow::ensure!(
                    (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid recovery LSN"
                );
            }
        }
        _ => {}
    }
    Ok(())
}

// One immutable snapshot for the operator and PostgreSQL archive subprocesses.
static CHILD_ENV: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();

pub fn configure_child(cmd: &mut tokio::process::Command) {
    for key in [
        "PGBACKREST_RESTORE_TYPE",
        "PGBACKREST_RESTORE_TARGET",
        "PGBACKREST_RESTORE_REPO",
        "PGBACKREST_REPO1_CIPHER_PASS_FILE",
        "PGBACKREST_REPO2_CIPHER_PASS_FILE",
        "PGBACKREST_REPO1_S3_KEY_SECRET_FILE",
        "PGBACKREST_REPO2_S3_KEY_SECRET_FILE",
        "PGBACKREST_REPO1_S3_VERIFY_TLS",
        "PGBACKREST_REPO2_S3_VERIFY_TLS",
    ] {
        cmd.env_remove(key);
    }
    if let Some(vars) = CHILD_ENV.get() {
        for (key, value) in vars {
            cmd.env(key, value);
        }
    }
}

impl Config {
    pub fn install_child_env(&self) -> Result<()> {
        let vars = [
            (
                "PGBACKREST_REPO1_CIPHER_PASS",
                &self.pgbackrest_repo1_cipher_pass,
            ),
            (
                "PGBACKREST_REPO2_CIPHER_PASS",
                &self.pgbackrest_repo2_cipher_pass,
            ),
            (
                "PGBACKREST_REPO1_S3_KEY_SECRET",
                &self.pgbackrest_repo1_s3_key_secret,
            ),
            (
                "PGBACKREST_REPO2_S3_KEY_SECRET",
                &self.pgbackrest_repo2_s3_key_secret,
            ),
            ("PGBACKREST_REPO1_S3_KEY", &self.pgbackrest_repo1_s3_key),
            ("PGBACKREST_REPO2_S3_KEY", &self.pgbackrest_repo2_s3_key),
            ("PGBACKREST_REPO1_S3_TOKEN", &self.pgbackrest_repo1_s3_token),
            ("PGBACKREST_REPO2_S3_TOKEN", &self.pgbackrest_repo2_s3_token),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.clone().map(|value| (k, value)))
        .collect();
        CHILD_ENV
            .set(vars)
            .map_err(|_| anyhow::anyhow!("child environment already configured"))
    }

    /// Parse configuration from the process environment.
    ///
    /// Returns an error if any mandatory variable is missing or malformed.
    pub fn from_env() -> Result<Self> {
        let pguser = std::env::var("POSTGRES_USER")
            .or_else(|_| std::env::var("PGUSER"))
            .unwrap_or_else(|_| "postgres".into());

        let pgpassword = read_secret_field("POSTGRES_PASSWORD", "POSTGRES_PASSWORD_FILE")?;

        let pgdatabase = std::env::var("POSTGRES_DB").unwrap_or_else(|_| pguser.clone());

        let pgdata = std::env::var("PGDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/var/lib/postgresql/data"));

        let pgback_data = std::env::var("PGBACK_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/var/lib/pgbackrest"));

        let pgbackrest_repo1_type = match std::env::var("PGBACKREST_REPO1_TYPE") {
            Ok(val) => val.parse::<RepoType>()?,
            Err(_) => RepoType::Posix,
        };

        let pgbackrest_repo1_path = std::env::var("PGBACKREST_REPO1_PATH")
            .unwrap_or_else(|_| pgback_data.to_string_lossy().into_owned());

        let pgbackrest_repo1_cipher_pass = read_secret_field(
            "PGBACKREST_REPO1_CIPHER_PASS",
            "PGBACKREST_REPO1_CIPHER_PASS_FILE",
        )?;

        let pgbackrest_repo1_cipher_type = match std::env::var("PGBACKREST_REPO1_CIPHER_TYPE") {
            Ok(val) => val.parse::<CipherType>()?,
            Err(_) => {
                if pgbackrest_repo1_cipher_pass.is_some() {
                    CipherType::Aes256Cbc
                } else {
                    CipherType::None
                }
            }
        };

        let pgbackrest_repo1_retention_full = std::env::var("PGBACKREST_REPO1_RETENTION_FULL")
            .unwrap_or_else(|_| "2".into())
            .parse::<u32>()
            .context("PGBACKREST_REPO1_RETENTION_FULL must be a positive integer")?;
        if pgbackrest_repo1_retention_full == 0 {
            bail!("PGBACKREST_REPO1_RETENTION_FULL must be at least 1");
        }

        let pgbackrest_repo1_retention_archive =
            std::env::var("PGBACKREST_REPO1_RETENTION_ARCHIVE")
                .unwrap_or_else(|_| "2".into())
                .parse::<u32>()
                .context("PGBACKREST_REPO1_RETENTION_ARCHIVE must be a positive integer")?;
        if pgbackrest_repo1_retention_archive == 0 {
            bail!("PGBACKREST_REPO1_RETENTION_ARCHIVE must be at least 1");
        }

        let pgbackrest_repo1_retention_diff = std::env::var("PGBACKREST_REPO1_RETENTION_DIFF")
            .ok()
            .map(|s| {
                s.parse::<u32>()
                    .context("PGBACKREST_REPO1_RETENTION_DIFF must be a positive integer")
            })
            .transpose()?;
        if let Some(0) = pgbackrest_repo1_retention_diff {
            bail!("PGBACKREST_REPO1_RETENTION_DIFF must be at least 1");
        }

        let pgbackrest_repo1_s3_bucket = std::env::var("PGBACKREST_REPO1_S3_BUCKET").ok();
        let pgbackrest_repo1_s3_endpoint = std::env::var("PGBACKREST_REPO1_S3_ENDPOINT").ok();
        let pgbackrest_repo1_s3_region = std::env::var("PGBACKREST_REPO1_S3_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .or_else(|_| std::env::var("AWS_REGION"))
            .ok();

        let pgbackrest_repo1_s3_key = std::env::var("PGBACKREST_REPO1_S3_KEY")
            .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
            .ok();

        let pgbackrest_repo1_s3_key_secret = read_secret_with_fallback(
            "PGBACKREST_REPO1_S3_KEY_SECRET",
            "PGBACKREST_REPO1_S3_KEY_SECRET_FILE",
            Some("AWS_SECRET_ACCESS_KEY"),
            Some("AWS_SECRET_ACCESS_KEY_FILE"),
        )?;

        let pgbackrest_repo1_s3_token = std::env::var("PGBACKREST_REPO1_S3_TOKEN")
            .or_else(|_| std::env::var("AWS_SESSION_TOKEN"))
            .ok();

        let pgbackrest_repo1_s3_uri_style = std::env::var("PGBACKREST_REPO1_S3_URI_STYLE")
            .ok()
            .map(|s| s.parse::<S3UriStyle>())
            .transpose()?;

        let pgbackrest_repo1_s3_verify_tls = std::env::var("PGBACKREST_REPO1_S3_VERIFY_TLS").ok();

        // ── Repo 2 parsing ───────────────────────────────────────────────────
        let pgbackrest_repo2_s3_bucket = std::env::var("PGBACKREST_REPO2_S3_BUCKET").ok();
        let pgbackrest_repo2_path = std::env::var("PGBACKREST_REPO2_PATH").ok();

        let pgbackrest_repo2_type = match std::env::var("PGBACKREST_REPO2_TYPE") {
            Ok(val) => Some(val.parse::<RepoType>()?),
            Err(_) => {
                if pgbackrest_repo2_s3_bucket.is_some() {
                    Some(RepoType::S3)
                } else if pgbackrest_repo2_path.is_some() {
                    Some(RepoType::Posix)
                } else {
                    None
                }
            }
        };

        let pgbackrest_repo2_cipher_pass = read_secret_field(
            "PGBACKREST_REPO2_CIPHER_PASS",
            "PGBACKREST_REPO2_CIPHER_PASS_FILE",
        )?;

        let pgbackrest_repo2_cipher_type = match std::env::var("PGBACKREST_REPO2_CIPHER_TYPE") {
            Ok(val) => Some(val.parse::<CipherType>()?),
            Err(_) => {
                if pgbackrest_repo2_cipher_pass.is_some() {
                    Some(CipherType::Aes256Cbc)
                } else if pgbackrest_repo2_type.is_some() {
                    Some(CipherType::None)
                } else {
                    None
                }
            }
        };

        let pgbackrest_repo2_retention_full = std::env::var("PGBACKREST_REPO2_RETENTION_FULL")
            .ok()
            .map(|s| {
                s.parse::<u32>()
                    .context("PGBACKREST_REPO2_RETENTION_FULL must be a positive integer")
            })
            .transpose()?;
        if let Some(0) = pgbackrest_repo2_retention_full {
            bail!("PGBACKREST_REPO2_RETENTION_FULL must be at least 1");
        }

        let pgbackrest_repo2_retention_archive =
            std::env::var("PGBACKREST_REPO2_RETENTION_ARCHIVE")
                .ok()
                .map(|s| {
                    s.parse::<u32>()
                        .context("PGBACKREST_REPO2_RETENTION_ARCHIVE must be a positive integer")
                })
                .transpose()?;
        if let Some(0) = pgbackrest_repo2_retention_archive {
            bail!("PGBACKREST_REPO2_RETENTION_ARCHIVE must be at least 1");
        }

        let pgbackrest_repo2_retention_diff = std::env::var("PGBACKREST_REPO2_RETENTION_DIFF")
            .ok()
            .map(|s| {
                s.parse::<u32>()
                    .context("PGBACKREST_REPO2_RETENTION_DIFF must be a positive integer")
            })
            .transpose()?;
        if let Some(0) = pgbackrest_repo2_retention_diff {
            bail!("PGBACKREST_REPO2_RETENTION_DIFF must be at least 1");
        }

        let pgbackrest_repo2_s3_endpoint = std::env::var("PGBACKREST_REPO2_S3_ENDPOINT").ok();
        let pgbackrest_repo2_s3_region = std::env::var("PGBACKREST_REPO2_S3_REGION").ok();
        let pgbackrest_repo2_s3_key = std::env::var("PGBACKREST_REPO2_S3_KEY").ok();
        let pgbackrest_repo2_s3_key_secret = read_secret_field(
            "PGBACKREST_REPO2_S3_KEY_SECRET",
            "PGBACKREST_REPO2_S3_KEY_SECRET_FILE",
        )?;
        let pgbackrest_repo2_s3_token = std::env::var("PGBACKREST_REPO2_S3_TOKEN").ok();
        let pgbackrest_repo2_s3_uri_style = std::env::var("PGBACKREST_REPO2_S3_URI_STYLE")
            .ok()
            .map(|s| s.parse::<S3UriStyle>())
            .transpose()?;
        let pgbackrest_repo2_s3_verify_tls = std::env::var("PGBACKREST_REPO2_S3_VERIFY_TLS").ok();

        let pgbackrest_restore_repo = match std::env::var("PGBACKREST_RESTORE_REPO") {
            Ok(val) => {
                let r = val
                    .parse::<u8>()
                    .context("PGBACKREST_RESTORE_REPO must be 1 or 2")?;
                if r != 1 && r != 2 {
                    bail!("invalid PGBACKREST_RESTORE_REPO '{}', expected 1 or 2", r);
                }
                if r == 2 && pgbackrest_repo2_type.is_none() {
                    bail!("PGBACKREST_RESTORE_REPO is set to 2, but Repo 2 is not configured");
                }
                Some(r)
            }
            Err(_) => None,
        };

        let pg_readiness_timeout_secs = positive("PG_READINESS_TIMEOUT_SECS", 120)?;
        let pg_readiness_poll_interval_ms = positive("PG_READINESS_POLL_INTERVAL_MS", 2000)?;
        positive("KEEL_RECONCILE_SECS", 900)?;
        let recovery_timeout = Duration::from_secs(positive("PG_RECOVERY_TIMEOUT_SECS", 3600)?);
        for (name, default) in COMMAND_TIMEOUTS {
            positive(name, default)?;
        }
        let pgbackrest_restore_target = std::env::var("PGBACKREST_RESTORE_TARGET").ok();
        let pgbackrest_restore_type = std::env::var("PGBACKREST_RESTORE_TYPE")
            .ok()
            .map(|s| s.parse::<RestoreType>())
            .transpose()?;

        validate_target(
            pgbackrest_restore_type,
            pgbackrest_restore_target.as_deref(),
        )?;
        Ok(Config {
            recovery_timeout,
            pgdata,
            pgport: std::env::var("PGPORT")
                .unwrap_or_else(|_| "5432".into())
                .parse::<u16>()
                .context("PGPORT must be a valid port number")?,
            pguser,
            pgpassword,
            pgdatabase,
            pgback_data,
            pgbackrest_stanza: std::env::var("PGBACKREST_STANZA")
                .unwrap_or_else(|_| "production".into()),
            pgbackrest_repo1_type,
            pgbackrest_repo1_path,
            pgbackrest_repo1_cipher_pass,
            pgbackrest_repo1_cipher_type,
            pgbackrest_repo1_retention_full,
            pgbackrest_repo1_retention_archive,
            pgbackrest_repo1_retention_diff,
            pgbackrest_restore_target,
            pgbackrest_restore_type,
            pgbackrest_repo1_s3_bucket,
            pgbackrest_repo1_s3_endpoint,
            pgbackrest_repo1_s3_region,
            pgbackrest_repo1_s3_key,
            pgbackrest_repo1_s3_key_secret,
            pgbackrest_repo1_s3_token,
            pgbackrest_repo1_s3_uri_style,
            pgbackrest_repo1_s3_verify_tls,
            pgbackrest_repo2_type,
            pgbackrest_repo2_path,
            pgbackrest_repo2_cipher_pass,
            pgbackrest_repo2_cipher_type,
            pgbackrest_repo2_retention_full,
            pgbackrest_repo2_retention_archive,
            pgbackrest_repo2_retention_diff,
            pgbackrest_repo2_s3_bucket,
            pgbackrest_repo2_s3_endpoint,
            pgbackrest_repo2_s3_region,
            pgbackrest_repo2_s3_key,
            pgbackrest_repo2_s3_key_secret,
            pgbackrest_repo2_s3_token,
            pgbackrest_repo2_s3_uri_style,
            pgbackrest_repo2_s3_verify_tls,
            pgbackrest_restore_repo,
            cronfile: std::env::var("CRONFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/etc/pgbackrest/cronjob")),
            notification_url: std::env::var("NOTIFICATION_URL").ok(),
            instance_name: std::env::var("INSTANCE_NAME").unwrap_or_else(|_| "postgres".into()),
            notification_retries: std::env::var("NOTIFICATION_RETRIES")
                .unwrap_or_else(|_| "3".into())
                .parse::<u32>()
                .context("NOTIFICATION_RETRIES must be a non-negative integer")?,
            http_listen_addr: std::env::var("HTTP_LISTEN_ADDR")
                .unwrap_or_else(|_| "0.0.0.0:9000".into()),
            pg_readiness_timeout: Duration::from_secs(pg_readiness_timeout_secs),
            pg_readiness_poll_interval: Duration::from_millis(pg_readiness_poll_interval_ms),
        })
    }

    /// Returns the parsed [`RestoreTarget`](crate::pgbackrest::client::RestoreTarget)
    /// for pgBackRest restore operations.
    #[must_use]
    pub fn restore_target(&self) -> Option<crate::pgbackrest::client::RestoreTarget> {
        let rtype = self.pgbackrest_restore_type.unwrap_or_default();
        if rtype == RestoreType::Immediate {
            return Some(crate::pgbackrest::client::RestoreTarget::Immediate);
        }
        if let Some(ref target) = self.pgbackrest_restore_target {
            match rtype {
                RestoreType::Name => Some(crate::pgbackrest::client::RestoreTarget::Name(
                    target.clone(),
                )),
                RestoreType::Lsn => Some(crate::pgbackrest::client::RestoreTarget::Lsn(
                    target.clone(),
                )),
                RestoreType::Time => Some(crate::pgbackrest::client::RestoreTarget::Time(
                    target.clone(),
                )),
                RestoreType::Immediate => Some(crate::pgbackrest::client::RestoreTarget::Immediate),
            }
        } else {
            None
        }
    }

    /// Returns `true` if a secondary repository (Repo 2) is configured.
    #[must_use]
    pub fn is_repo2_enabled(&self) -> bool {
        self.pgbackrest_repo2_type.is_some()
            || self.pgbackrest_repo2_s3_bucket.is_some()
            || self.pgbackrest_repo2_path.is_some()
    }

    /// Returns the list of active repository indexes (e.g. `[1]` or `[1, 2]`).
    #[must_use]
    pub fn configured_repos(&self) -> Vec<u8> {
        if self.is_repo2_enabled() {
            vec![1, 2]
        } else {
            vec![1]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[test]
    fn recovery_targets_must_match_type() {
        use RestoreType::{Immediate, Lsn, Name, Time};
        assert!(validate_target(Some(Immediate), None).is_ok());
        assert!(validate_target(Some(Immediate), Some("now")).is_err());
        assert!(validate_target(Some(Time), Some("2026-02-30 12:00:00")).is_err());
        assert!(validate_target(None, Some("2026-02-28T12:00:00Z")).is_ok());
        assert!(validate_target(Some(Lsn), Some("0/ABC")).is_ok());
        assert!(validate_target(Some(Lsn), Some("0/100000000")).is_err());
        assert!(validate_target(Some(Name), Some(" ")).is_err());
        assert!(validate_target(Some(Name), None).is_err());
    }

    static TEST_ENV_MUTEX: Mutex<()> = Mutex::new(());

    fn with_env<F: FnOnce() -> R, R>(vars: HashMap<&str, &str>, f: F) -> R {
        let _lock = TEST_ENV_MUTEX.lock().unwrap();
        let saved: Vec<(&str, Option<String>)> =
            vars.keys().map(|k| (*k, std::env::var(k).ok())).collect();

        for (k, v) in &vars {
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
    fn test_defaults_are_sane() {
        let _lock = TEST_ENV_MUTEX.lock().unwrap();
        let prev_pass = std::env::var("PGBACKREST_REPO1_CIPHER_PASS").ok();
        let prev_cipher = std::env::var("PGBACKREST_REPO1_CIPHER_TYPE").ok();
        unsafe {
            std::env::remove_var("PGBACKREST_REPO1_CIPHER_PASS");
            std::env::remove_var("PGBACKREST_REPO1_CIPHER_TYPE");
        }

        // With no env vars set, defaults must not panic.
        let cfg = Config::from_env().expect("default config must parse");
        assert_eq!(cfg.pguser, "postgres");
        assert_eq!(cfg.pgport, 5432);
        assert_eq!(cfg.pgbackrest_stanza, "production");
        assert_eq!(cfg.pgbackrest_repo1_cipher_type, "none");
        assert!(cfg.pgbackrest_repo1_cipher_pass.is_none());

        if let Some(p) = prev_pass {
            unsafe { std::env::set_var("PGBACKREST_REPO1_CIPHER_PASS", p) };
        }
        if let Some(c) = prev_cipher {
            unsafe { std::env::set_var("PGBACKREST_REPO1_CIPHER_TYPE", c) };
        }
    }

    #[test]
    fn test_cipher_type_auto_set_when_pass_provided() {
        let vars: HashMap<&str, &str> = [("PGBACKREST_REPO1_CIPHER_PASS", "s3cr3t")].into();
        with_env(vars, || {
            let cfg = Config::from_env().unwrap();
            assert_eq!(cfg.pgbackrest_repo1_cipher_type, "aes-256-cbc");
            assert_eq!(cfg.pgbackrest_repo1_cipher_pass.as_deref(), Some("s3cr3t"));
        });
    }

    #[test]
    fn test_custom_stanza_name() {
        let vars: HashMap<&str, &str> = [("PGBACKREST_STANZA", "staging")].into();
        with_env(vars, || {
            let cfg = Config::from_env().unwrap();
            assert_eq!(cfg.pgbackrest_stanza, "staging");
        });
    }

    #[test]
    fn test_invalid_port_returns_error() {
        let vars: HashMap<&str, &str> = [("PGPORT", "not_a_port")].into();
        with_env(vars, || {
            assert!(Config::from_env().is_err());
        });
    }

    #[test]
    fn test_debug_masks_sensitive_fields() {
        let vars: HashMap<&str, &str> = [
            ("POSTGRES_PASSWORD", "super_secret_pg_pass"),
            ("PGBACKREST_REPO1_CIPHER_PASS", "super_secret_cipher_key"),
            (
                "NOTIFICATION_URL",
                "https://user:secret_token@hooks.slack.com/services/1/2/3",
            ),
        ]
        .into();
        with_env(vars, || {
            let cfg = Config::from_env().unwrap();
            let debug_str = format!("{:?}", cfg);
            assert!(!debug_str.contains("super_secret_pg_pass"));
            assert!(!debug_str.contains("super_secret_cipher_key"));
            assert!(debug_str.contains("********"));
        });
    }

    #[test]
    fn test_secret_file_reading() {
        use std::io::Write;
        let mut cipher_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(cipher_file, "file_secret_pass\n").unwrap();
        let cipher_path = cipher_file.path().to_str().unwrap().to_string();

        let mut s3_secret_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(s3_secret_file, "aws_secret_key_from_file").unwrap();
        let s3_secret_path = s3_secret_file.path().to_str().unwrap().to_string();

        let vars: HashMap<&str, &str> = [
            ("PGBACKREST_REPO1_CIPHER_PASS_FILE", cipher_path.as_str()),
            (
                "PGBACKREST_REPO1_S3_KEY_SECRET_FILE",
                s3_secret_path.as_str(),
            ),
            ("PGBACKREST_REPO1_RETENTION_DIFF", "7"),
        ]
        .into();

        with_env(vars, || {
            let cfg = Config::from_env().unwrap();
            assert_eq!(
                cfg.pgbackrest_repo1_cipher_pass.as_deref(),
                Some("file_secret_pass")
            );
            assert_eq!(
                cfg.pgbackrest_repo1_s3_key_secret.as_deref(),
                Some("aws_secret_key_from_file")
            );
            assert_eq!(cfg.pgbackrest_repo1_retention_diff, Some(7));
        });
    }

    #[test]
    fn test_repo2_configuration_and_secret_file() {
        use std::io::Write;
        let mut cipher_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(cipher_file, "repo2_pass\n").unwrap();
        let cipher_path = cipher_file.path().to_str().unwrap().to_string();

        let mut s3_secret_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(s3_secret_file, "repo2_secret").unwrap();
        let s3_secret_path = s3_secret_file.path().to_str().unwrap().to_string();

        let vars: HashMap<&str, &str> = [
            ("PGBACKREST_REPO2_TYPE", "s3"),
            ("PGBACKREST_REPO2_S3_BUCKET", "backup-bucket"),
            ("PGBACKREST_REPO2_S3_ENDPOINT", "s3.example.com"),
            ("PGBACKREST_REPO2_S3_REGION", "us-west-2"),
            ("PGBACKREST_REPO2_S3_KEY", "my_s3_key"),
            (
                "PGBACKREST_REPO2_S3_KEY_SECRET_FILE",
                s3_secret_path.as_str(),
            ),
            ("PGBACKREST_REPO2_CIPHER_PASS_FILE", cipher_path.as_str()),
            ("PGBACKREST_REPO2_RETENTION_FULL", "4"),
            ("PGBACKREST_REPO2_RETENTION_ARCHIVE", "4"),
            ("PGBACKREST_REPO2_RETENTION_DIFF", "14"),
            ("PGBACKREST_RESTORE_REPO", "2"),
        ]
        .into();

        with_env(vars, || {
            let cfg = Config::from_env().unwrap();
            assert!(cfg.is_repo2_enabled());
            assert_eq!(cfg.configured_repos(), vec![1, 2]);
            assert_eq!(cfg.pgbackrest_repo2_type, Some(RepoType::S3));
            assert_eq!(
                cfg.pgbackrest_repo2_s3_bucket.as_deref(),
                Some("backup-bucket")
            );
            assert_eq!(
                cfg.pgbackrest_repo2_s3_endpoint.as_deref(),
                Some("s3.example.com")
            );
            assert_eq!(cfg.pgbackrest_repo2_s3_region.as_deref(), Some("us-west-2"));
            assert_eq!(cfg.pgbackrest_repo2_s3_key.as_deref(), Some("my_s3_key"));
            assert_eq!(
                cfg.pgbackrest_repo2_s3_key_secret.as_deref(),
                Some("repo2_secret")
            );
            assert_eq!(
                cfg.pgbackrest_repo2_cipher_pass.as_deref(),
                Some("repo2_pass")
            );
            assert_eq!(
                cfg.pgbackrest_repo2_cipher_type,
                Some(CipherType::Aes256Cbc)
            );
            assert_eq!(cfg.pgbackrest_repo2_retention_full, Some(4));
            assert_eq!(cfg.pgbackrest_repo2_retention_archive, Some(4));
            assert_eq!(cfg.pgbackrest_repo2_retention_diff, Some(14));
            assert_eq!(cfg.pgbackrest_restore_repo, Some(2));
        });
    }

    #[test]
    fn test_invalid_restore_repo_is_error() {
        let vars: HashMap<&str, &str> = [("PGBACKREST_RESTORE_REPO", "3")].into();
        with_env(vars, || {
            assert!(Config::from_env().is_err());
        });
    }
}
