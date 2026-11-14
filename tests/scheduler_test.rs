//! Unit tests for the cron scheduler parser (no Docker required).

use autopgbackrest::pgbackrest::schema::BackupType;
use autopgbackrest::scheduler::{parse_cronfile, CronAction};
use std::io::Write;
use tempfile::NamedTempFile;

fn write_cronfile(content: &str) -> NamedTempFile {
    let mut f = NamedTempFile::new().expect("tmp file");
    write!(f, "{}", content).expect("write");
    f
}

#[test]
fn test_parse_standard_shell_format() {
    let f = write_cronfile(
        "0 1 * * 0 /usr/local/bin/run-backup.sh full\n\
         0 1 * * 1-6 /usr/local/bin/run-backup.sh diff\n\
         0 2-23 * * * /usr/local/bin/run-backup.sh incr\n\
         0 4 * * 0 pgbackrest --stanza=production verify\n",
    );
    let entries = parse_cronfile(f.path()).unwrap();
    assert_eq!(
        entries.len(),
        4,
        "all backup and verify lines should be parsed"
    );
    assert_eq!(entries[0].action, CronAction::Backup(BackupType::Full));
    assert_eq!(entries[1].action, CronAction::Backup(BackupType::Diff));
    assert_eq!(entries[2].action, CronAction::Backup(BackupType::Incr));
    assert_eq!(entries[3].action, CronAction::Verify);
    assert_eq!(entries[0].schedule, "0 1 * * 0");
    assert_eq!(entries[3].schedule, "0 4 * * 0");
}

#[test]
fn test_parse_pgbackrest_flag_format() {
    let f = write_cronfile(
        "0 1 * * 0 pgbackrest --stanza=production --type=full backup\n\
         0 1 * * 1-6 pgbackrest --stanza=production --type=diff backup\n\
         0 4 * * 0 pgbackrest --stanza=production verify\n",
    );
    let entries = parse_cronfile(f.path()).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].action, CronAction::Backup(BackupType::Full));
    assert_eq!(entries[1].action, CronAction::Backup(BackupType::Diff));
    assert_eq!(entries[2].action, CronAction::Verify);
}

#[test]
fn test_parse_ignores_comments_and_blanks() {
    let f = write_cronfile(
        "# Full backup on Sunday\n\
         \n\
         0 1 * * 0 run-backup.sh full\n\
         # Diff on weekdays\n\
         0 1 * * 1-6 run-backup.sh diff\n",
    );
    let entries = parse_cronfile(f.path()).unwrap();
    assert_eq!(entries.len(), 2);
}

#[test]
fn test_parse_empty_file_returns_empty() {
    let f = write_cronfile("");
    let entries = parse_cronfile(f.path()).unwrap();
    assert!(entries.is_empty());
}

#[test]
fn test_parse_missing_file_returns_error() {
    let result = parse_cronfile(std::path::Path::new(
        "/tmp/__no_such_cronfile_scheduler_test__",
    ));
    assert!(result.is_err());
}

#[test]
fn test_parse_ignores_non_backup_commands() {
    let f = write_cronfile(
        "0 0 * * * echo hello\n\
         0 1 * * 0 run-backup.sh full\n\
         0 2 * * * some-other-script.sh\n",
    );
    let entries = parse_cronfile(f.path()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action, CronAction::Backup(BackupType::Full));
}

#[test]
fn test_parse_schedule_field_preserved_exactly() {
    let f = write_cronfile("30 4 1,15 * 5 run-backup.sh full\n");
    let entries = parse_cronfile(f.path()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].schedule, "30 4 1,15 * 5");
}

#[tokio::test]
async fn test_build_scheduler_with_telemetry_cache() {
    use autopgbackrest::scheduler::{build_scheduler, SchedulerContext};
    use autopgbackrest::server::TelemetryCache;

    let f = write_cronfile(
        "0 1 * * 0 /usr/local/bin/run-backup.sh full\n\
         0 2 * * * /usr/local/bin/run-backup.sh incr\n",
    );
    let entries = parse_cronfile(f.path()).unwrap();
    let cache = TelemetryCache::new();

    let context = SchedulerContext {
        stanza: "production".to_string(),
        instance_name: "test-instance".to_string(),
        notification_url: None,
        notification_retries: 3,
        configured_repos: vec![1, 2],
        metrics: None,
        cache: Some(cache),
    };

    let sched = build_scheduler(&entries, &context).await;

    assert!(
        sched.is_ok(),
        "build_scheduler should succeed with TelemetryCache"
    );
}

#[tokio::test]
async fn test_build_scheduler_empty_entries() {
    use autopgbackrest::scheduler::{build_scheduler, SchedulerContext};
    use autopgbackrest::server::TelemetryCache;

    let cache = TelemetryCache::new();
    let context = SchedulerContext {
        stanza: "production".to_string(),
        instance_name: "test-instance".to_string(),
        notification_url: None,
        notification_retries: 3,
        configured_repos: vec![1],
        metrics: None,
        cache: Some(cache),
    };
    let sched = build_scheduler(&[], &context).await;

    assert!(sched.is_ok(), "empty entries should succeed and not crash");
}
