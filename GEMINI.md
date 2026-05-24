# Repository Refactor Guardrails & Optimization Tasks

You are operating on a production PostgreSQL backup/bootstrap container repository.

Your job is to FIX and OPTIMIZE the repository WITHOUT breaking or redesigning the existing architecture.

---

# CRITICAL RULES

## DO NOT CHANGE CORE BEHAVIOR

The following systems are considered production-critical and MUST remain logically identical:

* automatic backup flow
* bootstrap/init flow
* WAL/archive logic
* restore logic
* replication logic
* entrypoint orchestration order
* pgBackRest behavior
* cron scheduling semantics
* environment variable contract
* Ignore Kubernetes compatibility
* This image is only for docker and docker compose
* volume mount assumptions
* existing backup retention behavior

You may REFACTOR implementation details safely, but you MUST preserve runtime behavior.

---

# DO NOT DO THESE THINGS

DO NOT:

* rewrite the repository from scratch
* replace pgBackRest
* replace SuperCronic unless explicitly instructed
* remove backup functionality
* redesign startup orchestration
* merge unrelated concerns
* rename environment variables unnecessarily
* introduce breaking changes
* change external interfaces
* modify Helm chart values structure unless required
* introduce incompatible base images
* silently change permissions behavior
* replace Debian with Alpine globally
* introduce distroless images unless explicitly validated
* optimize by deleting functionality

---

# REQUIRED WORKFLOW

For EACH optimization:

1. Analyze the existing implementation first
2. Explain the risk
3. Make the SMALLEST safe change possible
4. Preserve behavior
5. Add comments where behavior is non-obvious
6. Ignore Kubernetes compatibility
7. This image is only for docker and docker compose
8. Ensure ARM64 + AMD64 compatibility
9. Ensure backward compatibility
10. Ensure container still runs as expected
11. Produce a diff-style summary

---

# PRIORITY ORDER

You MUST implement changes in this exact order.

DO NOT jump ahead.

---

# PHASE 1 — SAFE QUICK WINS

These changes are LOW RISK and should be done first.

---

## TASK 1 — Fix ARM64 Binary Download

Problem:
Dockerfile downloads an architecture-specific SuperCronic binary incorrectly or assumes AMD64.

Requirements:

* Add:

  * ARG TARGETARCH
  * ARG TARGETOS
* Dynamically resolve correct binary URL
* Support:

  * amd64
  * arm64
* Fail build on unsupported architectures
* Preserve existing SuperCronic version
* Verify checksum if possible

Constraints:

* DO NOT hardcode amd64
* DO NOT break current cron behavior

Expected Result:

* Multi-arch builds work correctly
* Docker buildx works without hacks

---

## TASK 2 — Fix Docker Layer Caching

Problem:
COPY . / invalidates cache too early.

Requirements:

* Move broad COPY operations as late as possible
* Copy only required files
* Preserve runtime paths exactly
* Avoid changing startup behavior

Preferred Pattern:

* install dependencies first
* copy static scripts individually
* copy mutable app content last

DO NOT:

* accidentally exclude runtime files
* break entrypoint execution

---

## TASK 3 — Add Proper .dockerignore

Requirements:

Create .dockerignore with at minimum:

.git
.github
.gitignore
README.md
docs
tmp
tests
*.log
.env
.vscode
.idea
node_modules

Goal:

* reduce build context
* improve build speed
* avoid secret leakage

---

## TASK 4 — Fix Logging Behavior

Problem:
SuperCronic logs redirected into container filesystem.

Requirements:

* log to stdout/stderr
* preserve log visibility

DO NOT:

* suppress logs
* daemonize processes
* break cron execution

---

# PHASE 2 — SAFE HARDENING

These changes require careful validation.

---

## TASK 5 — Multi-Stage Build Cleanup

Goal:
Remove unnecessary packages/tools from final image.

Requirements:

* Use builder stage for downloads
* Final image should not require wget/curl if unnecessary
* Preserve exact binary behavior
* Minimize final image size

DO NOT:

* change runtime OS unexpectedly
* break pgBackRest

---

## TASK 6 — Remove Password Persistence Risk

Problem:
Passwords written into generated config files.

Requirements:

* Prefer environment variables
* Avoid persisting secrets to disk
* Preserve pgBackRest authentication behavior

DO NOT:

* leak secrets into logs
* break existing auth flow

---

## TASK 7 — Remove Recursive chown Performance Issue

Problem:
Recursive chown causes massive cold-start delays.

Requirements:

* Avoid chown -R on large data dirs
* Only fix required ownership paths
* Preserve permissions correctness

DO NOT:

* assume volumes always have correct ownership
* break fresh initialization

---

## TASK 8 — Improve Build Determinism

Requirements:

* Pin important package versions
* Use reproducible installs where practical
* Add comments explaining pinned versions

DO NOT:

* over-pin to obsolete packages
* introduce dependency conflicts

---

# PHASE 3 — ADVANCED IMPROVEMENTS

These changes are OPTIONAL unless explicitly requested.

DO NOT implement automatically without validation.

---

## TASK 11 — Rootless Container Feasibility

Analyze compatibility with:

* postgres image expectations
* mounted volumes
* pgBackRest
* bootstrap scripts

DO NOT force rootless mode unless fully compatible.

---

## TASK 12 — SBOM + Signing

Add OPTIONAL CI examples for:

* Syft SBOM generation
* Grype scanning
* Cosign signing

Requirements:

* keep CI minimal
* avoid mandatory external infra

---

# VALIDATION REQUIREMENTS

After EVERY change:

* validate Docker build
* validate container startup
* validate postgres startup
* validate backup execution
* validate restore path
* validate cron execution
* validate ARM64 compatibility

---

# OUTPUT FORMAT

For every completed task provide:

1. What changed
2. Why it is safe
3. Risk level
4. Exact files modified
5. Diff summary
6. Remaining concerns

---

# ENGINEERING PHILOSOPHY

Prefer:

* smallest safe diff
* operational stability
* explicit behavior
* deterministic builds
* container best practices
* backward compatibility

Avoid:

* clever rewrites
* architecture astronaut behavior
* unnecessary abstractions
* "modernization" that changes behavior

This repository is production infrastructure.
Stability is more important than elegance.
