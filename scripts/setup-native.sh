#!/usr/bin/env bash
# setup-native.sh — native libs via nix-env (no apt on this box).
# Idempotent: nix-env -iA is a no-op when already installed.
# Full package rationale: docs/03-environment.md (Reference script section).
#
# Channel pin: the pinned stable-25_05 channel ships the versions docs/
# expects (ffmpeg 7.1, libplacebo 7.x, libva 2.22, vulkan-loader 1.4.x).
# The bare `nixpkgs` entry on this box is ANCIENT (ffmpeg 4.4, clang 7,
# libplacebo 3.x) and will NOT compile this repo — never install from it.
set -euo pipefail

unset LD_AUDIT || true
unset REPLIT_LD_AUDIT || true
export PATH="$HOME/.nix-profile/bin:$PATH"

PINNED="$HOME/.nix-defexpr/channels/nixpkgs-stable-25_05"
if [ -f "$PINNED/default.nix" ] || [ -d "$PINNED/pkgs" ]; then
    CHANNEL="$PINNED"
    echo "[setup-native] channel: $CHANNEL"
else
    echo "[setup-native] WARN: $PINNED missing, falling back to <nixpkgs> (versions may be wrong)"
    CHANNEL="<nixpkgs>"
fi

# Attribute paths relative to the channel file (no `nixpkgs.` prefix with -f).
PKGS=(
    ffmpeg-full
    llvmPackages.libclang
    libva
    vulkan-loader
    vulkan-headers
    libplacebo
    pkg-config
    xorg.libxcb
    wayland
)

for p in "${PKGS[@]}"; do
    echo "[setup-native] nix-env -f $CHANNEL -iA $p"
    if ! nix-env -f "$CHANNEL" -iA "$p"; then
        echo "[setup-native] WARN: install of $p failed; searching channel for rename…"
        nix-env -f "$CHANNEL" -qaP ".*$(basename "$p" | sed 's/.*\.//').*" | head -5 || true
        exit 1
    fi
done

# Extra outputs whose .pc files must link into the profile (base installs do
# NOT link them; interop/build.rs probes libva-drm). Observed 2026-10: these
# links can roll back across a server restart, so re-ensure them every run.
for p in libva.dev; do
    echo "[setup-native] nix-env -f $CHANNEL -iA $p (extra output)"
    nix-env -f "$CHANNEL" -iA "$p" || echo "[setup-native] WARN: extra output $p failed (only needed for its .pc files)"
done

echo "[setup-native] versions:"
export PKG_CONFIG_PATH="$HOME/.nix-profile/lib/pkgconfig:$HOME/.nix-profile/share/pkgconfig"
pkg-config --modversion libavcodec libva vulkan libplacebo || true
echo "[setup-native] OK"
