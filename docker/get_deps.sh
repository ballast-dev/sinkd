#!/usr/bin/env bash
set -euo pipefail

toolchain() {
    rustup default 1.100.1 
    rustup target add "$(uname -m)-unknown-linux-musl"
    rustup component add clippy --toolchain 1.100.1
}

perms() {
    # needed?
    useradd -m build
    echo 'build ALL=(ALL) NOPASSWD: ALL' >/etc/sudoers.d/build
    mkdir -p /usr/local/cargo
    chmod -R a+rX /usr/local/rustup /usr/local/cargo
}

alpine() {
    apk add --no-cache \
        ca-certificates \
        curl \
        libdbus-1-dev \
        musl-dev \
        musl-tools \
        openssh \
        tcpdump
}

archlinux() {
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
    rm -rf /var/lib/pacman/sync/*
}

debian() {
    # Docker runs this as root. GitHub-hosted runners are the unprivileged runner user.
    if [[ $(id -u) -eq 0 ]]; then
        DEBIAN_FRONTEND=noninteractive apt-get "$@"
    else
        sudo DEBIAN_FRONTEND=noninteractive apt-get "$@"
    fi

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

    if [[ $(id -u) -eq 0 ]]; then
        rm -rf /var/lib/apt/lists/*
    else
        sudo rm -rf /var/lib/apt/lists/*
    fi
}

main() {
    case "$1" in
        alpine) alpine ;;
        arch) archlinux ;;
        debian) debian ;;
        *) echo "unknown kind $1" >&2; exit 1 ;;
    esac
    toolchain
    perms
}

main "$@"
