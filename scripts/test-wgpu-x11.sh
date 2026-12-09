#!/usr/bin/env bash
# Strict, reproducible Linux Vulkan graphical coverage. No capability skips.
# Debian/Ubuntu prerequisites:
# apt-get install xvfb xauth libxkbcommon-x11-0 mesa-vulkan-drivers vulkan-tools imagemagick
set -euo pipefail
cd "$(dirname "$0")/.."
for tool in cargo xvfb-run vulkaninfo import timeout; do
    command -v "$tool" >/dev/null || {
        echo "Missing $tool. Install Rust or the packages listed at the top of $0." >&2
        exit 1
    }
done
# Ubuntu 24.04 and Debian use different architecture suffixes. Select only
# Lavapipe, never silently use a host GPU or a different installed ICD.
icd="${MEDIA_LAVAPIPE_ICD:-}"
if [[ -z "$icd" ]]; then
    for candidate in /usr/share/vulkan/icd.d/lvp_icd*.json; do
        if [[ -f "$candidate" ]]; then icd="$candidate"; break; fi
    done
fi
[[ -f "$icd" ]] || {
    echo "Lavapipe ICD missing. Install mesa-vulkan-drivers or set MEDIA_LAVAPIPE_ICD." >&2
    exit 1
}
export VK_DRIVER_FILES="$icd" VK_ICD_FILENAMES="$icd"
export WINIT_UNIX_BACKEND=x11
runtime="$(mktemp -d)"
trap 'rm -rf "$runtime"' EXIT
chmod 700 "$runtime"
export XDG_RUNTIME_DIR="$runtime"
# Prebuild so the example subprocess timeout measures playback, not compilation.
cargo build --locked -p wgpu-video --features vulkan --example play_wgpu
xvfb-run -a -s "-screen 0 1024x768x24" bash -euo pipefail -c '
    vulkaninfo --summary > "$XDG_RUNTIME_DIR/vulkan.txt" 2>&1
    cat "$XDG_RUNTIME_DIR/vulkan.txt"
    if ! grep -Eq "llvmpipe|lavapipe" "$XDG_RUNTIME_DIR/vulkan.txt"; then
        echo "Expected Mesa software Vulkan; check MEDIA_LAVAPIPE_ICD." >&2
        exit 1
    fi
    timeout 180s cargo test --locked -p wgpu-video --features vulkan \
        --test graphical -- --nocapture --test-threads=1
'
