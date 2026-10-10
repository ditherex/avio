#!/usr/bin/env bash
# run.sh — build engine-ffi, regenerate fixtures, compile + run the C harnesses.
#
# Layout: binaries and fixtures live under <repo>/target/c-harness/ (target/
# is gitignored repo-wide; *.mp4 is gitignored too), so this script creates
# no tracked files. Fails loudly (non-zero + message) on any failed step or
# any failed harness assertion.
#
# Runtime linking: the engine cdylib needs nix-store FFmpeg/libplacebo/libva
# libs plus the compiler's nix glibc+gcc lib pair (headless VM recipe).
# NOTHING is hardcoded: gcc/libc store dirs come from the compiler driver
# (`cc -print-file-name=`), the archived channel glibc is re-queried from the
# pinned channel for the record (docs/archive/07-session-summary-2026-08.md),
# and every other NEEDED .so is resolved by constrained soname glob over
# /nix/store with an ldd fixpoint gate.
#
# Software-decode path only; never attempts GPU/display initialisation.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
OUT="$ROOT/target/c-harness"
BIN="$OUT/bin"
FIX="$OUT/fixtures"
CHANNEL="$HOME/.nix-defexpr/channels/nixpkgs-stable-25_05"

fail() { echo "run.sh FAIL: $*" >&2; exit 1; }

# 1. Cargo env on this VM (written by scripts/setup-cargo-config.sh; absent on
#    other machines, where the surrounding environment is expected to work).
if [ -f /tmp/avio-env.sh ]; then
    # shellcheck disable=SC1091
    source /tmp/avio-env.sh
fi

# 2. Build the engine cdylib with the feature set the harnesses exercise.
cargo build -p engine-ffi --features linux-vaapi-vulkan,libplacebo \
    || fail "cargo build -p engine-ffi failed"
SO="$ROOT/target/debug/libengine_ffi.so"
[ -f "$SO" ] || fail "expected cdylib $SO missing after build"

# 3. Fixtures (same recipe as the archived /tmp harnesses).
mkdir -p "$BIN" "$FIX"
command -v ffmpeg >/dev/null 2>&1 || fail "ffmpeg CLI not found on PATH"
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=64x48:rate=25:duration=2" \
    -c:v mpeg4 -pix_fmt yuv420p -g 12 -sc_threshold 0 \
    "$FIX/smoke.mp4" || fail "fixture regen failed"
[ -s "$FIX/smoke.mp4" ] || fail "fixture $FIX/smoke.mp4 missing/empty"
echo "run.sh: fixture $FIX/smoke.mp4 ($(stat -c%s "$FIX/smoke.mp4") bytes)"
# Playlist pair (ABI 0.7): 1 s each, DIFFERENT frame sizes so the entries are
# distinguishable via acquire width/height, not just PTS.
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=64x48:rate=25:duration=1" \
    -c:v mpeg4 -pix_fmt yuv420p -g 12 -sc_threshold 0 \
    "$FIX/playA.mp4" || fail "fixture playA regen failed"
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=80x60:rate=25:duration=1" \
    -c:v mpeg4 -pix_fmt yuv420p -g 12 -sc_threshold 0 \
    "$FIX/playB.mp4" || fail "fixture playB regen failed"
[ -s "$FIX/playA.mp4" ] || fail "fixture $FIX/playA.mp4 missing/empty"
[ -s "$FIX/playB.mp4" ] || fail "fixture $FIX/playB.mp4 missing/empty"
echo "run.sh: fixtures $FIX/playA.mp4 + $FIX/playB.mp4"
# mpv-integration pair: 2 s, 64x48 mpeg4 video + sine aac audio (same lavfi
# generator family as mpv's own lavfi test inputs). Used by mpv_lavfi_complex
# (composite A/V input) and mpv_track_selection (track-count semantics).
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=64x48:rate=25:duration=2" \
    -f lavfi -i "sine=frequency=440:duration=2" \
    -c:v mpeg4 -pix_fmt yuv420p -g 12 -sc_threshold 0 \
    -c:a aac -shortest \
    "$FIX/trackAV.mp4" || fail "fixture trackAV regen failed"
[ -s "$FIX/trackAV.mp4" ] || fail "fixture $FIX/trackAV.mp4 missing/empty"
echo "run.sh: fixture $FIX/trackAV.mp4 ($(stat -c%s "$FIX/trackAV.mp4") bytes)"

# 4. LD_LIBRARY_PATH discovery — rediscovered every run, hardcoded nothing.
#
# Loader facts (verified 2026-10-10, NOT assumed):
# * `cc` links INTERP to its own nix loader+libc (today glibc-2.42-84); that
#   pair is the only consistent libc — prepending the archived channel glibc
#   (2.40) breaks with `undefined symbol: __nptl_change_stack_perm` (2.40 libc
#   under the 2.42 loader), and a foreign libc first also segfaults the system
#   ldd probe (system ld-linux 2.39 + foreign libc). So the runtime libc is
#   the compiler driver's own, and the ldd probe runs WITHOUT any other
#   glibc in the path.
CC_BIN="${CC:-cc}"
command -v "$CC_BIN" >/dev/null 2>&1 || CC_BIN="gcc"
command -v "$CC_BIN" >/dev/null 2>&1 || fail "no C compiler (cc/gcc) found"

