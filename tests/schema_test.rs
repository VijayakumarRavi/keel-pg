//! Unit tests for pgbackrest schema parsing.

use autopgbackrest::pgbackrest::schema::*;

const MULTI_STANZA_JSON: &str = r#"[
  {
    "backup": [
      {
        "archive": {"start": "000000010000000000000002", "stop": "000000010000000000000003"},
        "backrest": {"format": 5, "version": "2.51"},
        "checksum-page": false,
        "checksum-page-error": [],
        "database": {"id": 1, "repo-key": 1},
        "error": false,
        "info": {
          "delta": 25000000,
          "repository": {"delta": 3000000, "size": 3000000},
          "size": 25000000,
          "size-delta": 25000000
        },
        "label": "20240101-010000F",
        "lsn": {"start": "0/2000028", "stop": "0/2000100"},
        "reference": [],
        "timestamp": {"start": 1704063600, "stop": 1704063660},
        "type": "full"
      },
      {
        "archive": {"start": "000000010000000000000004", "stop": "000000010000000000000004"},
        "backrest": {"format": 5, "version": "2.51"},
        "checksum-page": false,
        "checksum-page-error": [],
        "database": {"id": 1, "repo-key": 1},
        "error": false,
        "info": {
          "delta": 500000,
          "repository": {"delta": 60000, "size": 3060000},
          "size": 25500000,
          "size-delta": 500000
        },
        "label": "20240101-010000F_20240101-120000D",
        "lsn": {"start": "0/4000028", "stop": "0/4000100"},
        "reference": ["20240101-010000F"],
        "timestamp": {"start": 1704110400, "stop": 1704110450},
        "type": "diff"
      }
    ],
    "cipher": "none",
    "db": [{"id": 1, "repo-key": 1, "system-id": 7254562047488212019, "version": "16"}],
    "name": "production",
    "repo": [{"cipher": "none", "key": 1, "status": {"code": 0, "message": "ok"}}],
    "status": {"code": 0, "lock": {"backup": {"held": false}}, "message": "ok"}
  },
  {
    "backup": [],
    "cipher": "none",
    "db": [],
    "name": "staging",
    "repo": [{"cipher": "none", "key": 1, "status": {"code": 0, "message": "ok"}}],
    "status": {"code": 5, "lock": {"backup": {"held": false}}, "message": "no valid backups"}
  }
]"#;

#[test]
fn test_parse_multi_stanza_json() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    assert_eq!(stanzas.len(), 2);
}

#[test]
fn test_production_stanza_has_backups() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let prod = stanzas.iter().find(|s| s.name == "production").unwrap();
    assert!(prod.has_backups());
    assert_eq!(prod.backup.len(), 2);
}

#[test]
fn test_staging_stanza_is_empty() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let staging = stanzas.iter().find(|s| s.name == "staging").unwrap();
    assert!(!staging.has_backups());
    assert!(staging.status.is_empty_stanza());
}

#[test]
fn test_latest_backup_is_diff() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let prod = stanzas.iter().find(|s| s.name == "production").unwrap();
    let latest = prod.latest_backup().unwrap();
    assert_eq!(latest.backup_type, BackupType::Diff);
    assert_eq!(latest.label, "20240101-010000F_20240101-120000D");
}

#[test]
fn test_backup_duration() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let prod = stanzas.iter().find(|s| s.name == "production").unwrap();
    let full = &prod.backup[0];
    assert_eq!(full.timestamp.duration_secs(), 60);
}

#[test]
fn test_production_status_is_ok() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let prod = stanzas.iter().find(|s| s.name == "production").unwrap();
    assert!(prod.status.is_ok());
    assert!(!prod.status.is_missing());
}

#[test]
fn test_backup_references() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let prod = stanzas.iter().find(|s| s.name == "production").unwrap();
    let diff = &prod.backup[1];
    assert_eq!(
        diff.reference.as_ref().unwrap(),
        &vec!["20240101-010000F".to_string()]
    );
}

#[test]
fn test_deserialize_full_type() {
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(MULTI_STANZA_JSON).unwrap();
    let full = &stanzas[0].backup[0];
    assert_eq!(full.backup_type, BackupType::Full);
}

#[test]
fn test_null_prior_and_reference_full_backup() {
    let json = r#"[{"name":"production","status":{"code":0,"message":"ok"},"backup":[{"label":"20261112-005610F","type":"full","timestamp":{"start":1794444970,"stop":1794444971},"info":{"repository":{"size":2502635}},"prior":null,"reference":null}]}]"#;
    let stanzas: Vec<StanzaInfo> = serde_json::from_str(json).unwrap();
    assert_eq!(stanzas.len(), 1);
    assert_eq!(stanzas[0].backup.len(), 1);
    assert_eq!(stanzas[0].backup[0].prior, None);
    assert_eq!(stanzas[0].backup[0].reference, None);
}
