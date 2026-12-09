#!/usr/bin/env bash
# Strict, reproducible Linux Vulkan graphical coverage. No capability skips.
# Debian/Ubuntu prerequisites:
# apt-get install xvfb xauth libxkbcommon-x11-0 mesa-vulkan-drivers vulkan-tools imagemagick
set -euo pipefail
cd "$(dirname "$0")/.."
for tool in cargo xvfb-run vulkaninfo import timeout stat mktemp; do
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
# Ignore inherited TMPDIR: a writable, non-sticky shared parent permits
# replacement of another account's directory entry even when it has mode 0700.
parent=/tmp
[[ -d "$parent" && ! -L "$parent" && "$(stat -c %u "$parent")" == 0 ]] || {
    echo "Tests require a real, root-owned /tmp directory." >&2
    exit 1
}
mode="$(stat -c %a "$parent")"
(( (8#$mode & 0022) == 0 || (8#$mode & 01000) != 0 )) || {
    echo "Tests require a sticky bit on group/other-writable /tmp." >&2
    exit 1
}
umask 077
runtime="$(mktemp -d "$parent/media-wgpu.XXXXXXXXXX")"
trap 'rm -rf "$runtime"' EXIT
# mktemp creates mode 0700 atomically; no pathname-based chmod is needed.
export XDG_RUNTIME_DIR="$runtime" TMPDIR="$runtime"
# Prebuild so the example subprocess timeout measures playback, not compilation.
cargo build --locked -p wgpu-video --features vulkan --example play_wgpu
xvfb-run -a -s "-screen 0 1024x768x24" bash -euo pipefail -c '
    info="$(vulkaninfo --summary 2>&1)"
    printf "%s\\n" "$info"
    if ! grep -Eq "llvmpipe|lavapipe" <<< "$info"; then
        echo "Expected Mesa software Vulkan; check MEDIA_LAVAPIPE_ICD." >&2
        exit 1
    fi
    timeout 180s cargo test --locked -p wgpu-video --features vulkan \
        --test graphical -- --nocapture --test-threads=1
'
