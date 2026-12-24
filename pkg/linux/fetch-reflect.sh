#!/usr/bin/env bash
# Linux libreflect tarballs for the Docker package builds.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
VERSION="${REFLECT_VERSION:-0.3.0}"
BASE="${REFLECT_BASE:-https://reflect.ballast.dev/dl}"
mkdir -p "${ROOT}/tar"

fetch() {
  local name=$1
  local dest="${ROOT}/tar/${name}"
  if [[ -f "${dest}" ]]; then
    return 0
  fi
  echo "fetching ${name}"
  curl -fsSL -o "${dest}" "${BASE}/${VERSION}/${name}"
}

for arch in x86_64 arm64; do
  fetch "libreflect-${VERSION}-linux-${arch}.tar.gz"
  fetch "reflect-${VERSION}-linux-${arch}.tar.gz"
done
