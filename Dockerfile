# syntax=docker/dockerfile:1

ARG POSTGRES_TAG="18.4"

# --- Builder Stage ---
FROM alpine:3.24 AS builder
ARG TARGETARCH
ARG SHOUTRRR_VERSION
ARG SUPERCRONIC_VERSION

RUN apk add --no-cache wget tar curl jq

RUN if [ "$TARGETARCH" = "amd64" ] || [ "$TARGETARCH" = "" ]; then SC_ARCH="amd64"; \
    elif [ "$TARGETARCH" = "arm64" ]; then SC_ARCH="arm64"; \
    else echo "Unsupported architecture: $TARGETARCH" && exit 1; fi \
    && SC_SHA1=$(curl -fsSL -H "User-Agent: DockerBuild" "https://api.github.com/repos/aptible/supercronic/releases/tags/${SUPERCRONIC_VERSION}" | jq -r '.body' | grep -A 1 "SUPERCRONIC_URL=.*supercronic-linux-${SC_ARCH}" | grep SUPERCRONIC_SHA1SUM | awk -F'=' '{print $2}' | awk '{print $1}') \
    && if [ -z "$SC_SHA1" ]; then echo "Failed to scrape Supercronic SHA1SUM" && exit 1; fi \
    && wget -q -O /supercronic "https://github.com/aptible/supercronic/releases/download/${SUPERCRONIC_VERSION}/supercronic-linux-${SC_ARCH}" \
    && echo "${SC_SHA1}  /supercronic" | sha1sum -c - \
    && chmod +x /supercronic

RUN if [ "$TARGETARCH" = "amd64" ] || [ "$TARGETARCH" = "" ]; then SH_ARCH="amd64"; \
    elif [ "$TARGETARCH" = "arm64" ]; then SH_ARCH="arm64v8"; \
    else echo "Unsupported architecture for Shoutrrr: $TARGETARCH" && exit 1; fi \
    && SHOUTRRR_ASSET="shoutrrr_linux_${SH_ARCH}_${SHOUTRRR_VERSION#v}.tar.gz" \
    && wget -q -O "/${SHOUTRRR_ASSET}" "https://github.com/nicholas-fedor/shoutrrr/releases/download/${SHOUTRRR_VERSION}/${SHOUTRRR_ASSET}" \
    && wget -q -O /checksums.txt "https://github.com/nicholas-fedor/shoutrrr/releases/download/${SHOUTRRR_VERSION}/checksums.txt" \
    && cd / && grep -E " ${SHOUTRRR_ASSET}$" checksums.txt | sha256sum -c - \
    && tar -xzf "/${SHOUTRRR_ASSET}" shoutrrr \
    && chmod +x /shoutrrr

# --- Final Stage ---
FROM postgres:${POSTGRES_TAG}-trixie

ENV TZ=UTC
ENV LANG=en_US.utf8
ENV PGPORT=5432
ENV PGUSER=postgres
ENV PGDATA=/var/lib/postgresql/${PG_MAJOR}/data
ENV PGBACK_DATA=/var/lib/pgbackrest

# --- Install Dependencies & Tools ---
ARG PGBACKREST_VERSION

# Packages are pinned where practical to ensure build determinism
RUN DEBIAN_FRONTEND=noninteractive apt-get update && apt-get install -y --no-install-recommends \
    jq \
    bash \
    tini \
    tzdata \
    pgbackrest=${PGBACKREST_VERSION}* \
    ca-certificates \
    postgresql-client \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /supercronic /usr/local/bin/supercronic
COPY --from=builder /shoutrrr /usr/local/bin/shoutrrr
COPY run-backup.sh /usr/local/bin/run-backup.sh
COPY entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh /usr/local/bin/run-backup.sh

ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/entrypoint.sh"]

HEALTHCHECK --interval=1m --timeout=10s --start-period=1m --retries=3 \
    CMD pg_isready -U "${POSTGRES_USER:-postgres}" -h 127.0.0.1 && pgbackrest --stanza=production check || exit 1

CMD ["postgres"]