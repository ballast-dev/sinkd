#!/usr/bin/env python3
"""Build sinkd.icns and window PNGs from a square Mac icon master."""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

try:
    from PIL import Image
except ImportError:
    print("build-macos-icon.py needs Pillow: pip install pillow", file=sys.stderr)
    sys.exit(1)

BRAND_DIR = Path(__file__).resolve().parent
DEFAULT_SRC = BRAND_DIR / "decent-gray-bg.png"

ICONSET_SIZES: dict[str, int] = {
    "icon_16x16.png": 16,
    "icon_16x16@2x.png": 32,
    "icon_32x32.png": 32,
    "icon_32x32@2x.png": 64,
    "icon_128x128.png": 128,
    "icon_128x128@2x.png": 256,
    "icon_256x256.png": 256,
    "icon_256x256@2x.png": 512,
    "icon_512x512.png": 512,
    "icon_512x512@2x.png": 1024,
}


def fit_square(im: Image.Image) -> Image.Image:
    """Pad the master to a square with its corner color. The source already has buffer."""
    rgba = im.convert("RGBA")
    w, h = rgba.size
    side = max(w, h)
    if w == h:
        return rgba
    canvas = Image.new("RGBA", (side, side), rgba.getpixel((0, 0)))
    canvas.paste(rgba, ((side - w) // 2, (side - h) // 2))
    return canvas


def write_outputs(composed: Image.Image) -> None:
    icns_path = BRAND_DIR / "sinkd.icns"
    window_png = BRAND_DIR / "mac-256.png"
    composed.resize((256, 256), Image.Resampling.LANCZOS).save(window_png)

    if sys.platform != "darwin":
        print("iconutil needs macOS; wrote mac-256.png only", file=sys.stderr)
        return

    if not shutil.which("iconutil"):
        raise SystemExit("iconutil not found (macOS only)")

    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "sinkd.iconset"
        iconset.mkdir()
        for name, size in ICONSET_SIZES.items():
            composed.resize((size, size), Image.Resampling.LANCZOS).save(iconset / name)
        subprocess.run(
            ["iconutil", "-c", "icns", str(iconset), "-o", str(icns_path)],
            check=True,
        )
    print(f"Wrote {icns_path}")


def main() -> None:
    src = Path(os.environ.get("SINKD_MAC_ICON_SRC", DEFAULT_SRC))
    if not src.is_file():
        raise SystemExit(f"missing icon master: {src}")

    composed = fit_square(Image.open(src))
    write_outputs(composed)
    print(f"Wrote {BRAND_DIR / 'mac-256.png'}")


if __name__ == "__main__":
    main()