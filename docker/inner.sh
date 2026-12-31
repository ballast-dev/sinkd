#!/usr/bin/env bash
# Runs inside the Linux package containers.
set -euo pipefail

kind="${1:?kind}"
if [[ -f /src/Cargo.toml ]]; then
  ROOT=/src
else
  ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
fi

# makepkg refuses to run as root.
pack_arch() {
  mkdir -p "${ROOT}/dist" "${CARGO_TARGET_DIR}"
  chown -R build:build "${ROOT}/dist" "${CARGO_TARGET_DIR}"
  runuser -u build -- env PATH="/usr/local/cargo/bin:/usr/local/bin:/usr/bin" \
    RUSTUP_HOME="${RUSTUP_HOME:-/usr/local/rustup}" \
    CARGO_HOME="${CARGO_HOME:-/usr/local/cargo}" \
    CARGO_TARGET_DIR="${CARGO_TARGET_DIR}" \
    "$@"
}

arch=$(uname -m)
case "${arch}" in
  x86_64) musl=x86_64-unknown-linux-musl; gnu=x86_64-unknown-linux-gnu; tararch=x86_64 ;;
  aarch64) musl=aarch64-unknown-linux-musl; gnu=aarch64-unknown-linux-gnu; tararch=arm64 ;;
  *) echo "unsupported machine ${arch}" >&2; exit 1 ;;
esac

case "${kind}" in
  debian | arch | tar)
    export CARGO_TARGET_DIR="${ROOT}/target/pkg-${tararch}-musl"
    cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd -p sinkd-srv --release --locked --target "${musl}"
    if [[ "${kind}" == debian ]]; then
      bash "${ROOT}/pkg/debian/create.sh"
    elif [[ "${kind}" == arch ]]; then
      pack_arch bash "${ROOT}/pkg/arch/create.sh"
    fi
    if [[ "${kind}" == tar || "${kind}" == debian ]]; then
      ver=$(bump print "${ROOT}/bump.toml")
      ver=${ver#v}
      stage=$(mktemp -d)
      bin="${CARGO_TARGET_DIR}/${musl}/release"
      cp "${bin}/sinkd" "${bin}/sinkd-srv" "${ROOT}/pkg/man/sinkd.1" "${ROOT}/pkg/man/sinkd-srv.1" "${stage}/"
      mkdir -p "${ROOT}/dist"
      tar -C "${stage}" -czf "${ROOT}/dist/sinkd-${ver}-linux-${tararch}.tar.gz" \
        sinkd sinkd-srv sinkd.1 sinkd-srv.1
      rm -rf "${stage}"
      echo "Wrote ${ROOT}/dist/sinkd-${ver}-linux-${tararch}.tar.gz"
    fi
    ;;
  debian-ui | arch-ui)
    export CARGO_TARGET_DIR="${ROOT}/target/pkg-${tararch}-gnu"
    cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd-ui --release --locked --target "${gnu}"
    export SINKD_UI_BIN="${CARGO_TARGET_DIR}/${gnu}/release/sinkd-ui"
    if [[ "${kind}" == debian-ui ]]; then
      bash "${ROOT}/pkg/debian/create-ui.sh"
    else
      pack_arch bash "${ROOT}/pkg/arch/create-ui.sh"
    fi
    ;;
  *)
    echo "unknown kind ${kind}" >&2
    exit 1
    ;;
esac
