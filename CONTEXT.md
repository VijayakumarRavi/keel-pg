# Autopgbackrest Domain Model & Glossary

## Core Concepts

- **Operator**: The Rust PID-1 supervisor binary (`autopgbackrest`) responsible for container process lifecycle, signal forwarding, pre-flight safety state machine, automatic disaster recovery, cron scheduling, and Prometheus observability.
- **Stanza**: A pgBackRest configuration unit representing a single PostgreSQL database cluster.
- **Dual Repository Architecture**:
  - **Repo 1**: The primary local POSIX storage volume (`/var/lib/pgbackrest`) optimized for low-latency, sub-minute RTO disaster recovery.
  - **Repo 2**: The secondary remote object store (Amazon S3, Cloudflare R2, MinIO, Ceph) providing offsite disaster recovery if the host/VPS is destroyed.
- **Restore Sentinel**: A filesystem flag (`.autopgbackrest_restore_in_progress`) in `$PGDATA` that marks an active restore. If a restore is aborted midway (e.g. OOM kill, reboot), the operator uses this sentinel to detect dirty data and execute `pgbackrest restore --delta` on subsequent boot.
- **Telemetry Cache**: An in-memory, thread-safe cache (`TelemetryCache`) storing the latest backup completion timestamps, compressed repository sizes, original database sizes, and durations per `{backup_type, repo_id}`.
- **Mirrored Backup Schedule**: Backup jobs (full, differential, incremental) scheduled by the embedded cron daemon to execute sequentially across both Repo 1 and Repo 2.
- **WAL Archiver Monitor**: Background monitoring task querying PostgreSQL's `pg_stat_archiver` to track WAL archiving failure deltas and trigger Mercurio notification alerts.
