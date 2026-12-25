#!/usr/bin/env bash
# Assemble sinkd.app, ad-hoc sign it, and wrap a macOS installer .pkg.
# Also writes the CLI tarball install.sh expects.
# codesign, pkgbuild, and productbuild are macOS. STAGE_ONLY=1 stops after the .app.
set -euo pipefail
export COPYFILE_DISABLE=1

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
OUT="${ROOT}/pkg/artifacts"
mkdir -p "${OUT}"

if [[ "$(uname -s)" == Darwin ]]; then
  python3 "${ROOT}/sinkd-ui/assets/brand/build-macos-icon.py"
fi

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
  echo "pkg needs macOS (codesign, pkgbuild, productbuild). Re-run with STAGE_ONLY=1 to check the app layout." >&2
  exit 1
fi

codesign --force --deep --sign - "${APP}"

PAYLOAD="${STAGE}/payload"
mkdir -p "${PAYLOAD}/Applications" "${PAYLOAD}/usr/local/bin"
cp -R "${APP}" "${PAYLOAD}/Applications/sinkd.app"
cp "${SINKD_BIN}" "${PAYLOAD}/usr/local/bin/sinkd"
cp "${SINKD_SRV_BIN}" "${PAYLOAD}/usr/local/bin/sinkd-srv"
chmod 755 "${PAYLOAD}/usr/local/bin/sinkd" "${PAYLOAD}/usr/local/bin/sinkd-srv"

SCRIPTS="${STAGE}/scripts"
mkdir -p "${SCRIPTS}"
cat >"${SCRIPTS}/postinstall" <<'EOF'
#!/bin/sh
mkdir -p /usr/local/bin
exit 0
EOF
chmod 755 "${SCRIPTS}/postinstall"

COMPONENT="${STAGE}/sinkd-component.pkg"
pkgbuild \
  --root "${PAYLOAD}" \
  --identifier dev.ballast.sinkd \
  --version "${VERSION}" \
  --install-location / \
  --scripts "${SCRIPTS}" \
  "${COMPONENT}"

DIST="${STAGE}/Distribution.xml"
cat >"${DIST}" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>sinkd</title>
  <options customize="never" require-scripts="false" hostArchitectures="arm64"/>
  <choices-outline>
    <line choice="default"/>
  </choices-outline>
  <choice id="default" title="sinkd">
    <pkg-ref id="dev.ballast.sinkd"/>
  </choice>
  <pkg-ref id="dev.ballast.sinkd" version="${VERSION}" onConclusion="none">sinkd-component.pkg</pkg-ref>
</installer-gui-script>
EOF

PKG="${OUT}/sinkd-${VERSION}-macos-arm64.pkg"
rm -f "${PKG}"
productbuild --distribution "${DIST}" --package-path "${STAGE}" "${PKG}"
cp "${PKG}" "${OUT}/sinkd-macos-arm64.pkg"
echo "Wrote ${PKG}"

TAR_STAGE="${STAGE}/tar"
mkdir -p "${TAR_STAGE}"
cp "${SINKD_BIN}" "${TAR_STAGE}/sinkd"
cp "${SINKD_SRV_BIN}" "${TAR_STAGE}/sinkd-srv"
cp "${ROOT}/pkg/man/sinkd.1" "${ROOT}/pkg/man/sinkd-srv.1" "${TAR_STAGE}/"
TAR="${OUT}/sinkd-${VERSION}-macos-arm64.tar.gz"
rm -f "${TAR}"
tar -C "${TAR_STAGE}" -czf "${TAR}" sinkd sinkd-srv sinkd.1 sinkd-srv.1
echo "Wrote ${TAR}"
