# 1. Event-Driven Telemetry Cache for pgBackRest

Date: 2026-11-14

## Status

Accepted

## Context

Previously, the operator polled `pgbackrest info` every 15 seconds in a background loop to update Prometheus backup metrics (`last_backup_age_secs`, `last_backup_duration_secs`, `database_size_bytes`, `backup_size_bytes`). 

This periodic polling suffered from multiple drawbacks:
1. **Unnecessary Subprocess Overhead:** In between scheduled backups, pgBackRest repository data never changes. Running `pgbackrest info` every 15 seconds repeatedly spawned subprocesses, executed filesystem I/O, and parsed JSON without new information.
2. **Cloud API Churn & Latency:** When remote repositories (e.g., S3/R2) are enabled, multi-repo queries execute remote `ListObjectsV2`/`GetObject` requests.
3. **Static vs Dynamic Metric Conflation:** The "age" metric continuously increases with time, whereas backup sizes and durations are immutable until the next backup completes.

## Decision

We replace periodic background `pgbackrest info` subprocess polling with an **in-memory event-driven telemetry cache**:
1. **Boot Initialization:** On startup, after PostgreSQL is ready, query `pgbackrest info` once across configured repositories to populate the initial cache with historical backup metadata.
2. **Event-Driven Invalidation:** Update the in-memory cache when a backup completes (initial full backup in `main.rs`, and cron backup runs in `scheduler.rs`).
3. **Scrape-Time Age Computation:** Store the backup completion epoch timestamp in the cache. At Prometheus scrape time (`GET /metrics`), compute `age_seconds = now - timestamp` dynamically and export both `pgbackrest_last_backup_timestamp_seconds` and `pgbackrest_last_backup_age_seconds` with `{type, repo}` labels.
4. **Decoupled Postgres Engine Monitor:** PostgreSQL engine stats (`pg_stat_archiver`, `active_connections`, `is_in_recovery`) continue in a lightweight SQL-only monitoring loop to detect WAL archiving failures and alert via notifications, without touching pgBackRest subprocesses.

## Consequences

- **Reconciliation:** Recheck each repository every 15 minutes by default (`KEEL_RECONCILE_SECS`) for manual changes and outages. Scrapes never run pgBackRest.
- **Accurate Real-Time Metrics:** Backup age is computed at scrape time from actual completion timestamps.
- **Per-Repository Observability:** Metrics distinguish between Local (Repo 1) and S3 (Repo 2) backup metrics.
