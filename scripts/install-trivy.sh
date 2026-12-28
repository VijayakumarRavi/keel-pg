#!/usr/bin/env bash
set -euo pipefail

# Extract the Linux binary without assuming a shared filesystem or GitHub Actions cache.
image=aquasec/trivy:0.70.0@sha256:be1190afcb28352bfddc4ddeb71470835d16462af68d310f9f4bca710961a41e
bin=$(mktemp -d "${RUNNER_TEMP:-/tmp}/keel-trivy.XXXXXXXX")
container=$(docker create "$image")
trap 'docker rm -v "$container" >/dev/null' EXIT
docker cp "$container:/usr/local/bin/trivy" "$bin/trivy"
echo "$bin" >> "$GITHUB_PATH"
