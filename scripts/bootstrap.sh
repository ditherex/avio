#!/usr/bin/env bash
# bootstrap.sh — one-shot provision for a fresh box or after an env reset.
# Order: Rust → native libs → cargo config → mpv reference → verify.
# Idempotent — safe to re-run any time.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

./scripts/setup-rust.sh
./scripts/setup-native.sh
./scripts/setup-cargo-config.sh
source /tmp/avio-env.sh
./scripts/setup-mpv.sh
./scripts/setup-skills.sh
./scripts/verify.sh

echo ""
echo "Bootstrapped ✓. In every NEW shell run:  source /tmp/avio-env.sh"
