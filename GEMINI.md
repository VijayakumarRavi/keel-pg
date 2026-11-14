# Project Context: Keel-PG - Prod-Ready PostgreSQL with Auto-pgBackRest

## The Mission
We are building a custom PostgreSQL container image strictly for **Docker / Docker Compose** environments. The goal is to replicate the automated backup and restore magic of the Crunchy Data Kubernetes operator (auto-backup, auto-restore, init on empty), but entirely self-contained and runs on docker/docker compose.

## Core Architecture
1. **PostgreSQL**: The core database engine.
2. **pgBackRest**: Handles cluster initialization, WAL archiving, and full/incremental backups.
3. **Embedded Backup Scheduler**: An in-process `tokio-cron-scheduler` daemon with inotify hot-reloading for backup crontabs.
4. **The Operator (PID 1 Supervisor)**: The central brain. On container start, it must:
   - Detect if an existing pgBackRest repository/backup exists (local POSIX or remote S3).
   - **If YES:** Automatically execute a restore before starting the PostgreSQL daemon.
   - **If NO:** Initialize a fresh database cluster and configure the primary pgBackRest stanza.
   - Start the embedded cron scheduler in-process to run backup schedules across configured repositories.
   - Start PostgreSQL in the foreground, handling PID 1 signal forwarding properly.

## AI Agent Directives (Rules of Engagement)
- **Target Environment:** Strictly Docker / Docker Compose. Do not suggest Kubernetes manifests, Helm charts, or existing operators. We know Crunchy handles this in K8s; this is specifically for Docker.
- **Production Readiness Focus:** - Security (running as non-root, minimal permissions).
  - Robustness (entrypoint error handling, graceful failures).
  - Concurrency (managing child processes and async runtime without zombie processes).
- **Immutability:** Assume the container is ephemeral. State lives strictly in mounted volumes (PG data directory and Backup repository).
- **Fail-Safes:** The entrypoint must not silently fail. If a restore operation corrupts or fails, the container should crash loop loudly rather than starting an empty database and overwriting history.
- **Zero Warning Suppressions:** Never use shortcuts like `#[allow(...)]`, `@ts-ignore`, or linter silencing flags to bypass compiler or clippy warnings. If a warning triggers, treat it as a design flaw in the code (e.g., data clumps, leaky seams) and refactor the underlying structure.
- **Telemetry Non-Interference:** Telemetry collection and health checks must never become a bottleneck for PostgreSQL. Enforce consolidated read-only queries with strict connection and statement timeouts.
- **Atomic Commits & Pre-Commit Grilling:** Never commit piecemeal, intermediate, or line-by-line micro-changes that flood the git log. Hold all changes in the working tree until a feature, bug fix, or refactor is 100% finished, passes all tests (`cargo test`), is clippy clean (`cargo clippy --all-targets -- -D warnings`), is formatted (`cargo fmt`), and its design has been stress-tested. Commit only cohesive, meaningful atomic milestones using `/run/current-system/sw/bin/commit`. if the changes are related to previous commit, do an amended commit.
- **Mandatory Failure-Mode TDD:** Data safety is Priority 1. Any change touching `src/state.rs`, disaster recovery detection, restore logic, or repository failover MUST include an automated failure-mode integration test (e.g. corrupted `pg_control`, restore sentinel collisions, unreadable repository fallback) proving the safety abort or correct recovery path before the change is considered complete.
- **Dual-Repository Parity:** Every backup, retention, encryption (`cipher-pass`), secret handling (`_FILE`), and notification feature supported for Repo 1 (local POSIX) must strictly have symmetric configuration support, behavioral parity, and automated tests for Repo 2 (remote S3/object store). Never treat remote disaster recovery as a second-class afterthought.
- **Single-Binary Self-Contained Architecture:** All operational capabilities (cron scheduling, health endpoints, Prometheus metrics exposition, notification webhooks, signal forwarding, and cluster detection) MUST execute in-process within the single Rust PID 1 binary. Never introduce external supervisor daemons, sidecar cron processes, or wrapper shell scripts inside the container.

### Mandatory Skill Consultation Before Answering Code Questions
Before answering code questions, designing modules, or modifying the codebase, the agent MUST review and apply the principles from these core skills:
- **`rust-skills`**: Enforce strict idiomatic Rust standards (ownership, zero warning suppressions, robust typed errors, concurrency safety, numeric bounds).
- **`codebase-design`**: Design deep modules (small interfaces, deep implementations, clean seams, avoiding data clumps and leaky abstractions).
- **`code-review`**: Continuously audit code across both Standards (Fowler smell baseline) and Spec (originating requirements) axes.
- **`grilling`**: Relentlessly stress-test assumptions, probe disaster recovery scenarios, and grill design decisions before settling on implementations.
- **`ask-matt`**: Channel Matt Pocock's design clarity, ergonomic interfaces, and ruthless removal of unnecessary complexity.
- **`/learn`**: Systematically persist user corrections, emergent invariants, and refined domain terms into `GEMINI.md` and `CONTEXT.md`.

### Context & Domain Integration
- Always cross-reference terminology with [`CONTEXT.md`](./CONTEXT.md). Never invent alternative domain terms.
- For architectural decisions involving trade-offs, consult and update [`docs/adr/`](./docs/adr/).
