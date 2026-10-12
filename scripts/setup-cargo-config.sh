#!/usr/bin/env bash
# setup-cargo-config.sh — write machine-specific .cargo/config.toml + /tmp/avio-env.sh.
#
# Strategy (learned the hard way on this box):
# - Base packages live in ~/.nix-profile (setup-native.sh), but multi-output
#   `-dev` outputs do NOT link their .pc files into the profile reliably
#   (ffmpeg-full.dev silently no-ops, vulkan-loader.dev errors with
#   "bad meta.outputsToInstall"). So .pc dirs are composed from BOTH the
#   profile AND queried store out-paths — never hardcoded /nix/store hashes
#   (they move on env resets; we re-query every run from the pinned channel).
# - No GC runs on this box (pre-reset store paths survived), so direct store
#   references are safe; bootstrap re-queries them after every reset anyway.
#
# The file is gitignored (machine-specific). CI deletes it (see .github/workflows/ci.yml).
set -euo pipefail

unset LD_AUDIT || true
unset REPLIT_LD_AUDIT || true
export PATH="$HOME/.nix-profile/bin:$PATH"

PINNED="$HOME/.nix-defexpr/channels/nixpkgs-stable-25_05"
if [ -f "$PINNED/default.nix" ] || [ -d "$PINNED/pkgs" ]; then
    CHANNEL="$PINNED"
else
    echo "[setup-cargo-config] WARN: $PINNED missing, falling back to <nixpkgs>"
    CHANNEL="<nixpkgs>"
fi

# Query one output store path: outpath <attr> <output-name>; empty = not found.
# Pure bash, no pipes (pipefail+set -e killed two earlier variants). Handles
# both shapes nix prints: keyed segments (`dev=/nix/...`, any position) and
# the bare default output (`;/nix/store/...` with no key, e.g. alsa-lib's out).
# Callers MUST append `|| true` (empty string = not found, handled by callers).
outpath() {
    local out seg v=""
    out="$(nix-env -f "$CHANNEL" -qaP --out-path -A "$1" 2>/dev/null)" || return 1
    out="${out//;/ }"
    for seg in $out; do
        case "$seg" in
            "$2="*) v="${seg#*=}" ;;
        esac
    done
    if [ -z "$v" ] && [ "$2" = out ]; then
        # Bare default output only ever means `out`; any other key stays empty.
        for seg in $out; do
            case "$seg" in
                /nix/store/*) v="$seg" ;;
            esac
        done
    fi
    printf '%s' "$v"
}

echo "[setup-cargo-config] querying store out-paths from $CHANNEL …"
FFMPEG_DEV="$(outpath ffmpeg-full dev || true)"
FFMPEG_LIB="$(outpath ffmpeg-full lib || true)"
ALSA_DEV="$(outpath alsa-lib dev || true)"
ALSA_OUT="$(outpath alsa-lib out || true)"
VULKAN_DEV="$(outpath vulkan-loader dev || true)"
VULKAN_LIB="$(outpath vulkan-loader lib || true)"
[ -z "$VULKAN_LIB" ] && VULKAN_LIB="$(outpath vulkan-loader out || true)"
LIBVA_DEV="$(outpath libva dev || true)"
LIBVA_LIB="$(outpath libva lib || true)"
[ -z "$LIBVA_LIB" ] && LIBVA_LIB="$(outpath libva out || true)"
PLACEBO_DEV="$(outpath libplacebo dev || true)"
[ -z "$PLACEBO_DEV" ] && PLACEBO_DEV="$(outpath libplacebo out || true)"
PLACEBO_LIB="$(outpath libplacebo lib || true)"
[ -z "$PLACEBO_LIB" ] && PLACEBO_LIB="$(outpath libplacebo out || true)"
CLANG_LIB="$(outpath llvmPackages.libclang lib || true)"
# ALSA dev may not be realized on a fresh box (nothing links it by default):
# best-effort realize from the binary cache so the optional cpal-output
# feature can build. Failure is tolerated (default builds never need ALSA).
if [ -n "${ALSA_DEV:-}" ] && [ ! -d "$ALSA_DEV/lib/pkgconfig" ]; then
    nix-store --realise "$ALSA_DEV" >/dev/null 2>&1 || true
fi

# --- collect .pc dirs (profile first, then store dev outputs) ---
PKG_DIRS=()
for d in "$HOME/.nix-profile/lib/pkgconfig" "$HOME/.nix-profile/share/pkgconfig" \
         "$FFMPEG_DEV/lib/pkgconfig" "$VULKAN_DEV/lib/pkgconfig" "$ALSA_DEV/lib/pkgconfig" \
         "$LIBVA_DEV/lib/pkgconfig" "$PLACEBO_DEV/lib/pkgconfig"; do
    if [ -n "$d" ] && [ -d "$d" ]; then
        PKG_DIRS+=("$d")
    else
        echo "[setup-cargo-config] WARN: no pkgconfig dir at '${d:-<empty query>}'"
    fi
done
[ "${#PKG_DIRS[@]}" -gt 0 ] || { echo "[setup-cargo-config] ERROR: no pkgconfig dirs found" >&2; exit 1; }
PKG_JOINED="$(IFS=:; echo "${PKG_DIRS[*]}")"

# --- libclang (bindgen for ffmpeg-sys-next) ---
LIBCLANG=""
if [ -n "${CLANG_LIB:-}" ] && ls "$CLANG_LIB"/lib/libclang.so* >/dev/null 2>&1; then
    LIBCLANG="$CLANG_LIB/lib"
else
    cand="$(find "$HOME/.nix-profile" -maxdepth 6 -name 'libclang.so*' 2>/dev/null | head -1 || true)"
    [ -n "$cand" ] && LIBCLANG="$(dirname "$cand")"
fi
[ -n "$LIBCLANG" ] || { echo "[setup-cargo-config] ERROR: libclang not found (store query + profile)" >&2; exit 1; }

# --- bindgen system headers (ffmpeg-sys-next): clang resource dir + gcc + glibc.
# Single-dash -resource-dir/-isystem: bindgen rejects double-dash.
# gcc include comes from the live cc (no channel query needed); glibc dev too
# (queried — its headers are not in any profile). Verified pattern: workspace
# handoff §2.3 (there clang 17 / gcc 14; here clang 19 / gcc 15 — rediscovered).
CLANG_RES=""
for rd in "$CLANG_LIB"/lib/clang/*/; do
    if [ -f "${rd}include/stdint.h" ]; then CLANG_RES="$rd"; break; fi
