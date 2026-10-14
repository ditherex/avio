#!/usr/bin/env bash
# verify.sh — toolchain + native deps + baseline checks. Run at every session start.
# Fails fast with a diagnosis hint; see docs/03-environment.md on green baseline.
set -euo pipefail

unset LD_AUDIT || true
unset REPLIT_LD_AUDIT || true
export PATH="$HOME/.cargo/bin:$HOME/.nix-profile/bin:$PATH"

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "== toolchain =="
cargo --version || { echo "FAIL: no cargo — run ./scripts/bootstrap.sh"; exit 1; }
rustc --version

echo "== mpv reference =="
[ -d ../mpv/.git ] && git -C ../mpv log --oneline -1 || echo "WARN: ../mpv missing — run ./scripts/setup-mpv.sh"

echo "== opencode skills =="
[ -f opencode.json ] || [ -f opencode.jsonc ] || echo "WARN: no opencode.json — run ./scripts/setup-skills.sh"
[ -d .opencode/skills/rust-skills ] || echo "WARN: project skills missing — run ./scripts/setup-skills.sh"

echo "== native libs =="
if command -v pkg-config >/dev/null; then
    export PKG_CONFIG_PATH="$HOME/.nix-profile/lib/pkgconfig:$HOME/.nix-profile/share/pkgconfig"
    pkg-config --modversion libavcodec libva vulkan libplacebo || echo "WARN: a native lib is missing — run ./scripts/setup-native.sh + setup-cargo-config.sh"
else
    echo "WARN: pkg-config not on PATH — run ./scripts/setup-native.sh"
fi

echo "== baseline: cargo check --workspace (stub) =="
cargo check --workspace

echo "== baseline: cargo check --workspace --features linux-vaapi-vulkan,libplacebo =="
cargo check --workspace --features linux-vaapi-vulkan,libplacebo

echo "== header drift =="
cargo run -q -p xtask -- check-header

echo "[verify] ALL GREEN ✓"
