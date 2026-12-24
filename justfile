mod pkg
mod docker 'scenario/docker'
mod scenario

_:
    @just --list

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

host := `rustc --print host-tuple`

lint:
    cargo clippy --all-targets --all-features --workspace --exclude sinkd-ui --target {{host}} -- -D warnings

client HOST:
    cargo run -p sinkd --target {{host}} -- --server {{HOST}} --anchor .

server:
    cargo run -p sinkd-srv --target {{host}} -- --sync-root ~/sinkd-data

# Host bins, including the desktop window. Overrides the musl default in .cargo/config.toml.
build:
    cargo build --workspace --release --locked --target {{host}}

# Collect release artifacts and write SHA256SUMS.
dist:
    bash pkg/dist.sh

# Create the GitHub release from dist/. You run this; CI does not.
release:
    bash pkg/release.sh

clean:
    cargo clean --workspace
    rm -rf scenario/docker/bin
    rm -rf _site
    rm -rf target
    rm -rf dist pkg/artifacts
