# Autopgbackrest

Self-contained PostgreSQL container supervisor for Docker environments that replicates automated backup, restore, and lifecycle management without external orchestrators.

## Language

**Operator**:
The PID-1 supervisor process responsible for managing the container lifecycle, disaster recovery decisions, scheduled tasks, and database health observability.
_Avoid_: Sidecar, daemon, controller, agent

**Stanza**:
A pgBackRest configuration unit representing a single PostgreSQL database cluster and its associated backup sets.
_Avoid_: Cluster, database instance

**Primary Repository**:
The primary local filesystem volume where backups and write-ahead logs are stored for low-latency recovery.
_Avoid_: Local volume, repo1, POSIX storage

**Secondary Repository**:
The offsite object storage location providing geographical disaster recovery and backup redundancy.
_Avoid_: Remote volume, S3 repo, repo2, cloud bucket

**Restore Sentinel**:
A state flag stored in the database directory indicating that a restore operation is currently in flight or was interrupted before completion.
_Avoid_: Lock file, flag file, marker

**Telemetry Cache**:
An in-memory store holding the latest backup completion metadata to decouple Prometheus metrics exposition from active backup operations.
_Avoid_: Metrics buffer, stats cache, telemetry pool

**Engine Probe**:
A consolidated, read-only database query executed to verify database responsiveness, standby status, and write-ahead log archiving progress.
_Avoid_: Health check, ping, heartbeat

**Safety Abort**:
An intentional non-zero container exit triggered when data directory corruption or unreadable backup repositories are detected, preventing accidental overwrite of existing data.
_Avoid_: Crash loop, failure stop, panic

**Scheduler Context**:
The execution context that bundles configuration, active repositories, notification endpoints, and telemetry cache handles for scheduled backup jobs.
_Avoid_: Cron parameters, task bag, options map

## Architectural Decisions (ADRs)

Key architectural trade-offs and structural invariants are recorded under `docs/adr/`:
- [0001: Event-Driven Telemetry Cache](./docs/adr/0001-event-driven-telemetry-cache.md): Replaces subprocess polling with in-memory caching and scrape-time age computation.
- [0002: Restore Sentinel and Safety Aborts](./docs/adr/0002-restore-sentinel-and-safety-aborts.md): Prevents silent data corruption via filesystem sentinels and `pg_controldata` validation.
