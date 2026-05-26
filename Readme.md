<h1 align="center">
  <br>
  Auto-pgBackRest
  <br>
</h1>

<h4 align="center">A PostgreSQL Docker image with automated pgBackRest backups and zero-touch restores.</h4>

<p align="center">
  <a href="#features">Features</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#how-it-works">How It Works</a> •
  <a href="#configuration">Configuration</a> •
  <a href="#deployment-examples">Deployment</a> •
  <a href="#disaster-recovery">Disaster Recovery</a>
</p>

---

## Overview

This is a custom PostgreSQL image designed exclusively for standalone Docker and Docker Compose environments. It integrates **PostgreSQL**, **pgBackRest**, and **Supercronic** into a single container. 

The entrypoint automatically handles stanza initialization on first boot, runs scheduled backups in the background, and will automatically restore from existing backups if the database data directory is destroyed.

> [!NOTE]
> This image is designed for single-node deployments. It is not an active-active clustering or high-availability solution.

## Features

* **Zero-Touch Auto-Restore**: If the container starts with an empty database volume but detects an existing backup repository (local or S3), it restores the data before starting PostgreSQL.
* **Automated Initialization**: On first boot, it waits for PostgreSQL to start, creates the pgBackRest `production` stanza, and triggers a baseline full backup.
* **Built-in Cron**: Uses `supercronic` as a non-root daemon to handle backup schedules.
* **Fail-Safes**: If a restore or initial backup fails, the container exits with code `1` (`SIGTERM`) to prevent silent data corruption or accidental overwrites.
* **Secure Defaults**: Configures self-signed TLS/SSL, enables WAL archiving, and manages volume permissions automatically.
* **Repository Encryption**: Natively supports AES-256-CBC encryption for backups.

---

## Architecture

```mermaid
graph TD
    subgraph Docker Container
        TINI[tini PID 1]
        
        TINI --> EP[entrypoint.sh]
        
        EP --> SC[Supercronic Daemon]
        EP --> PG[PostgreSQL Daemon]
        
        SC -->|Cron triggers| PGB[pgBackRest]
        PG -->|WAL archiving| PGB
    end
    
    PGB <-->|Push/Pull| VOL_BACKUP[(pgbackrest Volume or S3)]
    PG <-->|Read/Write| VOL_DATA[(pgdata Volume)]
```

## How It Works

### The Startup Sequence

```mermaid
flowchart TD
    Start([Container Start]) --> CheckPG{Is PGDATA empty?}
    
    CheckPG -- No --> StartPG[Start PostgreSQL]
    
    CheckPG -- Yes --> CheckRepo{Does 'pgbackrest info' find backups?}
    
    CheckRepo -- Yes --> Restore[Execute: pgbackrest restore --delta]
    Restore --> StartPG
    
    CheckRepo -- "No (Empty or Missing Stanza)" --> CheckValid{Is Repo Accessible?}
    CheckValid -- No --> Crash[CRASH: exit 1 to prevent data loss]
    CheckValid -- Yes --> InitDB[InitDB: Fresh Database]
    
    InitDB --> Conf[Auto-Configure postgresql.conf]
    Conf --> StartPG
    
    StartPG --> BGWait[Background: Wait for PG to accept connections]
    BGWait --> CheckStanza{Does Stanza Exist?}
    CheckStanza -- No --> CreateStanza[stanza-create]
    CreateStanza -- Success --> InitBackup[Trigger Initial Full Backup]
    InitBackup -- Success --> Ready([Container Ready])
    InitBackup -- Fail --> Crash2[CRASH: kill -TERM 1]
    CreateStanza -- Fail --> Crash2
    CheckStanza -- Yes --> Ready
```

### Automatic Restore Workflow

If your database volume (`PGDATA`) is destroyed but your backup repository survives (local or S3):
1. The entrypoint detects the empty `PGDATA`.
2. It queries pgBackRest and detects the existing backups.
3. It runs `pgbackrest restore --delta`.
4. PostgreSQL boots and recovers the remaining WAL logs to bring the database back to the exact moment it crashed.

### Backup Lifecycle

By default, Supercronic executes:
* **Full Backups**: Sunday at 01:00.
* **Differential Backups**: Monday–Saturday at 01:00.
* **Incremental Backups**: Every hour between 02:00 and 23:00.

---

## Configuration

### Environment Variables

