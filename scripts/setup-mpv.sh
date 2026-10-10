#!/usr/bin/env bash
# setup-mpv.sh — clone the authoritative mpv reference to ../mpv (sibling of this repo).
# All docs reference it as ../mpv (docs/README.md conventions).
# Idempotent: pulls (fast-forward only) when already cloned.
set -euo pipefail

MPV_URL="${MPV_URL:-https://github.com/mpv-player/mpv.git}"
# Resolve sibling dir regardless of CWD: <repo-root>/../mpv
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="$ROOT/../mpv"

if [ -d "$DEST/.git" ]; then
    echo "[setup-mpv] ../mpv exists — fast-forward pull…"
    git -C "$DEST" pull --ff-only || echo "[setup-mpv] WARN: pull failed (offline or diverged); keeping existing checkout"
else
    echo "[setup-mpv] cloning $MPV_URL → $DEST (depth 1)…"
    git clone --depth 1 "$MPV_URL" "$DEST"
    echo "[setup-mpv] for full history later: git -C $DEST fetch --unshallow"
fi

echo "[setup-mpv] checkout:"
git -C "$DEST" log --oneline -1
ls "$DEST" | head -20
echo "[setup-mpv] OK — reference available at ../mpv (docs expect this path)"
