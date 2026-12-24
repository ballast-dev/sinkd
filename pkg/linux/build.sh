#!/usr/bin/env bash
# Build Linux packages for both arches in Docker.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
kind="${1:?usage: build.sh debian|arch|debian-ui|arch-ui|tar}"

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
    debian | debian-ui | tar) echo sinkd-pkg-debian ;;
    arch | arch-ui) echo sinkd-pkg-arch ;;
    *) echo "unknown kind $1" >&2; exit 1 ;;
  esac
}

dockerfile_for() {
  case "$1" in
    debian | debian-ui | tar) echo Dockerfile.debian ;;
    arch | arch-ui) echo Dockerfile.arch ;;
    *) echo "unknown kind $1" >&2; exit 1 ;;
  esac
}

native_platform() {
  case "$(uname -m)" in
    x86_64) echo linux/amd64 ;;
    aarch64) echo linux/arm64 ;;
    *) echo "unsupported machine $(uname -m)" >&2; exit 1 ;;
  esac
}

build_image() {
  local kind=$1
  local platform=${2:-linux/amd64}
  local image dockerfile
  image=$(image_for "${kind}")
  dockerfile=$(dockerfile_for "${kind}")
  local extra=()
  if [[ "${kind}" == arch || "${kind}" == arch-ui ]]; then
    if [[ "${platform}" == linux/arm64 ]]; then
      extra+=(--build-arg "BASE=menci/archlinuxarm")
    fi
  fi
  # # Rolling Arch UI: pull today's base and bust the pacman layer.
  # if [[ "${kind}" == arch-ui ]]; then
  #   extra+=(--pull --build-arg "ARCH_SNAPSHOT=$(date -u +%Y-%m-%d)")
  # fi
  docker build --platform "${platform}" ${extra[@]+"${extra[@]}"} \
    -t "${image}-${platform##*/}" \
    -f "${SCRIPT_DIR}/${dockerfile}" \
    "${SCRIPT_DIR}"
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
    "${image}" \
    bash /src/pkg/linux/inner.sh "${kind}"
}

platform=$(native_platform)

# GitHub Actions always sets CI=true. Arch still needs the container:
# Ubuntu runners have no makepkg, and pack_arch expects the image's build user.
if [[ ${CI:-} == true && "${kind}" != arch && "${kind}" != arch-ui ]]; then
  bash "${SCRIPT_DIR}/inner.sh" "${kind}"
else
  need_docker
  run_docker "${kind}" "${platform}"
fi
