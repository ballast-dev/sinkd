#!/usr/bin/env bash
# Create the GitHub release from dist/. Does not push a tag by itself unless gh does.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
VERSION=$(bump print "${ROOT}/bump.toml")
VERSION=${VERSION#v}
DIST="${ROOT}/dist"

if [[ ! -f "${DIST}/SHA256SUMS" ]]; then
  bash "${ROOT}/pkg/dist.sh"
fi

command -v gh >/dev/null 2>&1 || {
  echo "gh not found." >&2
  exit 1
}

cd "${DIST}"
gh release create "${VERSION}" --generate-notes -- *