GCC_LIB="$(dirname "$("$CC_BIN" -print-file-name=libstdc++.so 2>/dev/null)")"
[ -n "$GCC_LIB" ] && [ -d "$GCC_LIB" ] || fail "could not locate libstdc++ dir via $CC_BIN"
echo "run.sh: gcc lib dir: $GCC_LIB"

CC_LIBC_DIR="$(dirname "$("$CC_BIN" -print-file-name=libc.so.6 2>/dev/null)")"
[ -n "$CC_LIBC_DIR" ] && [ -d "$CC_LIBC_DIR" ] \
    || fail "could not locate libc dir via $CC_BIN"
echo "run.sh: glibc lib dir (compiler-linked): $CC_LIBC_DIR"

# Archive-recipe provenance: glibc out-path from the pinned nixpkgs channel
# query. Reported for the record; used only as a fallback (see note above).
# (The match must exclude the `key=/nix/...` output lines and tolerate the
# nixpkgs `-66` build suffix, hence `[^=]*` and no `$`-anchored version.)
GLIBC_MAIN="$(nix-env -f "$CHANNEL" -qaP --out-path -A glibc 2>/dev/null \
    | tr ';' '\n' | grep -E '^/nix/store/[^=]*-glibc-[0-9]' | head -1 || true)"
if [ -n "$GLIBC_MAIN" ] && [ -d "$GLIBC_MAIN/lib" ]; then
    echo "run.sh: channel glibc out-path (record only): $GLIBC_MAIN"
else
    echo "run.sh: channel glibc query empty (non-fatal; using compiler libc)" >&2
fi

# Resolve a DIRECTLY-needed soname to its /nix/store lib dir. Patterns are
# constrained to package-name substrings FIRST (a bare `/nix/store/*/lib/…`
# glob lstats every store entry and hangs this VM's filesystem for minutes),
# with a pinned-version pattern preferred. Transitive deps need no handling:
# nix .so files carry RUNPATHs, so ldd follows them once direct deps resolve.
# Unknown sonames return 1 -> the caller fails loudly (never a blind search).
resolve_soname() {
    local soname="$1"
    # Nullglob BEFORE the assignments so non-matching patterns vanish instead
    # of surviving as literal strings (glob expansion happens on unquoted
    # words only — never on variable expansion, hence no pattern loop).
    shopt -s nullglob
    local hits=()
    case "$soname" in
        libav*|libsw*|libpostproc*)
            hits=(/nix/store/*-ffmpeg-full-*7.1.1*/lib/$soname
                  /nix/store/*-ffmpeg-full-*/lib/$soname) ;;
        libplacebo*)
            hits=(/nix/store/*-libplacebo-*7.349.0*/lib/$soname
                  /nix/store/*-libplacebo-*/lib/$soname) ;;
        libva*)
            hits=(/nix/store/*-libva-2.22.0/lib/$soname
                  /nix/store/*-libva-*/lib/$soname) ;;
        libvulkan*)
            hits=(/nix/store/*-vulkan-loader-*1.4.313.0*/lib/$soname
                  /nix/store/*-vulkan-loader-*/lib/$soname) ;;
        *) shopt -u nullglob; return 1 ;;
    esac
    shopt -u nullglob
    [ "${#hits[@]}" -gt 0 ] || return 1
    # Prefer a full runtime output over -dev/-minimal siblings when several
    # stores provide the soname (deterministic pick, not glob order).
    local h
    for h in "${hits[@]}"; do
        case "$h" in *-dev/*|*minimal*) continue ;; *) dirname "$h"; return 0 ;; esac
    done
    dirname "${hits[0]}"
}

LP="$ROOT/target/debug"
# NOTE: compiler lib dirs are deliberately NOT in the probe path: any glibc
# shadowing the system loader's own segfaults ldd (rc=139, observed). They
# are prepended for the actual harness runs below (RUN_LP), where the
# compiler-linked nix loader makes them consistent.

# ldd probe helper without a pipefail-vulnerable ldd pipeline: a segfaulting
# ldd (foreign-libc shadowing, see note above) must fail loudly here, never
# silently yield an empty "all resolved".
ldd_missing() {
    local out rc
    # If-form (not `out=$(...); rc=$?`): a failing assignment trips `set -e`
    # before `rc=$?` ever runs.
    if out="$(LD_LIBRARY_PATH="$LP" ldd "$SO" 2>/dev/null)"; then
        rc=0
    else
        rc=$?
    fi
    [ "$rc" -eq 0 ] || fail "ldd probe failed (rc=$rc) with LP=$LP"
    echo "$out" | awk '/=> not found/ {print $1}'
}

for _ in 1 2 3 4 5 6; do
    missing="$(ldd_missing)"
    [ -z "$missing" ] && break
    for lib in $missing; do
        dir="$(resolve_soname "$lib")" \
            || fail "cannot resolve $lib under /nix/store"
        case ":$LP:" in *":$dir:"*) ;; *) LP="$LP:$dir" ;; esac
    done
done
gate="$(ldd_missing)"
if [ -n "$gate" ]; then
    echo "$gate" >&2
    fail "unresolved NEEDED libs for $SO"
fi
echo "run.sh: probe LD_LIBRARY_PATH=$LP"
# Runtime path: compiler libc+gcc first (consistent under the cc-linked nix
# loader), then the probed nix dep dirs, then the cdylib dir.
RUN_LP="$CC_LIBC_DIR:$GCC_LIB:$LP"
echo "run.sh: run LD_LIBRARY_PATH=$RUN_LP"

# 4b. Native link flags for the harness cc line. libengine_ffi.so carries
# UNDEFINED symbols for its native deps (libva-drm, libplacebo, …), so the
# consumer must link them. Derive -L/-l from cargo's own build outputs
# (target/debug/build/*/output), not from hardcoded lists: this stays correct
# as dependencies change. Dedupe preserving order.
declare -A _seen_link=()
NATIVE_LINK=()
while IFS= read -r line; do
    case "$line" in
        cargo:rustc-link-search=native=*)
            flag="-L${line#cargo:rustc-link-search=native=}" ;;
        cargo:rustc-link-lib=*)
            lib="${line#cargo:rustc-link-lib=}"; lib="${lib##*=}"
            flag="-l$lib" ;;
        *) continue ;;
    esac
    if [ -z "${_seen_link[$flag]:-}" ]; then
        _seen_link[$flag]=1
        NATIVE_LINK+=("$flag")
    fi
