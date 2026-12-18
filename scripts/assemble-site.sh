#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
rm -rf _site
mkdir -p _site/assets
cp -R site/. _site/
brand="$(cd "$root/../assets/sinkd" && pwd)"
cp "$brand/svgs/decent-round-black-bg.svg" _site/favicon.svg
cp "$brand/svgs/decent-round-black-bg.svg" _site/assets/logo.svg
cp "$brand/svgs/_slim.svg" _site/assets/sinkd-slim.svg
cp "$brand/moonhouse.ttf" _site/assets/
