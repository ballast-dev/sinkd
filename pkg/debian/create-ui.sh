#!/usr/bin/env bash
# Build a .deb into pkg/artifacts/.
# The binary is a normal release build. The window system and Vulkan stay dynamic.
# Version is `bump print` from https://github.com/krakjn/bump (bump.toml).
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "dpkg-deb not found. Install dpkg-dev (e.g. apt install dpkg-dev)." >&2
  exit 1
fi

if ! command -v bump >/dev/null 2>&1; then
  echo "bump not found. Install bump (https://github.com/krakjn/bump) and ensure it is on PATH." >&2
  exit 1
fi

VERSION=$(bump print "${ROOT}/bump.toml")

DEB_ARCH=$(dpkg --print-architecture)
case "${DEB_ARCH}" in
  amd64|arm64) ;;
  *) echo "unsupported architecture ${DEB_ARCH}" >&2; exit 1 ;;
esac

OUT="${ROOT}/pkg/artifacts"
mkdir -p "${OUT}"

TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT}/target}"
HOST=$(rustc --print host-tuple)
BIN="${SINKD_UI_BIN:-}"
if [[ -z "${BIN}" ]]; then
  for candidate in "${TARGET_DIR}/${HOST}/release/sinkd-ui" "${TARGET_DIR}/release/sinkd-ui"; do
    if [[ -f "${candidate}" ]]; then
      BIN="${candidate}"
      break
    fi
  done
fi
if [[ ! -f "${BIN}" ]]; then
  echo "Building sinkd-ui"
  (cd "${ROOT}" && cargo build -p sinkd-ui --release --locked --target "${HOST}")
  BIN="${TARGET_DIR}/${HOST}/release/sinkd-ui"
fi
if [[ ! -f "${BIN}" ]]; then
  echo "Missing binary at ${BIN}." >&2
  exit 1
fi

# Packages that own the shared libraries this binary links or opens by name.
# wgpu and winit dlopen Vulkan, Wayland, and X11, so those never show up in ldd.
depends() {
  local pkg seen="" soname path
  add() {
    path=$1
    [[ -f "${path}" ]] || return 0
    # Ubuntu usrmerge: ldd/ldconfig report /lib/..., dpkg owns /usr/lib/...
    path=$(readlink -f "${path}")
    pkg=$(dpkg -S "${path}" 2>/dev/null | head -1 | cut -d: -f1 | cut -d, -f1 || true)
    [[ -z "${pkg}" ]] && return 0
    case " ${seen} " in
      *" ${pkg} "*) return 0 ;;
    esac
    seen+=" ${pkg}"
  }
  while read -r soname _ path _; do
    case "${soname}" in
      linux-vdso.so.*|ld-linux*.so.*|libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|libresolv.so.*|libgcc_s.so.*)
        continue
        ;;
    esac
    add "${path}"
  done < <(ldd "${BIN}")
  for soname in \
    libvulkan.so.1 \
    libwayland-client.so.0 \
    libwayland-egl.so.1 \
    libxkbcommon.so.0 \
    libxkbcommon-x11.so.0 \
    libX11.so.6 \
    libX11-xcb.so.1 \
    libXcursor.so.1
  do
    path=$(ldconfig -p 2>/dev/null | awk -v name="${soname}" '$1 == name { print $NF; exit }')
    add "${path}"
  done
  echo "${seen# }" | tr ' ' ',' | sed 's/,/, /g'
}

DEPENDS=$(depends)

STAGE=$(mktemp -d)
cleanup() { rm -rf "${STAGE}"; }
trap cleanup EXIT

install -d \
  "${STAGE}/usr/bin" \
  "${STAGE}/usr/share/applications" \
  "${STAGE}/etc/xdg/autostart" \
  "${STAGE}/usr/share/icons/hicolor/scalable/apps" \
  "${STAGE}/usr/share/doc/sinkd-ui" \
  "${STAGE}/DEBIAN"

install "${BIN}" "${STAGE}/usr/bin/sinkd-ui"
install -m 644 "${ROOT}/pkg/desktop/sinkd-ui.desktop" "${STAGE}/usr/share/applications/sinkd-ui.desktop"
install -m 644 "${ROOT}/pkg/desktop/sinkd-ui-autostart.desktop" "${STAGE}/etc/xdg/autostart/sinkd-ui.desktop"
install -m 644 "${ROOT}/sinkd-ui/assets/brand/mark.svg" "${STAGE}/usr/share/icons/hicolor/scalable/apps/sinkd-ui.svg"
for size in 22 32 48 64 128 256 512; do
  install -d "${STAGE}/usr/share/icons/hicolor/${size}x${size}/apps"
  install -m 644 "${ROOT}/sinkd-ui/assets/brand/${size}.png" \
    "${STAGE}/usr/share/icons/hicolor/${size}x${size}/apps/sinkd-ui.png"
done
install -m 644 "${ROOT}/LICENSE" "${STAGE}/usr/share/doc/sinkd-ui/copyright"

cat >"${STAGE}/DEBIAN/control" <<EOF
Package: sinkd-ui
Version: ${VERSION}
Architecture: ${DEB_ARCH}
Maintainer: Tony <krakjn@gmail.com>
Homepage: https://sinkd.ballast.dev
Depends: ${DEPENDS:+${DEPENDS}, }sinkd
Section: utils
Priority: optional
Description: Desktop controller for the sinkd client
 Browse the hub, preview files, and start or stop the local sinkd client.
EOF

dpkg-deb --root-owner-group --build "${STAGE}" "${OUT}/sinkd-ui_${VERSION}_${DEB_ARCH}.deb"
echo "Wrote ${OUT}/sinkd-ui_${VERSION}_${DEB_ARCH}.deb"