| Variable | Required | Default Value | Description |
|---|---|---|---|
| `POSTGRES_USER` | Yes | `postgres` | PostgreSQL superuser name. |
| `POSTGRES_PASSWORD` | Yes | *None* | PostgreSQL superuser password. |
| `POSTGRES_DB` | No | `postgres` | Default database name to create on init. |
| `PGBACKREST_REPO1_CIPHER_PASS` | No | *None* | Enables AES-256-CBC encryption for backups natively. |
| `PGBACKREST_REPO1_RETENTION_FULL` | No | `2` | Number of full backups to retain. |
| `PGBACKREST_REPO1_RETENTION_ARCHIVE` | No | `2` | Number of archive backups to retain. |
| `NOTIFICATION_URL` | No | *None* | Shoutrrr URL for backup alerts. See [supported services](https://shoutrrr.nickfedor.com/latest/services/overview). |
| `INSTANCE_NAME` | No | `postgres` | Name of the database instance used in notifications. |
| `TZ` | No | `UTC` | Timezone for cron schedules (e.g. `America/New_York`). |
| `CRONFILE` | No | `/etc/pgbackrest/cronjob` | Path to a custom schedule file. |
| `PGDATA` | No | `/var/lib/postgresql/17/data` | Path to the database data directory. |
| `PGBACK_DATA` | No | `/var/lib/pgbackrest` | Path to the local backup repository directory. |

---

## Deployment Examples

### Local Storage Example

```yaml
version: '3.8'

services:
  postgres:
    image: ghcr.io/your-org/autopgbackrest:17.10
    container_name: production_db
    restart: unless-stopped
    environment:
      - POSTGRES_USER=admin
      - POSTGRES_PASSWORD=super_secure_db_password
      - POSTGRES_DB=app_database
      - PGBACKREST_REPO1_CIPHER_PASS=super_secure_encryption_passphrase
    volumes:
      - pgdata:/var/lib/postgresql/17/data
      - pgbackrest:/var/lib/pgbackrest
    ports:
      - "5432:5432"
    init: true

volumes:
  pgdata:
  pgbackrest:
```

### S3 Storage Example

You can bypass local volume storage entirely and push backups directly to an object storage bucket (AWS S3, Cloudflare R2, MinIO, Google Cloud Storage) by passing standard pgBackRest environment variables.

```yaml
version: '3.8'

services:
  postgres:
    image: ghcr.io/your-org/autopgbackrest:17.10
    container_name: production_db
    restart: unless-stopped
    environment:
      - POSTGRES_USER=admin
      - POSTGRES_PASSWORD=super_secure_db_password
      - PGBACKREST_REPO1_CIPHER_PASS=super_secure_encryption_passphrase
      
      # Use S3 instead of local disk
      - PGBACKREST_REPO1_TYPE=s3
      - PGBACKREST_REPO1_PATH=/production-db-backups
      
      # S3 Credentials
      - PGBACKREST_REPO1_S3_BUCKET=my-database-backups
      - PGBACKREST_REPO1_S3_REGION=us-east-1
      - PGBACKREST_REPO1_S3_ENDPOINT=s3.amazonaws.com
      - PGBACKREST_REPO1_S3_KEY=AKIAIOSFODNN7EXAMPLE
      - PGBACKREST_REPO1_S3_KEY_SECRET=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY
    volumes:
      - pgdata:/var/lib/postgresql/17/data
      # No pgbackrest volume needed!
    ports:
      - "5432:5432"
    init: true

volumes:
  pgdata:
```

### Customizing Backup Schedules

If the default schedule does not suit your needs, you can mount your own custom `cronjob` file.

1. Create a `custom-cron` file:
```crontab
0 2 * * * pgbackrest --stanza=production backup --repo=1 --type=full
*/15 * * * * pgbackrest --stanza=production backup --repo=1 --type=incr
```

2. Mount it in your `docker-compose.yml`:
```yaml
    volumes:
      - ./custom-cron:/etc/pgbackrest/custom-cron
    environment:
      - CRONFILE=/etc/pgbackrest/custom-cron
```

---

## Disaster Recovery Operations

### Migration to New Host

If you need to move the database to a new server, or your original database volume was deleted:

1. Attach the surviving `pgbackrest` volume (or provide your S3 credentials) to the new host.
2. Start the container: `docker-compose up -d`.
3. The container will automatically detect the empty `PGDATA`, scan the backups, perform a restore, and start PostgreSQL.

### Point In Time Recovery (PITR)

If you need to roll back the database to a specific time:

1. Stop the container: `docker stop production_db`
2. Wipe the current data directory (Warning: Destructive!): `docker run --rm -v pgdata:/data alpine rm -rf /data/*`
3. Edit your `docker-compose.yml` to override the command and inject the PITR target:
```yaml
    command: >
      bash -c "gosu postgres pgbackrest --stanza=production --type=time --target='2026-05-25 14:04:00' restore && exec /usr/local/bin/docker-entrypoint.sh postgres"
```
4. Start the container: `docker-compose up -d`
5. Once restored, remove the `command` override and restart the container normally.
