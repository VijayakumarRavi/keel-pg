# Project Context: Prod-Ready PostgreSQL with Auto-pgBackRest

## The Mission
We are building a custom PostgreSQL container image strictly for **Docker / Docker Compose** environments. The goal is to replicate the automated backup and restore magic of the Crunchy Data Kubernetes operator (auto-backup, auto-restore, init on empty), but entirely self-contained and runs on docker/docker compose.

## Core Architecture
1. **PostgreSQL**: The core database engine.
2. **pgBackRest**: Handles cluster initialization, WAL archiving, and full/incremental backups.
3. **Supercronic**: A cron-for-containers daemon used to trigger scheduled pgBackRest backups.
4. **The Entrypoint**: The central brain. On container start, it must:
   - Detect if an existing pgBackRest repository/backup exists.
   - **If YES:** Automatically execute a restore before starting the PostgreSQL daemon.
   - **If NO:** Initialize a fresh database cluster and configure the primary pgBackRest stanza.
   - Start `supercronic` in the background (or sidecar process) to run the backup schedules.
   - Start PostgreSQL in the foreground, handling PID 1 signal forwarding properly.

## AI Agent Directives (Rules of Engagement)
- **Target Environment:** Strictly Docker / Docker Compose. Do not suggest Kubernetes manifests, Helm charts, or existing operators. We know Crunchy handles this in K8s; this is specifically for Docker.
- **Production Readiness Focus:** - Security (running as non-root, minimal permissions).
  - Robustness (entrypoint error handling, graceful failures).
  - Concurrency (managing background `supercronic` without zombie processes).
- **Immutability:** Assume the container is ephemeral. State lives strictly in mounted volumes (PG data directory and Backup repository).
- **Fail-Safes:** The entrypoint must not silently fail. If a restore operation corrupts or fails, the container should crash loop loudly rather than starting an empty database and overwriting history.
- **Zero Warning Suppressions:** Never use shortcuts like `#[allow(...)]`, `@ts-ignore`, or linter silencing flags to bypass compiler or clippy warnings. If a warning triggers, treat it as a design flaw in the code (e.g., data clumps, leaky seams) and refactor the underlying structure.
- **Telemetry Non-Interference:** Telemetry collection and health checks must never become a bottleneck for PostgreSQL. Enforce consolidated read-only queries with strict connection and statement timeouts.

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
