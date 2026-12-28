default:
    @just --list

check:
    cargo fmt --all -- --check
    cargo clippy --locked --workspace --all-targets -- -D warnings

test:
    python3 -B -m unittest discover -s tests -p release_test.py
    cargo test --locked --lib --test config_test --test schema_test --test scheduler_test --test state_machine_test

build:
    docker build --build-arg BUILD_PROFILE=integration -t keel-pg:test .

release:
    docker build -t keel-pg:test .

e2e:
    KEEL_REQUIRE_CONTAINER_TESTS=1 cargo test --locked --test data_integrity_test --test health_test -- --test-threads=1

test-recovery:
    python3 tests/drills.py Compatibility Recovery

test-s3:
    python3 tests/drills.py Garage

test-all: check test build e2e test-recovery test-s3

# Only use after an interrupted run. Never prune unrelated Docker resources.
clean-test:
    #!/usr/bin/env bash
    set -eu
    for id in $(docker ps -aq --filter label=dev.keel-pg.test=1); do docker rm -fv "$id"; done
    for id in $(docker network ls -q --filter label=dev.keel-pg.test=1); do docker network rm "$id"; done
    for id in $(docker volume ls -q --filter label=dev.keel-pg.test=1); do docker volume rm "$id"; done
