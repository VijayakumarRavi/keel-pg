# Keel-PG features and changes

The image combines PostgreSQL, pgBackRest and the Keel Rust operator. It supports a local or S3 primary repository, an optional second repository, encrypted backups, continuous WAL archiving, full, differential and incremental backups, verification, automatic restore and point-in-time recovery. Mercurio delivers notifications. Port 9000 serves health, readiness and Prometheus metrics.

## Seven implementation phases

1. **Recovery and job safety.** Invalid timestamps, LSNs, missing restore points and incompatible immediate targets fail before recovery. Restore success waits for SQL to confirm primary mode and for a successful stanza check. A surviving pgBackRest backup.manifest or legacy sentinel identifies interrupted restores. A damaged control file triggers a safety abort. Tini reaps orphan processes. Timed-out operator commands terminate their process group.
2. **Configuration and startup.** Separate readiness and recovery budgets allow longer WAL replay. The operator atomically replaces its generated pgBackRest configuration on restart. Remove the generated header to manage the file yourself. Headerless files and existing pg_hba.conf rules are preserved. Resolved credentials go to child environments. Use credentials accepted by the TCP authentication rules for probes. Cron edits are debounced. Invalid or empty replacements retain the running schedule.
3. **Release controls.** GitHub and Forgejo gate publication on checks, Docker tests and vulnerability scans. See release instructions below.
4. **Scheduling and retry.** New schedules verify Sunday at 04:30 UTC, between hourly backups. Each repository has its own scheduled attempt. The shared pgBackRest operation lock waits up to 30 minutes for a scheduled job. Delays and skips are counted. Recognized temporary backup failures retry after 1, 5, 15 and 30 minutes. Retry sleeps and notification delivery release the lock. Notification attempts have a 15-second timeout. On restart with existing data, the operator compares the local system identifier with the repository, checks for backup history, and runs at most one missed backup per matching repository, preferring full over differential over incremental. It never creates a stanza for an existing cluster.
5. **Monitoring.** The operator refreshes the cache on backup completion and reconciles it with each repository every 15 minutes by default. Scrapes read cached information. SQL and storage samples track WAL replay, pending archive bytes, oldest pending WAL and free space on the data filesystem. The generated configuration no longer sets a WAL archive queue drop limit. An extended archive outage can fill the data disk.
6. **Recovery drills.** Docker tests cover SQL integrity, incremental chains, readiness, credentials, interrupted recovery, archive outage, damaged control data, wrong and correct encryption keys, a full repository, repeated cron edits, catch-up after downtime and shutdown during a large backup. The Garage drill stops its TLS proxy, checks repository availability and SQL, restores connectivity, then replaces both local volumes and recovers a known row from Garage as the sole repository. It uses a disposable single node, temporary credentials and a self-signed test certificate. Keep TLS verification enabled in production.
7. **Developer workflow.** The integration profile reduces rebuild cost. Release builds retain release optimization. Use the commands below from the repository root.

## Timeouts

All values are positive seconds. Increase the recovery and restore budgets separately for large databases. These limits cover operator commands. PostgreSQL runs its own archive commands.

| Environment variable | Default | Applies to |
| --- | ---: | --- |
| PG_READINESS_TIMEOUT_SECS | 120 | Normal startup |
| PG_RECOVERY_TIMEOUT_SECS | 3600 | Recovery startup and subsequent primary-mode wait, per stage |
| KEEL_INFO_TIMEOUT_SECS | 60 | Repository inspection |
| KEEL_STANZA_CREATE_TIMEOUT_SECS | 120 | Stanza creation |
| KEEL_CHECK_TIMEOUT_SECS | 300 | Stanza check |
| KEEL_BACKUP_TIMEOUT_SECS | 21600 | Each backup |
| KEEL_RESTORE_TIMEOUT_SECS | 43200 | File restore |
| KEEL_VERIFY_TIMEOUT_SECS | 43200 | Verification |
| KEEL_RECONCILE_SECS | 900 | Interval between repository checks |

## Operations

Use /readyz for traffic routing and /healthz for Docker health. A running database can serve SQL while its backup repository is offline. Monitor both. Adapt [Prometheus rules](alerts.yml) to the recovery objective and schedule. The example assumes hourly backups, weekly verification and at least 5 GiB free on the data filesystem.

