#!/usr/bin/env bash
set -euo pipefail
testdir=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$testdir/.." && pwd)

bash "$root/docker/build.sh" tar

case "$(uname -m)" in
  x86_64) tararch=x86_64; musl=x86_64-unknown-linux-musl ;;
  aarch64 | arm64) tararch=arm64; musl=aarch64-unknown-linux-musl ;;
  *) echo "unsupported arch $(uname -m)" >&2; exit 1 ;;
esac

release="$root/target/pkg-${tararch}-musl/${musl}/release"
mkdir -p "$testdir/bin"
cp "$release/sinkd" "$release/sinkd-srv" "$testdir/bin/"
chmod +x "$testdir/bin"/*