done
GCC_INC="$(cc -print-file-name=include 2>/dev/null || true)"
GLIBC_DEV="$(outpath glibc dev || true)"
BINDGEN_ARGS=""
if [ -n "$CLANG_RES" ] && [ -d "$GCC_INC" ] && [ -f "$GLIBC_DEV/include/stdio.h" ]; then
    BINDGEN_ARGS="-resource-dir=$CLANG_RES -isystem $GCC_INC -isystem $GLIBC_DEV/include"
else
    echo "[setup-cargo-config] WARN: incomplete bindgen headers (res=$CLANG_RES gcc=$GCC_INC glibc=$GLIBC_DEV) — bindgen may fail on stdint.h"
fi

# --- cc (hash moves every reset — always discover via which) ---
CC_BIN="$(command -v cc || true)"
[ -n "$CC_BIN" ] || { echo "[setup-cargo-config] ERROR: no cc on PATH" >&2; exit 1; }

mkdir -p .cargo
cat > .cargo/config.toml <<EOF
# MACHINE-SPECIFIC, GENERATED — do not commit (gitignored).
# Regenerate with ./scripts/setup-cargo-config.sh after env resets.
# See docs/03-environment.md for the PKG_CONFIG_PATH_FOR_TARGET lesson.
[env]
# Both: the pkg-config crate (0.3.x) forwards plain PKG_CONFIG_PATH to the
# child probe and does NOT read PKG_CONFIG_PATH_FOR_TARGET (display-only hint).
# _FOR_TARGET is kept for the Replit/Nix convention and other consumers.
PKG_CONFIG_PATH = { value = "$PKG_JOINED", force = true }
PKG_CONFIG_PATH_FOR_TARGET = { value = "$PKG_JOINED", force = true }
LIBCLANG_PATH = { value = "$LIBCLANG", force = true }
BINDGEN_EXTRA_CLANG_ARGS = { value = "$BINDGEN_ARGS", force = true }
CC = { value = "$CC_BIN", force = true }

# So 'cargo xtask <cmd>' works as documented (AGENTS.md, docs).
[alias]
xtask = "run -p xtask --"
EOF

# --- per-shell env helper (lives in /tmp: wiped on reset, recreated here) ---
# LD_LIBRARY_PATH covers the ffmpeg lib dir: ffmpeg-feature test binaries
# link libav* dynamically and fail at RUNTIME without it (found 2026-10 via
# agent/decode-meta: `libavutil.so.59: cannot open shared object file`).
FFMPEG_LIBDIR_SUFFIX=""
if [ -n "${FFMPEG_LIB:-}" ] && [ -d "$FFMPEG_LIB/lib" ]; then
    FFMPEG_LIBDIR_SUFFIX="export LD_LIBRARY_PATH=\"$FFMPEG_LIB/lib:\${LD_LIBRARY_PATH:-}\""
fi
# Same for ALSA OUT lib (cpal test binaries link libasound dynamically).
if [ -n "${ALSA_OUT:-}" ] && [ -d "$ALSA_OUT/lib" ]; then
    FFMPEG_LIBDIR_SUFFIX="$FFMPEG_LIBDIR_SUFFIX
export LD_LIBRARY_PATH=\"$ALSA_OUT/lib:\${LD_LIBRARY_PATH:-}\""
fi
# Same for the link-time native libs the engine .so needs at RUNTIME
# (C-harness binaries dlopen libva/vulkan/placebo through it; found
# 2026-10-12 when a degraded post-reset profile dropped them and the
# libengine_ffi.so link failed on -lva/-lva-drm).
for _lib in "$LIBVA_LIB" "$VULKAN_LIB" "$PLACEBO_LIB"; do
    if [ -n "${_lib:-}" ] && [ -d "$_lib/lib" ]; then
        FFMPEG_LIBDIR_SUFFIX="$FFMPEG_LIBDIR_SUFFIX
export LD_LIBRARY_PATH=\"$_lib/lib:\${LD_LIBRARY_PATH:-}\""
    fi
done
cat > /tmp/avio-env.sh <<EOF
# Generated by scripts/setup-cargo-config.sh — source in every new shell.
unset LD_AUDIT
unset REPLIT_LD_AUDIT
export PATH="\$HOME/.cargo/bin:\$HOME/.nix-profile/bin:\$PATH"
$FFMPEG_LIBDIR_SUFFIX
EOF

echo "[setup-cargo-config] wrote .cargo/config.toml:"
cat .cargo/config.toml
echo "[setup-cargo-config] probing native libs through the pinned path:"
export PKG_CONFIG_PATH="$PKG_JOINED"
pkg-config --modversion libavcodec libva libva-drm vulkan libplacebo
echo "[setup-cargo-config] wrote /tmp/avio-env.sh — source it in new shells: source /tmp/avio-env.sh"
echo "[setup-cargo-config] OK"
