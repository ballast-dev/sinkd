#!/usr/bin/env bash
set -euo pipefail

# Docker runs this as root. GitHub-hosted runners are the unprivileged runner user.
apt() {
  if [[ $(id -u) -eq 0 ]]; then
    DEBIAN_FRONTEND=noninteractive apt-get "$@"
  else
    sudo DEBIAN_FRONTEND=noninteractive apt-get "$@"
  fi
}

apt update -qq
apt install -y --no-install-recommends \
    ca-certificates \
    clang \
    curl \
    dpkg-dev \
    libclang-dev \
    libdbus-1-dev \
    libvulkan-dev \
    libwayland-dev \
    libx11-dev \
    libx11-xcb-dev \
    libxcursor-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    musl-tools \
    pkg-config

rustup default 1.100.1
rustup target add "$(uname -m)-unknown-linux-musl"
rustup component add clippy --toolchain 1.100.1

if [[ $(id -u) -eq 0 ]]; then
  rm -rf /var/lib/apt/lists/*
else
  sudo rm -rf /var/lib/apt/lists/*
fi
