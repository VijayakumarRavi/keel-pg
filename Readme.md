<p align="center">
  <img src="./assets/logo.png" alt="Keel-PG Logo" width="480">
</p>

<h1 align="center">
  Keel-PG
</h1>

<h4 align="center">Resilient, self-healing PostgreSQL Docker image with automated pgBackRest backups, zero-touch recovery, and embedded Rust supervisor.</h4>

<p align="center">
  <a href="#overview">Overview</a> •
  <a href="#features">Features</a> •
  <a href="#quickstart">Quickstart</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#how-it-works">How It Works</a> •
  <a href="#configuration-reference">Configuration</a> •
  <a href="#storage--volumes">Volumes</a> •
  <a href="#notifications">Notifications</a> •
  <a href="#observability">Observability</a> •
  <a href="#deployment-examples">Deployment</a> •
  <a href="#disaster-recovery">Disaster Recovery</a> •
  <a href="#development">Development</a>
</p>

---

## Overview

**Keel-PG** brings the automated backup and restore experience of Kubernetes operators (such as the Crunchy Data PostgreSQL Operator) directly to standalone **Docker and Docker Compose** environments.

Keel-PG uses a single **Rust operator**. It supervises the PostgreSQL daemon, coordinates pgBackRest operations, runs an embedded cron scheduler, delivers multi-platform notifications via **Mercurio** (Apprise-compatible), and exposes Prometheus metrics and health probes.

See the [seven-phase change list, features and operations guide](docs/reliability.md) and [example Prometheus alerts](docs/alerts.yml).

> [!NOTE]
> This image is designed for single-node containerized deployments. It is 100% compatible with upstream `postgres` Docker image arguments, environment variables, and Docker secrets.

---

## Features

