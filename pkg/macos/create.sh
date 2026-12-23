#!/usr/bin/env bash
# Assemble sinkd.app, ad-hoc sign it, and wrap a drag-to-Applications dmg.
# codesign and hdiutil are macOS. STAGE_ONLY=1 stops after the .app, for a layout check.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
OUT="${ROOT}/pkg/artifacts"
mkdir -p "${OUT}"

if command -v bump >/dev/null 2>&1; then
  VERSION=$(bump print "${ROOT}/bump.toml")
  VERSION=${VERSION#v}
else
  VERSION=0.0.0
fi

HOST=$(rustc --print host-tuple)
UI="${SINKD_UI_BIN:-}"
if [[ -z "${UI}" ]]; then
  for candidate in \
    "${CARGO_TARGET_DIR:-${ROOT}/target}/${HOST}/release/sinkd-ui" \
    "${ROOT}/target/${HOST}/release/sinkd-ui" \
    "${ROOT}/target/release/sinkd-ui"; do
    if [[ -f "${candidate}" ]]; then
      UI="${candidate}"
      break
    fi
  done
fi
UI="${UI:-${CARGO_TARGET_DIR:-${ROOT}/target}/${HOST}/release/sinkd-ui}"
SINKD_BIN="${SINKD_BIN:-$(which sinkd)}"
SINKD_SRV_BIN="${SINKD_SRV_BIN:-$(which sinkd-srv)}"

pick() {
  local name=$1
  local given=$2
  if [[ -n "${given}" && -f "${given}" ]]; then
    printf '%s\n' "${given}"
    return
  fi
  local candidate
  for candidate in \
    "${CARGO_TARGET_DIR:-${ROOT}/target}/${HOST}/release/${name}" \
    "${ROOT}/target/${HOST}/release/${name}" \
    "${ROOT}/target/release/${name}"; do
    if [[ -f "${candidate}" ]]; then
      printf '%s\n' "${candidate}"
      return
    fi
  done
  echo "missing ${name}; set ${name} path" >&2
  exit 1
}

if [[ ! -f "${UI}" ]]; then
  echo "Building ${UI}"
  (cd "${ROOT}" && cargo build -p sinkd-ui --release --locked --target aarch64-apple-darwin)
fi
[[ -f "${UI}" ]] || {
  echo "Missing sinkd-ui at ${UI}" >&2
  exit 1
}
SINKD_BIN=$(pick sinkd "${SINKD_BIN}")
SINKD_SRV_BIN=$(pick sinkd-srv "${SINKD_SRV_BIN}")

STAGE=$(mktemp -d)
trap 'rm -rf "${STAGE}"' EXIT
APP="${STAGE}/sinkd.app"
mkdir -p "${APP}/Contents/MacOS" "${APP}/Contents/Resources"
cp "${UI}" "${APP}/Contents/MacOS/sinkd-ui"
cp "${SINKD_BIN}" "${APP}/Contents/MacOS/sinkd"
cp "${SINKD_SRV_BIN}" "${APP}/Contents/MacOS/sinkd-srv"
chmod 755 "${APP}/Contents/MacOS/"*
cp "${ROOT}/sinkd-ui/assets/brand/sinkd.icns" "${APP}/Contents/Resources/sinkd.icns"

cat >"${APP}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>sinkd</string>
  <key>CFBundleDisplayName</key><string>sinkd</string>
  <key>CFBundleIdentifier</key><string>dev.ballast.sinkd</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>sinkd-ui</string>
  <key>CFBundleIconFile</key><string>sinkd</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

for bin in sinkd-ui sinkd sinkd-srv; do
  [[ -x "${APP}/Contents/MacOS/${bin}" ]] || {
    echo "app is missing ${bin}" >&2
    exit 1
  }
done
[[ -f "${APP}/Contents/Info.plist" ]] || {
  echo "app is missing Info.plist" >&2
  exit 1
}
[[ -f "${APP}/Contents/Resources/sinkd.icns" ]] || {
  echo "app is missing sinkd.icns" >&2
  exit 1
}

if [[ -n "${STAGE_ONLY:-}" ]]; then
  DEST="${OUT}/sinkd.app"
  rm -rf "${DEST}"
  cp -R "${APP}" "${DEST}"
  echo "Wrote ${DEST}"
  exit 0
fi

if [[ "$(uname -s)" != Darwin ]]; then
  echo "dmg needs macOS (codesign, hdiutil). Re-run with STAGE_ONLY=1 to check the app layout." >&2
  exit 1
fi

codesign --force --deep --sign - "${APP}"
ln -s /Applications "${STAGE}/Applications"
DMG="${OUT}/sinkd-${VERSION}-macos-arm64.dmg"
rm -f "${DMG}"
hdiutil create -volname sinkd -srcfolder "${STAGE}" -ov -format UDZO "${DMG}"
cp "${DMG}" "${OUT}/sinkd-macos-arm64.dmg"
echo "Wrote ${DMG}"
