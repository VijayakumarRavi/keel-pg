# syntax=docker/dockerfile:1

ARG POSTGRES_TAG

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
FROM postgres:${POSTGRES_TAG}-trixie
ARG TARGETARCH

ENV TZ=UTC
ENV LANG=en_US.utf8
ENV PGPORT=5432
ENV PGUSER=postgres
ENV PGDATA=/var/lib/postgresql/${PG_MAJOR}/data
ENV PGBACK_DATA=/var/lib/pgbackrest

# --- Install Dependencies & Tools ---
ARG PGBACKREST_VERSION

# Packages are pinned where practical to ensure build determinism
RUN DEBIAN_FRONTEND=noninteractive apt-get update && \
    if [ "$TARGETARCH" = "arm" ]; then PGBACKREST_PKG="pgbackrest"; else PGBACKREST_PKG="pgbackrest=${PGBACKREST_VERSION}*"; fi && \
    apt-get install -y --no-install-recommends \
    jq \
    bash \
    ${PGBACKREST_PKG} \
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