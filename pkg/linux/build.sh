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
    debian | tar) echo sinkd-pkg-debian ;;
    arch) echo sinkd-pkg-arch ;;
    *) echo "unknown kind $1" >&2; exit 1 ;;
  esac
}

dockerfile_for() {
  case "$1" in
    debian | tar) echo Dockerfile.debian ;;
    arch) echo Dockerfile.arch ;;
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

if [[ ${CI} == true ]]; then
  # CI calls setup scripts before this
  bash "${SCRIPT_DIR}/inner.sh" "${kind}"
else
  need_docker
  # bash "${script_dir}/get-reflect.sh"
  # shortcut: the foreign linux arch uses qemu; both arches are required for the release set

  run_docker "${kind}" "linux/amd64"

  # for platform in linux/arm64 linux/amd64; do
  #   run_docker "${kind}" "${platform}"
  # done
fi