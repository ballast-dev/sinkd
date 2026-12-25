mod pkg
mod docker 'scenario/docker'
mod scenario

_:
    @just --list --unsorted


host := `rustc --print host-tuple`

# run clippy
lint TARGET=host:
    cargo clippy --all-targets --all-features --workspace --exclude sinkd-ui --target {{TARGET}} -- -D warnings


# build sinkd and sinkd-srv
build TARGET=host:
    cargo build --workspace --release --locked --target {{host}} -p sinkd -p sinkd-srv

# build sinkd-ui
build-ui TARGET=host:
    cargo build --workspace --release --locked --target {{TARGET}} -p sinkd-ui

clean:
    cargo clean --workspace
    rm -rf scenario/docker/bin
    rm -rf _site
    rm -rf target
    rm -rf dist pkg/artifacts

test TARGET=host:
    cargo test --workspace --exclude sinkd-ui --target {{TARGET}}

test-ui TARGET=host:
    cargo test --workspace --target {{TARGET}} -p sinkd-ui

run-client:
    cargo run -p sinkd --target {{host}} -- --server localhost --anchor .

run-server:
    cargo run -p sinkd-srv --target {{host}} -- --sync-root ~/sinkd-data

# Collect Linux release artifacts and write SHA256SUMS.
dist:
    bash pkg/dist.sh


version:
    # currently versioned together, plan to break this out
    @bump update scenario/Cargo.toml
    @bump update sinkd-client/Cargo.toml
    @bump update sinkd-server/Cargo.toml
    @bump update sinkd-core/Cargo.toml
    @bump update sinkd-proto/Cargo.toml
    @bump update sinkd-reflect/Cargo.toml
    @bump update sinkd-reflect-sys/Cargo.toml
    @bump update sinkd-ui/Cargo.toml

bump PART:
    #!/usr/bin/env bash
    set -euo pipefail
    # Parent commit. CI sets TREEISH to github.event.before.
    treeish="${TREEISH:-$(git rev-parse --short HEAD^)}"
    bump {{PART}} --if-changed-from "$treeish" bump.toml
    just version
