#!/usr/bin/env bash
# linux: create the GitHub release from Linux dist/.
# macos: append the versioned .pkg and refresh SHA256SUMS.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
OS="${1:?usage: release.sh linux|macos}"
VERSION=$(bump print "${ROOT}/bump.toml")
VERSION=${VERSION#v}
ART="${ROOT}/pkg/artifacts"
DIST="${ROOT}/dist"

command -v gh >/dev/null 2>&1 || {
  echo "gh not found." >&2
  exit 1
}

TAG=$(git -C "${ROOT}" describe --tags --exact-match HEAD 2>/dev/null) || {
  echo "HEAD is not tagged." >&2
  exit 1
}
if [[ "${TAG}" != "${VERSION}" ]]; then
  echo "tag ${TAG} does not match version ${VERSION}" >&2
  exit 1
fi

write_sums() {
  local dir=$1
  (
    cd "${dir}"
    rm -f SHA256SUMS
    if command -v sha256sum >/dev/null 2>&1; then
      sha256sum -- * > SHA256SUMS
    else
      shasum -a 256 -- * > SHA256SUMS
    fi
  )
}

case "${OS}" in
  linux)
    bash "${ROOT}/pkg/dist.sh"
    cd "${DIST}"
    gh release create "${TAG}" --verify-tag --generate-notes -- *
    ;;
  macos)
    pkg="sinkd-${VERSION}-macos-arm64.pkg"
    [[ -f "${ART}/${pkg}" ]] || {
      echo "missing ${ART}/${pkg}" >&2
      echo "run: just pkg macos" >&2
      exit 1
    }
    gh release view "${TAG}" >/dev/null || {
      echo "no GitHub release for ${TAG}; run: just release linux" >&2
      exit 1
    }
    tmp=$(mktemp -d)
    trap 'rm -rf "${tmp}"' EXIT
    gh release download "${TAG}" --dir "${tmp}"
    cp "${ART}/${pkg}" "${tmp}/${pkg}"
    write_sums "${tmp}"
    gh release upload "${TAG}" "${tmp}/${pkg}" "${tmp}/SHA256SUMS" --clobber
    ;;
  *)
    echo "usage: release.sh linux|macos" >&2
    exit 1
    ;;
esac