done < <(cat "$ROOT"/target/debug/build/*/output 2>/dev/null)
echo "run.sh: native link flags: ${NATIVE_LINK[*]:-<none found>}"

# 5. Compile the harnesses against the generated header + fresh cdylib.
for t in smoke props eof playlist node mpv_lifetime mpv_file_loading mpv_lavfi_complex mpv_options mpv_track_selection; do
    "$CC_BIN" -std=c11 -Wall -Wextra -pthread -I"$ROOT/ffi/include" \
        "$HERE/$t.c" -o "$BIN/$t" \
        -L"$ROOT/target/debug" -lengine_ffi "${NATIVE_LINK[@]}" \
        || fail "compile $t.c"
    echo "run.sh: compiled $BIN/$t"
done

# 6. Run all five. Block-buffered stdout is line-flushed so progress is
#    visible even if timeout kills a hung harness.
run_one() {
    if command -v stdbuf >/dev/null 2>&1; then
        LD_LIBRARY_PATH="$RUN_LP" timeout 120 stdbuf -oL -eL "$BIN/$1" "$FIX/smoke.mp4"
    else
        LD_LIBRARY_PATH="$RUN_LP" timeout 120 "$BIN/$1" "$FIX/smoke.mp4"
    fi
}
run_one smoke || fail "smoke exited $?"
run_one props || fail "props exited $?"
run_one eof   || fail "eof exited $?"
run_one node  || fail "node exited $?"
# playlist takes the two-fixture pair (1 s each, different frame sizes).
if command -v stdbuf >/dev/null 2>&1; then
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 stdbuf -oL -eL \
        "$BIN/playlist" "$FIX/playA.mp4" "$FIX/playB.mp4" || fail "playlist exited $?"
else
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 \
        "$BIN/playlist" "$FIX/playA.mp4" "$FIX/playB.mp4" || fail "playlist exited $?"
fi
# mpv-integration ports (agent/portinteg): lifetime + file_loading take the
# video-only fixture; lavfi_complex takes the A/V fixture; options takes the
# video-only fixture (pause-alias row); track_selection takes both.
run_one mpv_lifetime || fail "mpv_lifetime exited $?"
run_one mpv_file_loading || fail "mpv_file_loading exited $?"
if command -v stdbuf >/dev/null 2>&1; then
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 stdbuf -oL -eL \
        "$BIN/mpv_lavfi_complex" "$FIX/trackAV.mp4" || fail "mpv_lavfi_complex exited $?"
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 stdbuf -oL -eL \
        "$BIN/mpv_track_selection" "$FIX/smoke.mp4" "$FIX/trackAV.mp4" \
        || fail "mpv_track_selection exited $?"
else
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 \
        "$BIN/mpv_lavfi_complex" "$FIX/trackAV.mp4" || fail "mpv_lavfi_complex exited $?"
    LD_LIBRARY_PATH="$RUN_LP" timeout 120 \
        "$BIN/mpv_track_selection" "$FIX/smoke.mp4" "$FIX/trackAV.mp4" \
        || fail "mpv_track_selection exited $?"
fi
run_one mpv_options || fail "mpv_options exited $?"

echo "run.sh: ALL C HARNESSES GREEN (smoke, props, eof, playlist, node, mpv_lifetime, mpv_file_loading, mpv_lavfi_complex, mpv_options, mpv_track_selection)"
