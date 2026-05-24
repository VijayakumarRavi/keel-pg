# syntax=docker/dockerfile:1

# --- Builder Stage ---
FROM alpine:3.19 AS builder
ARG TARGETARCH
ARG SUPERCRONIC_VERSION

RUN apk add --no-cache wget && \
    if [ "$TARGETARCH" = "amd64" ] || [ "$TARGETARCH" = "" ]; then SC_ARCH="amd64"; \
    elif [ "$TARGETARCH" = "arm64" ]; then SC_ARCH="arm64"; \
    elif [ "$TARGETARCH" = "arm" ]; then SC_ARCH="arm"; \
    else echo "Unsupported architecture: $TARGETARCH" && exit 1; fi \
    && wget -q -O /supercronic "https://github.com/aptible/supercronic/releases/download/${SUPERCRONIC_VERSION}/supercronic-linux-${SC_ARCH}" \
    && chmod +x /supercronic

# --- Final Stage ---
ARG POSTGRES_TAG=18
FROM postgres:${POSTGRES_TAG}-trixie

ENV TZ=UTC
ENV LANG=en_US.utf8
ENV PGPORT=5432
ENV PGUSER=postgres
ENV PGDATA=/var/lib/postgresql/${PG_MAJOR}/data
ENV PGBACK_DATA=/var/lib/pgbackrest

# --- Install Dependencies & Tools ---
# renovate: datasource=github-releases depName=pgbackrest/pgbackrest extractVersion=^release/(?<version>.*)$
ARG PGBACKREST_VERSION="2.58"

# Packages are pinned where practical to ensure build determinism
RUN DEBIAN_FRONTEND=noninteractive apt-get update && apt-get install -y --no-install-recommends \
    jq \
    bash \
    pgbackrest=${PGBACKREST_VERSION}* \
    ca-certificates \
    postgresql-client \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /supercronic /usr/local/bin/supercronic
COPY entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]

STOPSIGNAL SIGINT

CMD ["postgres"]