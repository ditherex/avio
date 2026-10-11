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

# 3b. Track-selection fixture matrix (docs/17-mpv-test-ports.md §2 row 12a,
#     recipe per the §4 sketch: lavfi regen-only under $FIX, exact -map/
#     -metadata:s/-disposition args from mpv test/samples/meson.build).
#     Regen-only: NO media is committed (target/ + *.mkv/*.ts are gitignored).
#
# Runtime discipline: the full matrix (12 mkv + multiprograms.ts + 4 sdh =
# 17 outputs) would multiply harness wall time, so the DEFAULT build is a
# small representative subset — one common-args disposition mux
# (eng_default.mkv), one no-disposition mux (eng_no_default.mkv), one
# explicit-map locale mux (locale.mkv), one multi-audio/sub mux
# (multilang.mkv), one sdh mux (sdh_default.mkv). FULL_MATRIX=1 builds all
# 17 (multiprograms.ts included when mpv's vobsub fixture is reachable).
#
# Gate: SKIP the whole section (not fail) when the ffmpeg CLI is older
# than 6.1, mirroring meson's version gate. Every output gets a small-file
# non-empty assert like §3. Base intermediates (mpeg2video 1280x720 +
# sine flac) are encoded once and shared by all muxes.
#
# Wiring for the future row-12b slice: matrix files land directly in $FIX
# under their upstream names, so a later mpv_track_selection invocation can
# take e.g. "$FIX/eng_default.mkv" "$FIX/multilang.mkv" with no recipe
# change. The CURRENT mpv_track_selection invocation in §6 is untouched
# (smoke.mp4 + trackAV.mp4, proven green).
FFMPEG_VER="$(ffmpeg -version 2>/dev/null | head -1 | grep -oE 'version [0-9]+\.[0-9]+' | grep -oE '[0-9]+\.[0-9]+' || true)"
FFMPEG_MAJOR="${FFMPEG_VER%%.*}"
FFMPEG_MINOR="${FFMPEG_VER##*.}"
MATRIX_OK=0
if [ -n "$FFMPEG_MAJOR" ] && [ -n "$FFMPEG_MINOR" ] \
    && { [ "$FFMPEG_MAJOR" -gt 6 ] || { [ "$FFMPEG_MAJOR" -eq 6 ] && [ "$FFMPEG_MINOR" -ge 1 ]; }; }; then
    MATRIX_OK=1
fi
if [ "$MATRIX_OK" -eq 1 ]; then
    # srt text sources: byte content of mpv test/samples/*.srt (regen here,
    # never vendored — the row-12 recipe commits nothing).
    cat > "$FIX/matrix_sub.srt" <<'SRTEOF'
1
00:00:00,000 --> 00:00:01,000
foo
2
00:00:01,000 --> 00:00:02,000
bar
SRTEOF
    cat > "$FIX/matrix_sdh_default.srt" <<'SRTEOF'
1
00:00:00,000 --> 00:00:02,000
MAN: Filter (SOME) (things) from [this] （random） string.
SRTEOF
    cat > "$FIX/matrix_sdh_mixed.srt" <<'SRTEOF'
1
00:00:00,000 --> 00:00:02,000
all: (MIX) [some] 漢字 and وotherو non-ASCII characters、（together）
SRTEOF
    cat > "$FIX/matrix_sdh_all.srt" <<'SRTEOF'
1
00:00:00,000 --> 00:00:02,000
[Everything][should][be][removed][except][maybe](this)
SRTEOF
    cat > "$FIX/matrix_sdh_mismatch.srt" <<'SRTEOF'
