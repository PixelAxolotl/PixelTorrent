#!/usr/bin/env bash
set -euo pipefail
git submodule update --init --recursive
if ! command -v cargo >/dev/null && [[ ! -x "$HOME/.cargo/bin/cargo" ]]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
export PATH="$HOME/.cargo/bin:$PATH"
if command -v apt-get >/dev/null && [[ $EUID == 0 ]]; then
    apt-get update
    apt-get install -y build-essential cmake pkg-config libssl-dev libxkbcommon-x11-0 libgl1-mesa-dri libx11-xcb1 xdg-utils libnotify-bin libglib2.0-bin xvfb xauth
fi
cargo --version
