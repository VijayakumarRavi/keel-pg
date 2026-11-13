# syntax=docker/dockerfile:1

ARG POSTGRES_TAG="18.6"

# ─── Rust builder (statically linked via musl) ──────────────────────────────
FROM rust:alpine AS builder

RUN apk add --no-cache \
    musl-dev \
    pkgconfig \
    openssl-dev \
    openssl-libs-static

WORKDIR /build

COPY Cargo.toml Cargo.lock ./

# Pre-compile dependencies in a cached layer
RUN mkdir -p src \
    && echo "pub fn dummy() {}" > src/lib.rs \
    && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Build the application
COPY src ./src
RUN touch src/main.rs src/lib.rs \
    && cargo build --release \
    && cp target/release/autopgbackrest /autopgbackrest

# ─── Final stage ─────────────────────────────────────────────────────────────
FROM postgres:${POSTGRES_TAG}-trixie

ENV TZ=UTC
ENV LANG=en_US.utf8
ENV PGPORT=5432
ENV PGDATA=/var/lib/postgresql/${PG_MAJOR}/data
ENV PGBACK_DATA=/var/lib/pgbackrest

# Install runtime dependencies:
# - pgbackrest: backup/restore engine
# - openssl: SSL cert generation (called by the Rust operator)
# - postgresql-client: provides pg_isready + psql
# - ca-certificates: TLS root certificates for external notification providers
# - curl: for container healthcheck probe against the operator's /healthz endpoint
RUN DEBIAN_FRONTEND=noninteractive apt-get update && apt-get install -y --no-install-recommends \
    curl \
    openssl \
    pgbackrest \
    ca-certificates \
    postgresql-client \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# Copy the Rust operator binary (acts as PID 1 supervisor)
COPY --from=builder /autopgbackrest /usr/local/bin/autopgbackrest

ENTRYPOINT ["/usr/local/bin/autopgbackrest"]

HEALTHCHECK --interval=30s --timeout=10s --start-period=180s --retries=3 \
    CMD curl -sf http://127.0.0.1:9000/healthz || exit 1

EXPOSE 9000 5432

CMD ["postgres"]
