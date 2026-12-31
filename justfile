mod pkg
mod tests './test'

host := `rustc --print host-tuple`

_:
    @just --list --unsorted

# run clippy
lint TARGET=host:
    cargo clippy --all-targets --all-features --workspace --exclude sinkd-ui --target {{TARGET}} -- -D warnings


# build sinkd and sinkd-srv
build TARGET=host:
    cargo build --workspace --release --locked --target {{host}} -p sinkd -p sinkd-srv

# build sinkd-ui
build-ui TARGET=host:
    cargo build --workspace --release --locked --target {{TARGET}} -p sinkd-ui

# workspace tests (excludes sinkd-ui)
test TARGET=host:
    just tests bins {{TARGET}}

test-ui TARGET=host:
    just tests ui {{TARGET}}

# Alpine compose suite (see test/justfile)
scenario *cases:
    just tests docker {{cases}}

clean:
    cargo clean --workspace
    rm -rf test/docker/bin
    rm -rf _site
    rm -rf target
    rm -rf dist/


run-client:
    cargo run -p sinkd --target {{host}} -- --server localhost --anchor .

run-server:
    cargo run -p sinkd-srv --target {{host}} -- --sync-root ~/sinkd-data

version:
    # currently versioned together, plan to break this out
    @bump update test/scenario/Cargo.toml
    @bump update src/client/Cargo.toml
    @bump update src/server/Cargo.toml
    @bump update src/core/Cargo.toml
    @bump update src/proto/Cargo.toml
    @bump update src/reflect-jobs/Cargo.toml
    @bump update src/reflect-bind/Cargo.toml
    @bump update src/ui/Cargo.toml

bump PART:
    #!/usr/bin/env bash
    set -euo pipefail
    # Parent commit. CI sets TREEISH to github.event.before.
    treeish="${TREEISH:-$(git rev-parse --short HEAD^)}"
    bump {{PART}} --if-changed-from "$treeish" bump.toml
    just version
