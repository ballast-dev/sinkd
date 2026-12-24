#!/usr/bin/env bash
set -euo pipefail
# Docker Desktop cannot apply Landlock, so pacman cannot drop to the alpm user.
grep -q '^DisableSandbox' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf
pacman -Syu --noconfirm --needed \
    base-devel \
    ca-certificates \
    clang \
    curl \
    dbus \
    libx11 \
    libxcursor \
    libxkbcommon \
    musl \
    pkgconf \
    rustup \
    sudo \
    vulkan-icd-loader \
    wayland

rustup default 1.100.1 
rustup target add "$(uname -m)-unknown-linux-musl"
rustup component add clippy --toolchain 1.100.1

useradd -m build
echo 'build ALL=(ALL) NOPASSWD: ALL' >/etc/sudoers.d/build
mkdir -p /usr/local/cargo
chmod -R a+rX /usr/local/rustup /usr/local/cargo
rm -rf /var/lib/pacman/sync/*