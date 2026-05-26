variable "APP" {
  default = "git.robin.vjlab.dev/vijay/autopgbackrest"
}

variable "SOURCE" {
  default = "https://git.robin.vjlab.dev/vijay/autopgbackrest"
}

variable "SUPERCRONIC_VERSION" {
  # renovate: datasource=github-releases depName=aptible/supercronic
  default = "v0.2.45"
}

variable "SHOUTRRR_VERSION" {
  # renovate: datasource=github-releases depName=nicholas-fedor/shoutrrr
  default = "v0.15.0"
}

variable "PGBACKREST_VERSION" {
  # renovate: datasource=github-releases depName=pgbackrest/pgbackrest extractVersion=^release/(?<version>.*)$
  default = "2.58"
}

function "pg_tags" {
  params = []
  result = [
    # renovate: datasource=docker depName=postgres
    "18.4",
    # renovate: datasource=docker depName=postgres
    "17.10",
    # renovate: datasource=docker depName=postgres
    "16.14",
    # renovate: datasource=docker depName=postgres
    "15.18",
    # renovate: datasource=docker depName=postgres
    "14.23"
  ]
}

group "default" {
  targets = ["image"]
}

target "image" {
  name     = "image-${replace(tag, ".", "-")}"

  matrix = {
    tag = pg_tags()
  }
  args = {
    POSTGRES_TAG = "${tag}"
    SUPERCRONIC_VERSION = "${SUPERCRONIC_VERSION}"
    SHOUTRRR_VERSION = "${SHOUTRRR_VERSION}"
    PGBACKREST_VERSION = "${PGBACKREST_VERSION}"
  }

  labels = {
    "org.opencontainers.image.source" = "${SOURCE}"
    "org.opencontainers.image.base.name" = "docker.io/library/postgres:${tag}"
    "org.opencontainers.image.version" = "${tag}"
    "org.opencontainers.image.description" = "Automated pgBackRest Docker image for PostgreSQL ${tag}"
  }

  tags = tag == pg_tags()[0] ? [
    "${APP}:${tag}",
    "${APP}:${split(".", tag)[0]}",
    "${APP}:latest"
  ] : [
    "${APP}:${tag}",
    "${APP}:${split(".", tag)[0]}"
  ]

  cache-from = ["type=registry,ref=${APP}:buildcache-${split(".", tag)[0]}"]
  cache-to   = ["type=registry,ref=${APP}:buildcache-${split(".", tag)[0]},mode=max,oci-mediatypes=true"]
  platforms  = ["linux/amd64", "linux/arm64"]
}
