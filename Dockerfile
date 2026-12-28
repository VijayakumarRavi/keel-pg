# syntax=docker/dockerfile:1

ARG POSTGRES_TAG="18.7"

# ─── Rust builder (statically linked via musl) ──────────────────────────────
FROM rust:alpine AS rust-base
FROM rust-base AS builder

RUN apk add --no-cache \
    musl-dev \
    pkgconfig \
    openssl-dev \
    openssl-libs-static

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY src ./src

ARG TARGETARCH
ARG BUILD_PROFILE=release
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=cargo-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=cargo-git,sharing=locked \
    --mount=type=cache,target=/build/target,id=cargo-target-${TARGETARCH},sharing=locked \
    CARGO_NET_RETRY=8 CARGO_HTTP_TIMEOUT=180 cargo build --locked --profile "$BUILD_PROFILE" \
    && cp target/$BUILD_PROFILE/keel /keel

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
# Patch the base OS while retaining the PostgreSQL version advertised by Bake.
# Bootstrap HTTPS before the PostgreSQL base has its own CA certificates.
RUN --mount=type=bind,from=rust-base,source=/etc/ssl/certs/ca-certificates.crt,target=/tmp/keel-ca.crt \
    export DEBIAN_FRONTEND=noninteractive \
    && sed -i 's|http://deb.debian.org/|https://deb.debian.org/|g; s|http://apt.postgresql.org/|https://apt.postgresql.org/|g' /etc/apt/sources.list.d/* \
    && echo 'Acquire::Retries "5"; Acquire::https::CAInfo "/tmp/keel-ca.crt";' > /etc/apt/apt.conf.d/80-keel-retries \
    && apt-get update --error-on=any \
    && apt-mark hold "postgresql-$PG_MAJOR" "postgresql-client-$PG_MAJOR" \
    && apt-get upgrade -y --no-install-recommends \
    && apt-mark unhold "postgresql-$PG_MAJOR" "postgresql-client-$PG_MAJOR" \
    && apt-get install -y --no-install-recommends \
    util-linux \
    tini \
    curl \
    openssl \
    pgbackrest \
    ca-certificates \
    postgresql-client \
    && rm /etc/apt/apt.conf.d/80-keel-retries \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# Use Debian's maintained privilege dropper for the upstream initdb path too.
RUN sed -i 's/exec gosu postgres /exec setpriv --reuid=postgres --regid=postgres --init-groups -- /' /usr/local/bin/docker-entrypoint.sh \
    && ! grep -w gosu /usr/local/bin/docker-entrypoint.sh \
    && rm -f /usr/local/bin/gosu \
    && setpriv --reuid=postgres --regid=postgres --init-groups -- id -u

# Copy the Rust operator binary
COPY --from=builder /keel /usr/local/bin/keel

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/keel"]

HEALTHCHECK --interval=30s --timeout=10s --start-period=180s --retries=3 \
    CMD curl -sf http://127.0.0.1:9000/healthz || exit 1

EXPOSE 9000 5432

CMD ["postgres"]
