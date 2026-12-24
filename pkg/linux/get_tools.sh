#!/usr/bin/env bash
set -euo pipefail

ARCH=$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/')
curl -fsSL -o /usr/local/bin/bump "https://github.com/krakjn/bump/releases/download/v9.3.1/bump-linux-${ARCH}"
chmod 755 /usr/local/bin/bump
curl -fsSL https://reflect.ballast.dev/install.sh | sh