* **Zero-Touch Auto-Restore**: If the database volume (`PGDATA`) is empty but a backup repository exists (local volume, AWS S3, Cloudflare R2, MinIO, Google Cloud Storage, or Azure Blob), the operator automatically performs a delta restore before starting PostgreSQL.
* **Fail-Safe Data Protection**: Never silently overwrites existing backup history. If the repository is corrupt, inaccessible, or belongs to another stanza, the container halts loudly with a fatal exit code to protect your historical data.
* **Automated Cluster Bootstrapping**: On a fresh start (empty data directory and empty repository), it initializes PostgreSQL, generates TLS certificates, creates the pgBackRest `production` stanza, and triggers a baseline full backup.
* **Embedded Rust Cron Scheduler**: Schedules full, differential, and incremental backups without external cron utilities or background Python/Go runtimes. Supports live hot-reloading of schedule files without container restart.
* **Multi-Service Notifications via Mercurio**: Natively integrates [Mercurio](https://alphajack.github.io/mercurio/) for notifications across 150+ services (Discord, Telegram, Slack, Ntfy, Webhooks, Email/SMTP, etc.) with zero external runtime dependencies.
* **Production Observability**: Built-in HTTP server on port `9000` exposing `/healthz` (liveness probe), `/readyz` (wire-protocol `SELECT 1;` readiness probe), and `/metrics` (Prometheus metrics for backup age, size, status, and Postgres stats).
* **Robust Process Supervision**: Tini runs as PID 1 and reaps orphaned processes. Keel forwards `SIGTERM`, `SIGINT`, and `SIGHUP` and monitors PostgreSQL.
* **100% Upstream Compatible**: Works as a drop-in replacement for the official `postgres` Docker image. Supports all official Postgres environment variables, initialization hooks, and configuration arguments.

---

## Quickstart

Start a production-ready PostgreSQL instance with automated backups using Docker Compose:

```bash
# 1. Clone the repository
git clone https://git.vjlab.dev/vijay/keel-pg.git
cd keel-pg

# 2. Copy the sample environment file and configure your credentials
cp .env.example .env

# 3. Launch the container
docker compose up -d

# 4. Check status & logs
docker compose ps
docker compose logs -f db

# 5. Verify database readiness and Prometheus metrics
curl -sf http://127.0.0.1:9000/readyz
curl -sf http://127.0.0.1:9000/metrics
```

---

## Architecture

```mermaid
flowchart TD
    subgraph Container ["Docker Container (Tini as PID 1)"]
        subgraph Operator ["Rust Operator (keel)"]
            SIG["Signal Forwarder (Keel)"]
            STATE["State Machine & Auto-Restore"]
            SCHED["Embedded Cron Scheduler"]
            NOTIFY["Mercurio Notifier (150+ Services)"]
            HTTP["HTTP Server (:9000)"]
        end

        PG["PostgreSQL Daemon (Child)"]
        PGB["pgBackRest CLI (setpriv as postgres)"]
    end

    STATE -->|"Pre-flight restore"| PGB
    SCHED -->|"Scheduled backup"| PGB
    PG -->|"archive_command (WAL)"| PGB
    SIG -->|"Signal forwarding"| PG
    NOTIFY -->|"Alerts"| EXT_NOTIFY["Discord / Slack / Telegram / Ntfy / Webhook"]
    HTTP -->|"/metrics & /healthz"| PROM["Prometheus / Docker Healthcheck"]
    PGB <-->|"Push / Pull"| REPO[("Backup Repository (Local Disk or S3/GCS/R2)")]
    PG <-->|"Read / Write"| DATA[("Postgres Data Directory (PGDATA)")]
```

---

## How It Works

### Startup State Machine

On container start, the Rust operator inspects the state of both the PostgreSQL data directory (`PGDATA`) and the pgBackRest repository to select one of four deterministic execution paths:

```mermaid
flowchart TD
    Start([Container Starts]) --> Inspect[Inspect PGDATA & Backup Repository]

    Inspect --> StateCheck{Repository & Data State}

    StateCheck -- "PGDATA empty + Repo has backups" --> Restore[Execute: pgbackrest restore --delta]
    Restore --> CheckRestore{Restore Success?}
    CheckRestore -- No --> CrashCorrupt[FATAL: Exit with error to prevent data overwrite]
    CheckRestore -- Yes --> StartPG[Launch PostgreSQL]

    StateCheck -- "Interrupted restore with backup.manifest" --> Restore
    StateCheck -- "PGDATA populated and validated" --> StartPG
    StateCheck -- "Invalid pg_control without restore marker" --> CrashCorrupt
    StartPG --> ValidateStanza[Validate & Check Stanza in Background]

    StateCheck -- "PGDATA empty + Repo empty" --> FreshInit[Delegate to upstream initdb & Start PG]
    FreshInit --> InitStanza[Background: Create Stanza & Run Initial Full Backup]
    InitStanza --> NotifyReady[Send Notification & Enter Steady State]

    StateCheck -- "PGDATA empty + Repo corrupt/mismatched" --> CrashLoud[FATAL: Crash loop to protect historical data]
```

### Automatic Restore Workflow

If your database volume (`PGDATA`) is destroyed or container is reprovisioned, but the backup repository survives:
1. The operator detects that `PGDATA` is missing or empty.
2. It queries pgBackRest (`pgbackrest info --output=json`) to verify the backup repository and stanza state.
3. It runs `pgbackrest --stanza=production restore --delta`.
4. PostgreSQL starts and performs crash recovery up to the latest archived WAL segment.
5. Once healthy, the scheduler resumes normal operations and dispatches a success notification.

---

## Configuration Reference

All settings can be configured via environment variables in `docker-compose.yaml` or a `.env` file.

### 1. PostgreSQL Database Configuration

| Variable | Default | Description |
|---|---|---|
| `POSTGRES_USER` / `PGUSER` | `postgres` | Superuser username for database administration. |
| `POSTGRES_PASSWORD` | *None* | Superuser password (required unless `POSTGRES_HOST_AUTH_METHOD=trust`). |
| `POSTGRES_PASSWORD_FILE` | *None* | Path to a file containing the password (for Docker Secrets, e.g. `/run/secrets/db_password`). |
| `POSTGRES_DB` | Same as `POSTGRES_USER` | Default database name created during cluster initialization. |
| `PGPORT` | `5432` | TCP port on which PostgreSQL listens. |
| `PGDATA` | `/var/lib/postgresql/${PG_MAJOR}/data` | Filesystem path for PostgreSQL data files. |
| `POSTGRES_INITDB_ARGS` | *None* | Extra flags passed to `initdb` (e.g. `--data-checksums`, `--encoding=UTF8`). |
| `POSTGRES_INITDB_WALDIR` | *None* | Custom directory for write-ahead logs during initialization. |
| `POSTGRES_HOST_AUTH_METHOD` | *None* | Authentication method for host connections (e.g. `scram-sha-256`, `trust`). |

> [!TIP]
> **Docker Secrets:** Rather than passing plaintext passwords in environment variables, define `POSTGRES_PASSWORD_FILE: /run/secrets/pg_pass` with Docker Compose secrets. The operator reads and trims the secret file automatically.

### 2. pgBackRest Core & Retention Configuration

| Variable | Default | Description |
|---|---|---|
| `PGBACKREST_STANZA` | `production` | Name of the pgBackRest stanza associated with the cluster. |
| `PGBACK_DATA` | `/var/lib/pgbackrest` | Base local repository path used by the operator for discovery. |
| `PGBACKREST_REPO1_TYPE` | `posix` | Repository storage type: `posix`, `s3`, `gcs`, or `azure`. |
| `PGBACKREST_REPO1_PATH` | `/var/lib/pgbackrest` | Path within the repository (local directory or object storage prefix). |
| `PGBACKREST_REPO1_RETENTION_FULL` | `2` | Number of full backups to retain before expiration. |
| `PGBACKREST_REPO1_RETENTION_DIFF` | *None* | Number of differential backups to retain. |
| `PGBACKREST_REPO1_RETENTION_ARCHIVE` | `2` | Number of backup generations for which WAL archives are retained. |
| `PGBACKREST_PROCESS_MAX` | `1` | Max worker processes for compression, checksums, and transfers. Recommended: `2`–`4`. |
| `PGBACKREST_COMPRESS_TYPE` | `lz4` (or `zst`) | Compression algorithm: `lz4`, `zst`, `gz`, `bz2`, or `none`. |
| `PGBACKREST_COMPRESS_LEVEL` | *Default* | Compression level integer (e.g. `1`–`9` for gzip/zstd). |

### 3. Backup Encryption (At-Rest Security)

Keel-PG supports transparent repository encryption using AES-256:

| Variable | Default | Description |
|---|---|---|
| `PGBACKREST_REPO1_CIPHER_PASS` | *None* | Passphrase used to generate the encryption key. |
| `PGBACKREST_REPO1_CIPHER_PASS_FILE` | *None* | Path to a file containing the encryption passphrase (for Docker Secrets). |
| `PGBACKREST_REPO1_CIPHER_TYPE` | `aes-256-cbc` *(auto)* | Cipher type (`none` or `aes-256-cbc`). Auto-set to `aes-256-cbc` if pass is provided. |

```yaml
environment:
  PGBACKREST_REPO1_CIPHER_PASS_FILE: "/run/secrets/pgbackrest_cipher"
secrets:
  - pgbackrest_cipher
```

### 4. Cloud Object Storage (S3 / Cloudflare R2 / MinIO / GCS / Azure)

When using remote object storage, backups stream off-host directly to the cloud without using local backup disk:

#### AWS S3 / Cloudflare R2 / MinIO / Wasabi (`PGBACKREST_REPO1_TYPE=s3`)

| Variable | Example | Description |
|---|---|---|
| `PGBACKREST_REPO1_S3_BUCKET` | `my-postgres-backups` | S3 bucket name. |
| `PGBACKREST_REPO1_S3_ENDPOINT` | `s3.us-east-1.amazonaws.com` | Endpoint host (omit `https://`). For R2: `<account_id>.r2.cloudflarestorage.com`. |
| `PGBACKREST_REPO1_S3_REGION` | `us-east-1` | S3 region (use `auto` for Cloudflare R2, or fallback from `AWS_DEFAULT_REGION`). |
| `PGBACKREST_REPO1_S3_KEY` | `AKIAIOSFODNN7EXAMPLE` | S3 Access Key ID (or fallback from `AWS_ACCESS_KEY_ID`). |
| `PGBACKREST_REPO1_S3_KEY_SECRET` | `wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY` | S3 Secret Access Key (or fallback from `AWS_SECRET_ACCESS_KEY`). |
| `PGBACKREST_REPO1_S3_KEY_SECRET_FILE` | `/run/secrets/s3_secret` | Path to file with S3 secret key (for Docker Secrets). |
| `PGBACKREST_REPO1_S3_TOKEN` | *SessionToken* | S3 Session Token (or fallback from `AWS_SESSION_TOKEN`). |
| `PGBACKREST_REPO1_S3_URI_STYLE` | `host` | URI addressing style (`host` for AWS/R2; use `path` for MinIO/Ceph). |
| `PGBACKREST_REPO1_S3_VERIFY_TLS` | `y` | Whether to verify SSL/TLS certificates (`y` or `n`). |

#### Google Cloud Storage (`PGBACKREST_REPO1_TYPE=gcs`)

| Variable | Example | Description |
|---|---|---|
| `PGBACKREST_REPO1_GCS_BUCKET` | `my-gcs-backups` | GCS bucket name. |
| `PGBACKREST_REPO1_GCS_KEY` | `/run/secrets/gcs-sa.json` | Path to Google Cloud Service Account JSON key. |

#### Azure Blob Storage (`PGBACKREST_REPO1_TYPE=azure`)

| Variable | Example | Description |
|---|---|---|
| `PGBACKREST_REPO1_AZURE_CONTAINER` | `backups-container` | Azure Blob container name. |
| `PGBACKREST_REPO1_AZURE_ACCOUNT` | `mystorageaccount` | Azure Storage Account name. |
| `PGBACKREST_REPO1_AZURE_KEY` | `base64_storage_key` | Azure Storage Account primary access key. |

### 5. Point-In-Time Recovery (PITR) Variables

| Variable | Default | Description |
|---|---|---|
| `PGBACKREST_RESTORE_TARGET` | *None* | Recovery target value: timestamp (`2026-11-12 14:30:00`), LSN (`0/16B3748`), or named PostgreSQL restore point (`before_import`). |
| `PGBACKREST_RESTORE_TYPE` | `time` | Use `time`, `lsn` or `name` with a target. Use `immediate` alone. Leave both unset for latest recovery. |

### 6. Notifications & Alerting (Mercurio 150+)

| Variable | Default | Description |
|---|---|---|
| `NOTIFICATION_URL` | *None* | Comma or newline separated list of Mercurio / Apprise URLs. |
| `INSTANCE_NAME` | `postgres` | Cluster label displayed in alert titles and Prometheus metrics. |
| `NOTIFICATION_RETRIES` | `3` | Max retry attempts for notification HTTP deliveries. |

### 7. Operator HTTP Server, Probes & Tuning

| Variable | Default | Description |
|---|---|---|
| `HTTP_LISTEN_ADDR` | `0.0.0.0:9000` | Socket address for the `/healthz`, `/readyz`, and `/metrics` server. |
| `CRONFILE` | `/etc/pgbackrest/cronjob` | Path to crontab backup schedule file (hot-reloaded automatically). |
| `PG_READINESS_TIMEOUT_SECS` | `120` | Max seconds to wait for PostgreSQL to answer wire probes during startup. |
| `PG_RECOVERY_TIMEOUT_SECS` | `3600` | Recovery startup and WAL replay waits, in seconds per stage. |
| `KEEL_RECONCILE_SECS` | `900` | Interval between repository metadata checks. See [command deadlines](docs/reliability.md#timeouts). |
| `PG_READINESS_POLL_INTERVAL_MS` | `2000` | Polling frequency in milliseconds when testing connection during boot. |
| `RUST_LOG` | `info` | Operator logging filter (`error`, `warn`, `info`, `debug`, `trace`). |

---

## Storage & Volumes

Use Docker-managed volumes for PostgreSQL and the local backup repository on Docker Desktop for macOS. Restore tests reported checksum failures with host bind mounts. The same backups restored successfully on Linux storage.

Monitor free space in `pg_wal` during archive outages. New configurations leave the WAL queue uncapped to preserve recovery continuity. For existing configurations, review `archive-push-queue-max` in `pgbackrest.conf`.

| Mount Path | Volume Name | Description |
|---|---|---|
| `/var/lib/postgresql/18/data` | `pgdata` | **Required.** Persistent database cluster data (`$PGDATA`). |
| `/var/lib/pgbackrest` | `pgbackrest` | **Required (for POSIX).** Local backup repository containing WAL archives and backup sets. (Not required if using S3/GCS/Azure). |
| `/etc/pgbackrest/cronjob` | *Host file mount* | **Optional.** Custom crontab schedule file. Watched for live hot-reloading. |

---

## Notifications

Keel-PG embeds the [Mercurio](https://alphajack.github.io/mercurio/) library, giving you Apprise-compatible URL notifications across 150+ services with zero external CLI or Python dependencies.

Configure `NOTIFICATION_URL` with one or multiple URLs:

### Supported Provider Examples

| Service | Format | Example |
|---|---|---|
| **Discord** | `discord://webhook_id/webhook_token` | `discord://123456789/abcdefghijklmnopqrstuvwxyz` |
| **Telegram** | `telegram://bot_token@chat_id` | `telegram://123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11@987654321` |
| **Slack** | `slack://tokenA/tokenB/tokenC` | `slack://T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX` |
| **Ntfy** | `ntfy://topic` | `ntfy://my-homelab-postgres-backups` |
| **Pushover** | `pover://user_key@token` | `pover://uQiRzpo4DXghDmr9QNmOxxGuARbdPack@azGDORePK8gMaC0QOYAMyEEuzJnyUi` |
| **Generic Webhook** | `json://host/path` | `json://webhook.example.com/alerts/postgres` |
| **Email (SMTP)** | `mailto://user:pass@smtp.host:port?to=dest` | `mailto://alerts:secret@smtp.mailgun.org:587?to=dba@example.com` |
| **Matrix** | `matrix://user:pass@homeserver/#room` | `matrix://alertbot:secret@matrix.org/#backups:matrix.org` |
| **Mattermost** | `mattermost://host/token` | `mattermost://mattermost.example.com/xxxxxxxxx` |
| **Gotify** | `gotify://host/token` | `gotify://gotify.example.com/AppToken123` |

Multiple URLs can be specified separated by commas:
```env
NOTIFICATION_URL=discord://12345/token,ntfy://db-alerts,json://monitoring.internal/webhook
```

---

## Observability

### Health & Readiness Probes (Zero False Positives)

The operator serves dedicated endpoints on port `9000` designed to eliminate false positives in Docker Compose and orchestrators:

| Endpoint | Purpose | Status When Healthy | Status When Initializing / Down / Shutting Down |
|---|---|---|---|
| `/healthz` | **Liveness Probe** (Docker `HEALTHCHECK`) | `200 ok` (postmaster accepting connections) | `503 initializing` during restore/initdb, `503` when postgres dead/rejecting or container stopping |
| `/readyz` | **Readiness Probe** (Traffic routing) | `200 ready` (verified via live `SELECT 1;` query) | `503 preflight in progress`, `503 initial setup in progress`, `503 postgres not ready`, `503 shutting down` |
| `/metrics` | **Prometheus Metrics** | `200` (text exposition format) | `500` if metric gathering fails |

#### Zero False Positives Design:
- **No Early Readiness:** `/readyz` returns `503` throughout pre-flight, restore, `initdb`, stanza creation, and the initial full backup. It only flips to `200 ready` after executing an actual `SELECT 1;` query through the PostgreSQL wire protocol.
- **Safe Docker Bootstrapping:** `/healthz` returns `503 initializing` during cold-start restore or `initdb` (preventing dependent services with `condition: service_healthy` from connecting before the database is ready).
- **Graceful Shutdown:** Both `/healthz` and `/readyz` immediately return `503 shutting down` as soon as SIGTERM/SIGINT is received, disconnecting traffic before PostgreSQL begins flushing and checkpointing.

```bash
# Check liveness
curl -sf http://127.0.0.1:9000/healthz

# Check readiness (query execution)
curl -sf http://127.0.0.1:9000/readyz
```

### Prometheus Metrics (`/metrics`)

Exposes standard Prometheus metrics on port `9000`:

```bash
curl http://127.0.0.1:9000/metrics
```

Key metrics exported:
- `pgbackrest_last_backup_age_seconds{type="full|diff|incr"}`: Seconds since the last successful backup completed.
- `pgbackrest_last_backup_duration_seconds{type="full|diff|incr"}`: Duration in seconds of the last completed backup.
- `pgbackrest_backup_size_bytes{type="full|diff|incr"}`: Compressed repository size in bytes.
- `pgbackrest_database_size_bytes{type="full|diff|incr"}`: Original database size in bytes at the time of backup.
- `pgbackrest_wal_archived_total{stanza="..."}`: Count of successfully archived WAL segments.
- `pgbackrest_wal_archive_failed_total{stanza="..."}`: Count of failed WAL archiving attempts.
- `pgbackrest_backup_runs_total{type="full|diff|incr",result="success|failure"}`: Total backup runs counter.
- `postgres_is_in_recovery`: Whether PostgreSQL is in recovery/standby mode (`1`) or primary mode (`0`).
- `postgres_active_connections`: Number of active client connections to PostgreSQL.

---

## Deployment Examples

### 1. Production Docker Compose (Local Storage)

Save as [`docker-compose.yaml`](docker-compose.yaml):

```yaml
services:
  db:
    image: git.vjlab.dev/vijay/keel-pg:18.7
    container_name: production_db
    restart: unless-stopped
    stop_signal: SIGTERM
    stop_grace_period: 60s
    shm_size: 256mb

    environment:
      POSTGRES_USER: admin
      POSTGRES_PASSWORD: super_secure_db_password
      POSTGRES_DB: app_database
      PGBACKREST_REPO1_CIPHER_PASS: top_secret_backup_encryption_key
      NOTIFICATION_URL: "ntfy://production-pg-backups"
      INSTANCE_NAME: production-db

    volumes:
      - pgdata:/var/lib/postgresql/18/data
      - pgbackrest:/var/lib/pgbackrest

    ports:
      - "5432:5432"
      - "9000:9000"

    healthcheck:
      test: ["CMD", "curl", "-sf", "http://127.0.0.1:9000/healthz"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 60s

volumes:
  pgdata:
  pgbackrest:
```

### 2. S3 / Cloudflare R2 / MinIO Deployment (Zero Local Backup Disk)

Backups stream directly to AWS S3, Cloudflare R2, MinIO, or Wasabi without consuming local disk space:

```yaml
services:
  db:
    image: git.vjlab.dev/vijay/keel-pg:18.7
    container_name: production_db
    restart: unless-stopped
    stop_signal: SIGTERM
    stop_grace_period: 60s
    shm_size: 256mb

    environment:
      POSTGRES_USER: admin
      POSTGRES_PASSWORD: super_secure_db_password
      POSTGRES_DB: app_database
      PGBACKREST_REPO1_CIPHER_PASS: top_secret_backup_encryption_key

      # S3 / Object Storage Configuration
      PGBACKREST_REPO1_TYPE: s3
      PGBACKREST_REPO1_PATH: /backups/production
      PGBACKREST_REPO1_S3_BUCKET: my-company-postgres-backups
      PGBACKREST_REPO1_S3_REGION: us-east-1
      PGBACKREST_REPO1_S3_ENDPOINT: s3.amazonaws.com
      PGBACKREST_REPO1_S3_KEY: AKIAIOSFODNN7EXAMPLE
      PGBACKREST_REPO1_S3_KEY_SECRET: wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY

      # Notifications
      NOTIFICATION_URL: "discord://webhook_id/webhook_token"
      INSTANCE_NAME: production-s3-db

    volumes:
      - pgdata:/var/lib/postgresql/18/data

    ports:
      - "5432:5432"
      - "9000:9000"

volumes:
  pgdata:
```

### 3. Customizing Backup Schedules with Live Hot-Reloading

The default schedule runs:
* **Full Backup**: Every Sunday at 01:00 UTC
* **Differential Backup**: Monday through Saturday at 01:00 UTC
* **Incremental Backup**: Hourly from 02:00 to 23:00 UTC
* **Repository verification** runs Sunday at 04:30 UTC. Existing cron files are preserved.

To customize the schedule, mount a custom crontab file:

```crontab
# ./custom-cron
0 2 * * * pgbackrest --stanza=production backup --type=full
0 */4 * * * pgbackrest --stanza=production backup --type=incr
```

```yaml
    volumes:
      - ./custom-cron:/etc/pgbackrest/custom-cron:ro
    environment:
      CRONFILE: /etc/pgbackrest/custom-cron
```

The operator monitors the cron file via inotify and reloads schedules dynamically without requiring container restarts.

---

## Disaster Recovery

### Automatic Full Restore
If your container or VM fails:
1. Re-deploy the compose stack pointing to the same backup volume or S3 bucket.
2. The operator recognizes that `PGDATA` is empty, validates the repository, and restores the database automatically.
3. Check the last recovered transaction before reopening traffic. Transactions whose WAL never reached the surviving repository may be lost.

### Point In Time Recovery (PITR)
To rewind the database to an exact historical timestamp:

1. Stop the running database:
   ```bash
   docker compose stop db
   ```
2. Preserve the original volume. In Compose, change the top-level `volumes.pgdata.name` to a **new, empty** volume name such as `keel_pitr_20261112`. Keep the repository, PostgreSQL major version, stanza and encryption key unchanged. Keep application clients disconnected.
3. Set the recovery target environment variables in your Compose service or run one-off:
   ```yaml
   environment:
     PGBACKREST_RESTORE_TYPE: time
     PGBACKREST_RESTORE_TARGET: "2026-11-12 14:04:00"
   ```
4. Start the container normally:
   ```bash
   docker compose up -d db
   ```
   The operator performs the targeted PITR restore, starts PostgreSQL, replays WAL up to the specified target, and flips `/readyz` to `200 ready`. Verify expected rows, remove the temporary PITR variables, and retain the new volume mapping. Never run two writable clusters against one stanza.

---

## Development

### Nix Flake (Recommended)

A `flake.nix` is provided providing a complete reproducible development environment with Rust toolchain, PostgreSQL, pgBackRest, OpenSSL, and build tools:

```bash
# Enter the development shell with all dependencies
nix develop

# Build the operator package directly via Nix
nix build

# Run unit and integration tests inside the Nix environment
nix develop --command cargo test --lib
nix develop --command cargo test --test state_machine_test --test scheduler_test --test schema_test --test config_test

# Run the built binary
./result/bin/keel
```

### Cargo & Docker Workflow

```bash
# Run unit and state machine tests
cargo test --lib

# Run scheduler, schema, and config tests
cargo test --test state_machine_test --test scheduler_test --test schema_test --test config_test

# Run full health & readiness probe tests (requires Docker daemon)
cargo test --test health_test -- --test-threads=1 --nocapture

# Run full data integrity integration tests (requires Docker daemon)
cargo test --test data_integrity_test -- --test-threads=1 --nocapture

# Build local container image
docker build -t keel-pg:test .
```

### Continuous integration on GitHub and Forgejo

Run `just test-all` for native checks, a Docker integration build, SQL and health tests, failure drills and a Garage restore. For the optimized image run `just check test release e2e test-recovery test-s3`.

[GitHub Actions](.github/workflows/ci.yaml) and [Forgejo Actions](.forgejo/workflows/ci.yaml) gate publishing on the same tests and scans. GitHub publishes to GHCR. Forgejo uses your configured registry. See [release and rollback](docs/reliability.md#release-and-rollback).

---

## License

Licensed under the MIT License. See [LICENSE](LICENSE) for details.