- Check keel_repo_available and keel_backup_last_success_timestamp_seconds per repository. A failed info request preserves the last known backup time. Check keel_backup_in_progress and keel_backup_consecutive_failures before retrying manually.
- Inspect keel_scheduler_last_run_timestamp_seconds, keel_job_delayed_total, keel_backup_skipped_total and keel_config_reload_success for scheduling problems. Verification time (keel_verify_last_success_timestamp_seconds) and counters reset on restart.
- During an outage inspect keel_wal_pending_bytes, keel_wal_oldest_pending_seconds and keel_disk_available_bytes. Repair archive access or expand storage before WAL fills the disk. Never delete WAL by hand.
- During restore check keel_restore_in_progress and keel_replay_lsn_bytes. The replay position updates once PostgreSQL can answer SQL. This is a byte position, not a completion percentage.

## Local verification

Use Rust with rustfmt and Clippy, just, Python 3, OpenSSL, Docker and Buildx. The Nix development shell provides the local build tools. Docker must be running. Run one suite at a time on a dedicated test daemon. The Rust tests use fixed container names.

| Command | Purpose |
| --- | --- |
| `just check test` | Format check, lint, native tests and release checks |
| `just build` or `just release` | Build integration or optimized keel-pg:test |
| `just e2e` | Mandatory container health and integrity tests |
| `just test-recovery` | Smoke test and failure drills |
| `just test-s3` | Garage S3 outage and restore |
| `just test-all` | Full suite using the integration profile |
| `just clean-test` | Remove labelled drill resources after an interrupted run |

Set KEEL_DRILL_ROWS to change the large table size. The default is one million rows and nightly CI uses ten million. The drills use disposable Docker volumes. Never point them at production.

## Release and rollback

The master push and manual master workflows use the PostgreSQL versions and platforms in [Bake](../docker-bake.hcl). For each version the runner loads each architecture, exercises a backup and restore, produces a CycloneDX SBOM and blocks on fixable high or critical image vulnerabilities. The dependency check scans Cargo.lock. Candidates are pushed by architecture and combined by digest under a version plus commit SHA. Reruns reuse the SHA index. Configure immutable SHA tags in the registry. Moving tags change only after all versions pass.

Both workflows run checks for pull requests to master, matching pushes, manual runs and nightly builds. Only master pushes and manual master runs can publish. The source label and lowercase image path follow the repository on each host.

| Runner | Image destination | Authentication |
| --- | --- | --- |
| [GitHub](../.github/workflows/ci.yaml) | ghcr.io/owner/repository | Built-in GITHUB_TOKEN with packages write permission only in the publish job. Grant the repository access to existing packages. |
| [Forgejo](../.forgejo/workflows/ci.yaml) | ACTIONS_REGISTRY/owner/repository | Set the ACTIONS_REGISTRY variable to a registry host without a URL scheme or path. Set ACTIONS_TOKEN to a package write token for the publishing account. |

Both accept an optional RELEASE_WEBHOOK secret for release status. [Renovate](../.github/workflows/renovate.yaml) runs only on GitHub, Mondays at 04:00 UTC, on changes to renovate.json and by manual dispatch. Set the dry-run input to preview changes. The job uses RENOVATE_TOKEN when available and otherwise uses GITHUB_TOKEN. Enable pull request creation for Actions if using the built-in token. Use a dedicated GitHub token with repository and workflow update permissions for automatic CI on dependency pull requests. RENOVATE_GIT_PRIVATE_KEY is optional for commit signing.

Use an isolated Linux runner labelled ubuntu-latest with Bash, Node, Python 3, OpenSSL, Docker CLI, Buildx and daemon access. Publication also requires permission to install QEMU for non-native builds. Tests use Docker volumes, file copies and in-container probes so the job and daemon can have separate filesystems and networks. Run one job per daemon. Keep pull request jobs isolated from production Docker sockets and credentials.

On promotion failure the script attempts to restore prior digests. New tags have no previous digest. Inspect the job log for manual rollback warnings. For a deployment rollback, pin the last tested image digest for the **same PostgreSQL major version**, preserve both volumes, restart and check /readyz and the repository. Never attach a newer data directory to an older PostgreSQL major.
