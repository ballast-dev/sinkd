#!/usr/bin/env bash
# Build Linux packages. On Darwin, both arches run in Docker.
# On Linux, call the native create scripts for this machine.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
kind="${1:?usage: build.sh debian|arch|ui-debian|ui-arch|tar}"

need_docker() {
  command -v docker >/dev/null 2>&1 || {
    echo "docker not found. Linux packages on this host need Docker." >&2
    exit 1
  }
  docker info >/dev/null 2>&1 || {
    echo "docker is not running." >&2
    exit 1
  }
}

image_for() {
  case "$1" in
    debian | tar) echo sinkd-pkg-debian-cli ;;
    ui-debian) echo sinkd-pkg-debian-ui ;;
    arch) echo sinkd-pkg-arch-cli ;;
    ui-arch) echo sinkd-pkg-arch-ui ;;
    *) echo "unknown kind $1" >&2; exit 1 ;;
  esac
}

dockerfile_for() {
  case "$1" in
    debian | tar) echo Dockerfile.debian-cli ;;
    ui-debian) echo Dockerfile.debian-ui ;;
    arch) echo Dockerfile.arch-cli ;;
    ui-arch) echo Dockerfile.arch-ui ;;
  esac
}

build_image() {
  local kind=$1
  local platform=$2
  local image dockerfile
  image=$(image_for "${kind}")
  dockerfile=$(dockerfile_for "${kind}")
  local extra=()
  if [[ "${kind}" == arch || "${kind}" == ui-arch ]]; then
    if [[ "${platform}" == linux/arm64 ]]; then
      extra+=(--build-arg "BASE=menci/archlinuxarm")
    fi
  fi
  docker build --platform "${platform}" ${extra[@]+"${extra[@]}"} -t "${image}-${platform##*/}" -f "${SCRIPT_DIR}/${dockerfile}" "${SCRIPT_DIR}"
}

run_docker() {
  local kind=$1
  local platform=$2
  local image
  image="$(image_for "${kind}")-${platform##*/}"
  build_image "${kind}" "${platform}"
  docker run --rm --platform "${platform}" \
    -v "${ROOT}:/src" \
    -w /src \
    -e REFLECT_VERSION="${REFLECT_VERSION:-0.3.0}" \
    "${image}" \
    bash /src/pkg/linux/inner.sh "${kind}"
}

native() {
  local host musl gnu
  host=$(rustc --print host-tuple)
  case "$(uname -m)" in
    x86_64) musl=x86_64-unknown-linux-musl; gnu=x86_64-unknown-linux-gnu ;;
    aarch64) musl=aarch64-unknown-linux-musl; gnu=aarch64-unknown-linux-gnu ;;
    *) echo "unsupported machine $(uname -m)" >&2; exit 1 ;;
  esac
  case "${kind}" in
    debian)
      cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd -p sinkd-srv --release --locked --target "${musl}"
      bash "${ROOT}/pkg/debian/create.sh"
      local ver tararch stage bin
      ver=$(bump print "${ROOT}/bump.toml")
      ver=${ver#v}
      tararch=x86_64
      [[ "$(uname -m)" == aarch64 ]] && tararch=arm64
      bin="${CARGO_TARGET_DIR:-${ROOT}/target}/${musl}/release"
      stage=$(mktemp -d)
      cp "${bin}/sinkd" "${bin}/sinkd-srv" "${ROOT}/pkg/man/sinkd.1" "${ROOT}/pkg/man/sinkd-srv.1" "${stage}/"
      mkdir -p "${ROOT}/pkg/artifacts"
      tar -C "${stage}" -czf "${ROOT}/pkg/artifacts/sinkd-${ver}-linux-${tararch}.tar.gz" \
        sinkd sinkd-srv sinkd.1 sinkd-srv.1
      rm -rf "${stage}"
      echo "Wrote ${ROOT}/pkg/artifacts/sinkd-${ver}-linux-${tararch}.tar.gz"
      ;;
    arch)
      cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd -p sinkd-srv --release --locked --target "${musl}"
      bash "${ROOT}/pkg/arch/create.sh"
      ;;
    ui-debian)
      cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd-ui --release --locked --target "${gnu}"
      bash "${ROOT}/pkg/debian/create-ui.sh"
      ;;
    ui-arch)
      cargo build --manifest-path "${ROOT}/Cargo.toml" -p sinkd-ui --release --locked --target "${gnu}"
      bash "${ROOT}/pkg/arch/create-ui.sh"
      ;;
    tar)
      local ver musl tararch
      ver=$(bump print "${ROOT}/bump.toml")
      ver=${ver#v}
      case "$(uname -m)" in
        x86_64) musl=x86_64-unknown-linux-musl; tararch=x86_64 ;;
        aarch64) musl=aarch64-unknown-linux-musl; tararch=arm64 ;;
        *) echo "unsupported machine $(uname -m)" >&2; exit 1 ;;
      esac
      local bin="${CARGO_TARGET_DIR:-${ROOT}/target}/${musl}/release"
      local stage
      stage=$(mktemp -d)
      cp "${bin}/sinkd" "${bin}/sinkd-srv" "${ROOT}/pkg/man/sinkd.1" "${ROOT}/pkg/man/sinkd-srv.1" "${stage}/"
      mkdir -p "${ROOT}/pkg/artifacts"
      tar -C "${stage}" -czf "${ROOT}/pkg/artifacts/sinkd-${ver}-linux-${tararch}.tar.gz" \
        sinkd sinkd-srv sinkd.1 sinkd-srv.1
      rm -rf "${stage}"
      echo "Wrote ${ROOT}/pkg/artifacts/sinkd-${ver}-linux-${tararch}.tar.gz"
      ;;
  esac
}

if [[ "$(uname -s)" == Darwin ]]; then
  need_docker
  bash "${SCRIPT_DIR}/fetch-reflect.sh"
  # shortcut: linux/amd64 on Apple Silicon uses qemu, both arches are required for the release set
  for platform in linux/arm64 linux/amd64; do
    run_docker "${kind}" "${platform}"
  done
else
  native
fi
