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

# A macOS reflect cannot run in the Alpine image.
if [[ $(uname -s) == Linux ]] && reflect=$(command -v reflect 2>/dev/null); then
  cp "$reflect" "$testdir/bin/reflect"
else
  docker run --rm sinkd-build:debian sh -c 'cat "$(command -v reflect)"' >"$testdir/bin/reflect"
fi
chmod +x "$testdir/bin"/*