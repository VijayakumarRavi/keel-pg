variable "APP" {
  default = "git.vjlab.dev/vijay/keel-pg"
}

variable "SOURCE" {
  default = "https://git.vjlab.dev/vijay/keel-pg"
}

function "pg_tags" {
  params = []
  result = [
    # renovate: datasource=docker depName=postgres
    "18.7",
    # renovate: datasource=docker depName=postgres
    "17.12",
    # renovate: datasource=docker depName=postgres
    "16.16",
    # renovate: datasource=docker depName=postgres
    "15.20",
    # renovate: datasource=docker depName=postgres
    "14.25"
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

  platforms  = ["linux/amd64", "linux/arm64"]
}
