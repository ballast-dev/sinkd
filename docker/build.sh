#!/usr/bin/env bash
# Build Linux packages. Debian kinds run on the host in CI; everything else uses Docker.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/.." && pwd)
kind="${1:?usage: build.sh debian|debian-ui|arch|arch-ui|tar}"

case "$kind" in
  debian | debian-ui | tar) distro=debian ;;
  arch | arch-ui) distro=arch ;;
  *) echo "unknown kind $kind" >&2; exit 1 ;;
esac

# GitHub Actions always sets CI=true. Arch still needs the container:
# Ubuntu runners have no makepkg, and pack_arch expects the image's build user.
if [[ ${CI:-} == true && $distro == debian ]]; then
  exec bash "$SCRIPT_DIR/inner.sh" "$kind"
fi

command -v docker >/dev/null 2>&1 || {
  echo "docker not found. Linux packages on this host need Docker." >&2
  exit 1
}
docker info >/dev/null 2>&1 || {
  echo "docker is not running." >&2
  exit 1
}

base_args=()
if [[ $distro == arch ]]; then
  if [[ $(uname -m) == aarch64 ]]; then
    base_args+=(--build-arg BASE=menci/archlinuxarm)
  else
    base_args+=(--build-arg BASE=archlinux:base-devel)
  fi
fi

docker build "${base_args[@]}" \
  --build-arg "DISTRO=$distro" \
  -t "sinkd-build:$distro" \
  -f "$SCRIPT_DIR/Dockerfile" \
  "$SCRIPT_DIR"

docker run --rm \
  -v "$ROOT:/src" \
  -w /src \
  "sinkd-build:$distro" \
  bash docker/inner.sh "$kind"
