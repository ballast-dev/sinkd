#!/usr/bin/env bash
# Collect release files into dist/ and write SHA256SUMS.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
VERSION=$(bump print "${ROOT}/bump.toml")
VERSION=${VERSION#v}
ART="${ROOT}/pkg/artifacts"
DIST="${ROOT}/dist"

need=(
  "sinkd_${VERSION}_amd64.deb"
  "sinkd_${VERSION}_arm64.deb"
  "sinkd-${VERSION}-1-x86_64.pkg.tar.zst"
  "sinkd-${VERSION}-1-aarch64.pkg.tar.zst"
  "sinkd-ui_${VERSION}_amd64.deb"
  "sinkd-ui_${VERSION}_arm64.deb"
  "sinkd-ui-${VERSION}-1-x86_64.pkg.tar.zst"
  "sinkd-ui-${VERSION}-1-aarch64.pkg.tar.zst"
  "sinkd-${VERSION}-macos-arm64.pkg"
  "sinkd-macos-arm64.pkg"
  "sinkd-${VERSION}-linux-x86_64.tar.gz"
  "sinkd-${VERSION}-linux-arm64.tar.gz"
  "sinkd-${VERSION}-macos-arm64.tar.gz"
)

missing=0
for name in "${need[@]}"; do
  if [[ ! -f "${ART}/${name}" ]]; then
    echo "missing ${ART}/${name}" >&2
    missing=1
  fi
done
if [[ "${missing}" -ne 0 ]]; then
  echo "run: just pkg build" >&2
  exit 1
fi

rm -rf "${DIST}"
mkdir -p "${DIST}"
for name in "${need[@]}"; do
  cp "${ART}/${name}" "${DIST}/${name}"
done

(
  cd "${DIST}"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- * > SHA256SUMS
  else
    shasum -a 256 -- * > SHA256SUMS
  fi
)
echo "Wrote ${DIST} (${#need[@]} files + SHA256SUMS)"