1
00:00:00,000 --> 00:00:02,000
(No]　（filter) (should） (be） [applied)
SRTEOF
    # Base intermediates: meson `video` + `audio` custom_targets, verbatim.
    MVID="$FIX/matrix_video.mkv"
    MAUD="$FIX/matrix_audio.flac"
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "testsrc=duration=2:size=1280x720" \
        -c:v mpeg2video "$MVID" || fail "matrix base video regen failed"
    [ -s "$MVID" ] || fail "matrix base $MVID missing/empty"
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "sine=frequency=1000:duration=2" \
        "$MAUD" || fail "matrix base audio regen failed"
    [ -s "$MAUD" ] || fail "matrix base $MAUD missing/empty"
    echo "run.sh: matrix base $MVID + $MAUD"
    # common_args muxes (meson `common_args` + per-sample extras, verbatim).
    matrix_common() { # $1 = output basename; rest = extra ffmpeg args
        local out="$1"; shift
        ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" \
            -f srt -i "$FIX/matrix_sub.srt" -c copy \
            -metadata:s:s:0 language=eng "$@" "$FIX/$out" \
            || fail "matrix fixture $out regen failed"
        [ -s "$FIX/$out" ] || fail "matrix fixture $FIX/$out missing/empty"
        echo "run.sh: matrix $out ($(stat -c%s "$FIX/$out") bytes)"
    }
    matrix_sdh() { # $1 = sdh name (sdh_default|sdh_mixed|sdh_all|sdh_mismatch)
        ffmpeg -hide_banner -loglevel error -y -i "$MAUD" \
            -f srt -i "$FIX/matrix_$1.srt" -map 0:0 -map 1:0 \
            -disposition:s:0 default "$FIX/$1.mkv" \
            || fail "matrix fixture $1.mkv regen failed"
        [ -s "$FIX/$1.mkv" ] || fail "matrix fixture $FIX/$1.mkv missing/empty"
        echo "run.sh: matrix $1.mkv ($(stat -c%s "$FIX/$1.mkv") bytes)"
    }
    build_one() { # $1 = upstream sample name; explicit-map recipes verbatim
        case "$1" in
            eng_default.mkv) matrix_common eng_default.mkv -disposition:s:0 default ;;
            eng_default_forced.mkv) matrix_common eng_default_forced.mkv -disposition:s:0 default+forced ;;
            eng_forced_matching_audio.mkv) matrix_common eng_forced_matching_audio.mkv \
                -metadata:s:a:0 language=eng -disposition:s:0 forced ;;
            eng_forced_matching_audio_region.mkv) matrix_common eng_forced_matching_audio_region.mkv \
                -metadata:s:a:0 language=en-US -disposition:s:0 forced ;;
            eng_forced_no_matching_audio.mkv) matrix_common eng_forced_no_matching_audio.mkv \
                -disposition:s:0 forced ;;
            eng_forced_always_audio.mkv) matrix_common eng_forced_always_audio.mkv \
                -metadata:s:a:0 language=ger -disposition:s:0 forced ;;
            eng_no_default.mkv) matrix_common eng_no_default.mkv ;;
            locale.mkv)
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" \
                    -f srt -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -c copy -map 0:0 -map 1:0 -map 2:0 -map 3:0 \
                    -metadata:s:s:0 language=ger -metadata:s:s:1 language=eng \
                    -disposition:s:0 default -disposition:s:1 default \
                    "$FIX/locale.mkv" || fail "matrix fixture locale.mkv regen failed"
                [ -s "$FIX/locale.mkv" ] || fail "matrix fixture $FIX/locale.mkv missing/empty"
                echo "run.sh: matrix locale.mkv ($(stat -c%s "$FIX/locale.mkv") bytes)" ;;
            locale_forced.mkv)
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" \
                    -f srt -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -c copy -map 0:0 -map 1:0 -map 2:0 -map 3:0 \
                    -metadata:s:s:0 language=ger -metadata:s:s:1 language=eng \
                    -disposition:s:0 default+forced -disposition:s:1 default+forced \
                    "$FIX/locale_forced.mkv" || fail "matrix fixture locale_forced.mkv regen failed"
                [ -s "$FIX/locale_forced.mkv" ] || fail "matrix fixture $FIX/locale_forced.mkv missing/empty"
                echo "run.sh: matrix locale_forced.mkv ($(stat -c%s "$FIX/locale_forced.mkv") bytes)" ;;
            locale_complex.mkv)
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" \
                    -f srt -i "$FIX/matrix_sub.srt" -c copy \
                    -map 0:0 -map 1:0 -map 1:0 -map 1:0 -map 1:0 \
                    -map 2:0 -map 2:0 -map 2:0 -map 2:0 -map 2:0 -map 2:0 \
                    -metadata:s:a:0 language=eng -metadata:s:a:1 language=jpn \
                    -metadata:s:a:2 language=ger -metadata:s:a:3 language=pol \
                    -metadata:s:s:0 language=eng -metadata:s:s:1 language=jpn \
                    -metadata:s:s:2 language=pol -metadata:s:s:3 language=eng \
                    -metadata:s:s:4 language=ger -metadata:s:s:5 language=eng \
                    -disposition:s:1 forced -disposition:s:2 default+forced \
                    -disposition:s:3 default+forced -disposition:s:4 default \
                    -disposition:s:5 default+forced \
                    "$FIX/locale_complex.mkv" || fail "matrix fixture locale_complex.mkv regen failed"
                [ -s "$FIX/locale_complex.mkv" ] || fail "matrix fixture $FIX/locale_complex.mkv missing/empty"
                echo "run.sh: matrix locale_complex.mkv ($(stat -c%s "$FIX/locale_complex.mkv") bytes)" ;;
            multilang.mkv)
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" -i "$MAUD" -i "$MAUD" -i "$MAUD" \
                    -f srt -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -c copy -map 0:0 -map 1:0 -map 2:0 -map 3:0 -map 4:0 \
                    -map 5:0 -map 6:0 -map 7:0 -map 8:0 \
                    -metadata:s:a:0 language=eng -metadata:s:a:1 language=jpn \
                    -metadata:s:a:2 language=ger -metadata:s:a:3 language=pol \
                    -metadata:s:s:0 language=eng -metadata:s:s:1 language=jpn \
                    -metadata:s:s:2 language=ger -metadata:s:s:3 language=pol \
                    -disposition:s:0 default+forced -disposition:s:1 forced \
                    -disposition:s:2 default \
                    "$FIX/multilang.mkv" || fail "matrix fixture multilang.mkv regen failed"
                [ -s "$FIX/multilang.mkv" ] || fail "matrix fixture $FIX/multilang.mkv missing/empty"
                echo "run.sh: matrix multilang.mkv ($(stat -c%s "$FIX/multilang.mkv") bytes)" ;;
            multilang2.mkv)
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$MAUD" -i "$MAUD" \
                    -f srt -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -i "$FIX/matrix_sub.srt" -i "$FIX/matrix_sub.srt" \
                    -c copy -map 0:0 -map 1:0 -map 2:0 -map 3:0 -map 4:0 -map 5:0 -map 6:0 \
                    -metadata:s:a:0 language=eng -metadata:s:a:1 language=jpn \
                    -metadata:s:s:0 language=jpn -metadata:s:s:1 language=eng \
                    -metadata:s:s:2 language=eng -metadata:s:s:3 language=eng \
                    -disposition:s:0 default -disposition:s:1 forced \
                    -disposition:s:3 default \
                    "$FIX/multilang2.mkv" || fail "matrix fixture multilang2.mkv regen failed"
                [ -s "$FIX/multilang2.mkv" ] || fail "matrix fixture $FIX/multilang2.mkv missing/empty"
                echo "run.sh: matrix multilang2.mkv ($(stat -c%s "$FIX/multilang2.mkv") bytes)" ;;
            multiprograms.ts)
                # vobsub input is a 4 KB BINARY fixture (img_sub.sub) — not
                # inlineable, so this one recipe reads mpv's samples dir when
                # reachable and SKIP-print otherwise (still green).
                IMGSUB="$ROOT/../mpv/test/samples/img_sub.idx"
                if [ ! -f "$IMGSUB" ]; then
                    echo "run.sh: SKIP multiprograms.ts (no vobsub fixture at $IMGSUB)"
                    return 0
                fi
                ffmpeg -hide_banner -loglevel error -y -i "$MVID" -i "$IMGSUB" \
                    -c:v copy -c:s dvbsub -map 0:0 -map 1:0 -map 0:0 -map 1:0 -map 1:0 \
                    -metadata:s:s:0 language=eng -metadata:s:s:1 language=jpn \
                    -metadata:s:s:2 language=fra \
                    -program program_num=1:st=0:st=1:st=4 -program program_num=2:st=2:st=3:st=4 \
                    "$FIX/multiprograms.ts" || fail "matrix fixture multiprograms.ts regen failed"
                [ -s "$FIX/multiprograms.ts" ] || fail "matrix fixture $FIX/multiprograms.ts missing/empty"
                echo "run.sh: matrix multiprograms.ts ($(stat -c%s "$FIX/multiprograms.ts") bytes)" ;;
            sdh_default.mkv|sdh_mixed.mkv|sdh_all.mkv|sdh_mismatch.mkv)
                matrix_sdh "${1%.mkv}" ;;
            *) fail "unknown matrix sample $1" ;;
        esac
    }
    if [ "${FULL_MATRIX:-0}" = "1" ]; then
        MATRIX_LIST="eng_default.mkv eng_default_forced.mkv eng_forced_matching_audio.mkv eng_forced_matching_audio_region.mkv eng_forced_no_matching_audio.mkv eng_forced_always_audio.mkv eng_no_default.mkv locale.mkv locale_forced.mkv locale_complex.mkv multilang.mkv multilang2.mkv multiprograms.ts sdh_default.mkv sdh_mixed.mkv sdh_all.mkv sdh_mismatch.mkv"
    else
        MATRIX_LIST="eng_default.mkv eng_no_default.mkv locale.mkv multilang.mkv sdh_default.mkv"
    fi
    # shellcheck disable=SC2086
    for m in $MATRIX_LIST; do build_one "$m"; done
else
    echo "run.sh: SKIP track-selection matrix (ffmpeg ${FFMPEG_VER:-missing} < 6.1)"
fi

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

# 6. Run all ten. Block-buffered stdout is line-flushed so progress is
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
