//! Serde structs for `pgbackrest info --output=json`.
//!
//! The JSON schema comes from the pgBackRest documentation and is reproduced
//! here with only the fields we care about. Unknown fields are silently
//! ignored via `#[serde(deny_unknown_fields)]` being absent.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Top-level array element: one entry per stanza.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StanzaInfo {
    pub name: String,
    pub status: StanzaStatus,
    #[serde(default)]
    pub backup: Vec<BackupInfo>,
    #[serde(default)]
    pub db: Vec<DbInfo>,
    #[serde(default)]
    pub repo: Vec<RepoInfo>,
}

impl StanzaInfo {
    /// Returns `true` if the stanza has at least one usable backup.
    #[must_use]
    pub fn has_backups(&self) -> bool {
        !self.backup.is_empty()
    }

    /// Returns the most recent backup, if any.
    #[must_use]
    pub fn latest_backup(&self) -> Option<&BackupInfo> {
        self.backup.last()
    }
}

/// Stanza-level status code.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StanzaStatus {
    pub code: i32,
    pub message: String,
}

impl StanzaStatus {
    /// Status code 0 = ok; anything else is an error state.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.code == 0
    }

    /// Status code 5 = "no valid backups" (stanza exists but empty).
    #[must_use]
    pub fn is_empty_stanza(&self) -> bool {
        self.code == 5
    }

    /// Status code 6 = "missing stanza path" (stanza never created).
    #[must_use]
    pub fn is_missing(&self) -> bool {
        self.code == 6 || self.code == 1
    }

    /// Returns `true` if the status code represents a benign uninitialized or empty state.
    #[must_use]
    pub fn is_clean_empty(&self) -> bool {
        self.code == 0 || self.code == 1 || self.code == 5 || self.code == 6
    }
}

/// A single backup entry within a stanza.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BackupInfo {
    pub label: String,
    #[serde(rename = "type")]
    pub backup_type: BackupType,
    pub timestamp: BackupTimestamp,
    pub info: BackupInfoSize,
    #[serde(default)]
    pub prior: Option<String>,
    #[serde(default)]
    pub reference: Option<Vec<String>>,
}

/// The backup type discriminant.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupType {
    Full,
    Diff,
    Incr,
}

impl std::fmt::Display for BackupType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackupType::Full => write!(f, "full"),
            BackupType::Diff => write!(f, "diff"),
            BackupType::Incr => write!(f, "incr"),
        }
    }
}

/// Start/stop epoch timestamps for the backup.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BackupTimestamp {
    pub start: i64,
    pub stop: i64,
}

impl BackupTimestamp {
    /// Wall-clock start time.
    #[must_use]
    pub fn start_dt(&self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(self.start, 0)
    }

    /// Wall-clock stop time.
    #[must_use]
    pub fn stop_dt(&self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(self.stop, 0)
    }

    /// Duration of the backup in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> i64 {
        self.stop - self.start
    }

    /// Age of the backup stop time relative to now (seconds since completed).
    #[must_use]
    pub fn age_secs(&self) -> i64 {
        Utc::now().timestamp() - self.stop
    }
}

/// Size metadata for a backup.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BackupInfoSize {
    pub repository: RepoSize,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(rename = "size-delta", default)]
    pub size_delta: Option<i64>,
}

/// Repository-side sizes (after compression).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RepoSize {
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(rename = "size-delta", default)]
    pub size_delta: Option<i64>,
}

/// Database configuration entry associated with a stanza.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DbInfo {
    pub id: u32,
    #[serde(rename = "system-id", alias = "system_id")]
    pub system_id: Option<u64>,
    pub version: Option<String>,
}

/// Repository status entry within a stanza.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RepoInfo {
    pub key: i32,
    #[serde(default)]
    pub cipher: Option<String>,
    #[serde(default)]
    pub status: Option<StanzaStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_INFO_JSON: &str = r#"[
  {
    "backup": [
      {
        "archive": {"start": "000000010000000000000002", "stop": "000000010000000000000002"},
        "backrest": {"format": 5, "version": "2.51"},
        "checksum-page": false,
        "checksum-page-error": [],
        "database": {"id": 1, "repo-key": 1},
        "error": false,
        "info": {
          "delta": 25682944,
          "repository": {"delta": 3137373, "size": 3137373},
          "size": 25682944,
          "size-delta": 25682944
        },
        "label": "20240101-120000F",
        "lsn": {"start": "0/2000028", "stop": "0/2000100"},
        "reference": [],
        "timestamp": {"start": 1704067200, "stop": 1704067260},
        "type": "full"
      }
    ],
    "cipher": "none",
    "db": [{"id": 1, "repo-key": 1, "system-id": 7254562047488212019, "version": "16"}],
    "name": "production",
    "repo": [{"cipher": "none", "key": 1, "status": {"code": 0, "message": "ok"}}],
    "status": {"code": 0, "lock": {"backup": {"held": false}}, "message": "ok"}
  }
]"#;

    #[test]
    fn test_deserialize_stanza_info() {
        let stanzas: Vec<StanzaInfo> =
            serde_json::from_str(SAMPLE_INFO_JSON).expect("must parse sample JSON");
        assert_eq!(stanzas.len(), 1);
        let stanza = &stanzas[0];
        assert_eq!(stanza.name, "production");
        assert!(stanza.status.is_ok());
        assert!(stanza.has_backups());
        let latest = stanza.latest_backup().unwrap();
        assert_eq!(latest.label, "20240101-120000F");
        assert_eq!(latest.backup_type, BackupType::Full);
        assert_eq!(latest.timestamp.duration_secs(), 60);
        assert_eq!(stanza.repo.len(), 1);
        assert_eq!(stanza.repo[0].key, 1);
        assert_eq!(stanza.repo[0].cipher.as_deref(), Some("none"));
    }

    #[test]
    fn test_empty_backup_array() {
        let json = r#"[{"name":"staging","status":{"code":5,"message":"no valid backups"},"backup":[],"db":[]}]"#;
        let stanzas: Vec<StanzaInfo> = serde_json::from_str(json).unwrap();
        assert!(!stanzas[0].has_backups());
        assert!(stanzas[0].status.is_empty_stanza());
    }

    #[test]
    fn test_backup_type_display() {
        assert_eq!(BackupType::Full.to_string(), "full");
        assert_eq!(BackupType::Diff.to_string(), "diff");
        assert_eq!(BackupType::Incr.to_string(), "incr");
    }
}
