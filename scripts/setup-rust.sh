#!/usr/bin/env bash
# setup-rust.sh — rustup stable toolchain (NOT Nix cargo).
# Idempotent. Source: workspace handoff §2.1.
set -euo pipefail

unset LD_AUDIT || true
unset REPLIT_LD_AUDIT || true
export PATH="$HOME/.cargo/bin:$PATH"

if command -v rustup >/dev/null 2>&1 && rustup toolchain list 2>/dev/null | grep -q stable; then
    echo "[setup-rust] rustup stable already installed"
else
    echo "[setup-rust] installing rustup stable (bashrc amend failure is harmless: ~/.bashrc is read-only)…"
    curl -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh
    sh /tmp/rustup-init.sh -y --default-toolchain stable --profile default || true
fi

export PATH="$HOME/.cargo/bin:$PATH"
rustup default stable
rustc --version
cargo --version
echo "[setup-rust] OK"
