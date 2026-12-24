#!/usr/bin/env bash
# Unpack the Linux libreflect tarballs for this container arch.
set -euo pipefail

ROOT="${1:-/src}"
VERSION="${REFLECT_VERSION:-0.3.0}"
arch=$(uname -m | sed 's/aarch64/arm64/')
lib="${ROOT}/tar/libreflect-${VERSION}-linux-${arch}.tar.gz"
cli="${ROOT}/tar/reflect-${VERSION}-linux-${arch}.tar.gz"
[[ -f "${lib}" && -f "${cli}" ]] || {
  echo "missing ${lib} or ${cli}; run pkg/linux/fetch-reflect.sh" >&2
  exit 1
}
tar -xzf "${lib}" -C /
tar -xzf "${cli}" -C /
