# Box runbook — every hardware proof in one file

> **DOCS-ONLY.** Branch `agent/boxproof2` (worktree `../avio-boxp2`).
> This file runs nothing and implements nothing.
> It is the single executable checklist for every box session.
> The build VM cannot run any of it (see `docs/03-environment.md`
> "Hardware reality": no GPU, no screen server, no lavapipe ICD).
> Three sibling audit agents own the ported test files.
> This doc only cites them.
> Every path cited below was checked in this worktree at write time.

## §1 — Machine envelopes

No single machine covers everything.
Match the run to the hardware first.
Record the envelope (OS build, driver version, WDDM on Windows) in the PR.

| Box | Spec | First checks (all green before any run) |
|---|---|---|
| **Windows baseline** (Pixels, WASAPI interim) | i5-3470, Intel HD 2500 GT1, 8 GB, FL 11.0, driver 10.18.10.4252, 1680x1050 screen, Win8 or later, one enabled playback audio device (see `docs/20-d3d11-windows-traps.md` §5.4 and `docs/archive/11-windows-workstation.md` §2) | Device Manager lists the Intel GPU. `dxdiag` screen and sound tabs report no problem. The Sound panel shows one enabled playback device. The OS build and WDDM version are on record. |
| **Linux-GPU** (Tier-0 and Tier-1, Step 4 present) | Intel or AMD GPU with VAAPI driver, Vulkan ICD, screen server | `lspci \| grep -i vga` names the GPU. `ls /dev/dri` shows `card0` and `renderD128`. `vainfo` prints the driver with no `No VA display` line. `vulkaninfo --summary` names the GPU (not only llvmpipe). `echo $DISPLAY` or `echo $WAYLAND_DISPLAY` is set. |
| **Linux-lavapipe** (Step 3 only) | `mesa-vulkan-drivers`, no GPU needed | `vulkaninfo \| grep -i lavapipe` matches. `ls /usr/share/vulkan/icd.d` shows the lavapipe JSON. |
| **Linux-NVIDIA** (NVDEC row) | NVIDIA GPU, proprietary driver, Vulkan ICD | `nvidia-smi` runs. `ls /dev/dri` is non-empty. `vulkaninfo --summary` names the NVIDIA device. |
| **macOS** (Phase 3, AUHAL) | Any modern Mac | `system_profiler SPDisplaysDataType` names the Metal family. `system_profiler SPAudioDataType` names an output device. |
| **Audio-Linux** (native backends) | PipeWire or PulseAudio server running | `pactl info` names PipeWire or pulseaudio. `pw-cli info` answers on PipeWire boxes. |
| **Audio-build** (cpal interim) | System audio headers at compile time | ALSA headers are present. The build is the check. `cpal-output` stays default-off (`audio/Cargo.toml`). |
| **Fixture generation** (all boxes) | FFmpeg CLI 6.1 or later with encoders | `ffmpeg -version` passes the gate. `ffmpeg -encoders \| grep -E 'libx264|libvpx|aac'` names the regen encoders. |

Headless-VM contrast (what the build box has):
no VAAPI GPU, no screen server (`$DISPLAY=:0` is dead), no `vulkaninfo`
or `vainfo` binaries, no lavapipe ICD (`docs/03-environment.md`).
Anything below marked hardware-gated was compile and link checked only.

## §2 — Cargo matrix — R1–R10

Run from the repo root.
On the live machine there is no `/tmp/avio-env.sh`.
The native libs must be installed system-wide instead.
The reference install list is `docs/03-environment.md`.
Work top to bottom.
Stop at the first red item and triage per §10.

| # | Command | What it exercises | PASS criteria |
|---|---|---|---|
| R1 | `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` | Full-feature compile with interop and render | Zero errors. Warnings are acceptable. |
| R2 | `cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo` | Baseline with all test and example targets | Zero errors. |
| R3 | `cargo test --workspace --no-default-features` | Pure-Rust headless suite | All green. `SKIP:` lines are notes, not failures. |
| R4 | `cargo test --workspace` | Default-feature suite. Each crate sets `default = []`, so `cpal-output` stays OFF. R4 is R3 plus default-gated targets. | All green. |
| R5 | `cargo test -p engine-decode --features ffmpeg` | Decode with the `format_coverage` matrix, `mpv_img_format`, `mpv_repack`, `demux_*`, `audio_decode`. Each part skips cleanly without CLI, encoder, or feature. | Present encoders decode and seek green. Missing encoders print `SKIP`, never fail. |
| R6 | `cargo test -p engine-audio --features ffmpeg` | `av_sync_roundtrip` (`audio/tests/av_sync_roundtrip.rs`): real decode, PTS queue, null sink, clock correction. | Green where the ffmpeg CLI exists. `SKIP` print otherwise. |
| R7 | `cargo test -p engine-audio --features cpal-output --test cpal_probe` | `cpal_probe` (`audio/tests/cpal_probe.rs`): device enumeration, never panics. | Live machine lists one device or more and flags a default. `SKIP` print is headless behavior. On a live box it fails the machine setup, not the test. |
| R8 | `cargo test -p engine-audio --features cpal-output` | Full audio suite with audible-path negotiation. | Green. R8 does not compile without the §1 Audio-build headers. That is env-missing, not a bug. |
| R9 | `cargo test -p engine-core` | Core unit tests (clock, event bus, playlist, property, node, sync). | Green. |
| R10 | `cargo xtask check-header` | `ffi/include/engine.h` matches the `ffi/` sources. The header is cbindgen-generated. Never hand-edit it. | Green, no diff. |

## §3 — C-harness matrix — R11

| # | Command | What it exercises | PASS criteria |
|---|---|---|---|
| R11 | `ffi/tests/c/run.sh` (Linux) or `ffi/tests/c/run.ps1` (Windows) | Builds `-p engine-ffi` with full features. Regens 4 lavfi fixtures (`smoke.mp4`, `playA` and `playB.mp4`, `trackAV.mp4`, needs ffmpeg CLI). Compiles 10 binaries. Runs all under `timeout 120`: `smoke`, `props`, `eof`, `playlist`, `node`, `mpv_lifetime`, `mpv_file_loading`, `mpv_lavfi_complex`, `mpv_options`, `mpv_track_selection`. | Final line `ALL C HARNESSES GREEN (…)`. Per-binary meaning: `smoke` is load, play, 3 paced frames, seek, `SEEK_DONE`. `props` is 32 property and observe edges. `eof` is full play-through, `ENDED`, resume, S7 wakeup and mask and pipe. `playlist` is 0.7 queue with S8 lifecycle and OSD and seek chain. `node` is S5 and S6 NODE core. `mpv_lifetime` is create, load, destroy times 4 with `START_FILE`-before-`FILE_LOADED` order. `mpv_file_loading` is load, `FILE_LOADED`, `END_OF_FILE`, plus the missing-file negative edge. `mpv_lavfi_complex` is composite A and V surface counts, codecs, frame, filter-graph names to `-6` SKIP record. `mpv_options` is set and get round-trips with 7 vo and frontend SKIP probes. `mpv_track_selection` is stream counts with 6 selection-surface SKIP probes. The full matrix needs track-list props (§5 row T1). |

Notes that stay load-bearing.
`ffi/tests/c/README.md` documents only the 5 classic binaries.
The 5 `mpv_*` binaries state their assertions in their own file headers.
The ledger row-4 request (a 3-line file-loading note in that README) was
not found in this tree.
Treat `smoke.c` with `mpv_file_loading.c` as the file-loading evidence.
The Windows `run.ps1` count differs from `run.sh` by 2.
That is `eof.c:197-222` taking a platform branch (Unix runs 3 CHECKs,
non-Unix runs 1).
The ledger recount note also stands: `docs/16-libmpv-parity.md` §2 says
the json test holds 5 `expect_fail` and 4 extension rows.
The ported file recounts 6 `expect_fail` with 5 extension rows
(`core/tests/mpv_ports_json.rs` header is authoritative).

## §4 — Pixel runs — P0–P2 (Windows baseline box)

Oracle first (one hour, before any Pixel work).
Run mpv `--hwdec=d3d11va` and `ffmpeg -hwaccel d3d11va` on the P2 fixture.
Frames from both tools mean the box and driver can do it.
Then proceed.
Failure here is a box limit found cheaply.
It is never a month of debugging our code.
Record both transcripts as the first PR evidence.

Exact commands (from the worktree root, `%TEMP%` fixtures from below):

```powershell
mpv --hwdec=d3d11va "$env:TEMP\pixel2.mp4"
ffmpeg -hide_banner -hwaccel d3d11va -i "$env:TEMP\pixel2.mp4" -f null -
```

Evidence lines: both transcripts show frames decoded through d3d11va
with no fallback to software decode. Quote the mpv hwdec/VO lines and
the ffmpeg stream-mapping plus decoded-frame counts verbatim as the
PR's first evidence.

### Fixture regen (exact commands, `%TEMP%`, never commit media)

```powershell
ffmpeg -hide_banner -loglevel error -y `
  -f lavfi -i "testsrc2=size=320x240:rate=30:duration=10" `
  -c:v mpeg4 -pix_fmt yuv420p -g 12 -sc_threshold 0 `
  "$env:TEMP\pixel1.mp4"
ffmpeg -hide_banner -loglevel error -y `
  -f lavfi -i "testsrc2=size=1280x720:rate=30:duration=10" `
  -c:v libx264 -pix_fmt yuv420p -g 60 `
  "$env:TEMP\pixel2.mp4"
```

P1 uses the MPEG-4 file (software decode proves pacing and PTS and
present with no D3D11VA).
P2 uses the H.264 file (the box HW-decodes H.264, MPEG-2, VC-1 only).
Prefer a 1080p H.264 regen for the crop getters (1080p codes at 1088
rows plus crop):

```powershell
ffmpeg -hide_banner -loglevel error -y `
  -f lavfi -i "testsrc2=size=1920x1080:rate=30:duration=10" `
  -c:v libx264 -pix_fmt yuv420p -g 60 `
  "$env:TEMP\pixel2_1080.mp4"
```

The Windows FFmpeg build must carry an H.264 encoder for regen.
Record the gap when it does not.

### P0 — window, swapchain, present (no decode)

```powershell
cargo run -p engine-ffi --example d3d11_window --features engine-gpu-d3d/d3d11 -- 300
```

Expected: a window shows a slowly cycling solid color for about 5 s
at vsync (the argument is the frame budget, default 300).
Every 60th frame is logged, so the transcript shows frames advanced.
Artifact: transcript plus two PNG screenshots one second apart with
different solid colors.
Different colors mean live present.
Tolerance: none (solid color has no pixels to compare).
PASS: exit 0 (closing the window exits early, also acceptable).

### P1 — Tier-2 software decode, upload, present

Runner: `ffi/examples/d3d11_player/` (Pixel-1/2 runbook runner, drives
the public C ABI; `d3d11_window.rs` is P0 only):

```powershell
cargo run -p engine-ffi --example d3d11_player --features d3d11,engine-interop/windows-d3d11va-d3d -- "$env:TEMP\pixel1.mp4"
```
Input: `%TEMP%\pixel1.mp4`.
Expected: moving `testsrc2` on screen.
 dimensional check: `engine_acquire_frame` width and height agree with
the container.
Seek check: seek-while-playing presents post-seek frames under the
lower-bound PTS rule (same as `smoke.c`, no proximity asserts).
Artifact: transcript plus PNG of one presented frame.
PASS: moving video, dims agree, transcript and PNG in the PR.

### P2 — native D3D11VA path with slice import and converter

Runner and input: same shape as P1 with `%TEMP%\pixel2.mp4`.
The converter is the D3D11 video processor (`VideoProcessorBlt` from
the decoder slice into the backbuffer, an OS API, never a hand shader).
Zero-copy evidence is AddRef-only by construction: no `Map`, no memcpy,
no copy stage in the path (a profiler claim comes later, see §9).
Crop check: the 1088-row file exercises the additive crop getters.
Dims check: same as P1.
Artifact: transcript plus PNG plus clean D3D11 debug-layer log, or one
explicit "layers unavailable" line when the Graphics Tools feature is
absent (GPU claims without it do not count).
PASS: moving H.264 video, AddRef-only evidence stated, layers clean or
explicitly unavailable, transcript and PNG in the PR.

### P-box extras (same session, same PR)

Driver blocklist: probe the 2015 driver once (NV12 views, decoder
profiles, format support) and record what works (probe-and-record, not
assume. Re-probe only when the driver changes).
Regression gate: `.\scripts\windows\verify.ps1` stays fully green.

## §5 — Tier-1 forced runs — T0–T1 (Linux-GPU box)

### T0 — Tier-1 lavapipe loop (no GPU needed)

Gate: the `docs/14-tier1-fallback-design.md` steps 3–4 code has landed
(steps 1–2 are merged. The loop needs the readback arm with probing).
Fixture: synthetic `CpuFrame` (NV12 or P010, explicit strides, no file).
Command shape (exact binary follows the landing PR):

```sh
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  tier1_loop --frames 30
```

Expected: synthetic `CpuFrame` goes through `render_software_upload`
to hold-for-blit with a non-zero output handle and correct dims.
Tolerance: Tier-1 output pixel-matches the Tier-0 wrap path on
equivalent content.
Metadata check: the same `ColorMetadata` (with HDR10) through both
entry points yields identical `render_image` args.
Artifact: compare log plus dims line plus transcript.

### T1 — Tier-1 VAAPI forced (Linux-GPU box)

Force Tier 1 with the import-disabling flag (the feature flag or env
override named in the landing PR. It disables DMA-BUF import).
Fixture: H.264 file decoded with VAAPI, then readback, upload, compare
against the Tier-0 frame.
Tolerance: pixel-compare passes within 8-bit rounding (NOT bit-exact).
Stall check: frame time stays under 2 times the Tier-0 median.
Fallback check: no `ENGINE_EVENT_WARNING` VAAPI-to-software fallback
fires (hardware present means Tier 0 must hold on the unforced path).
Artifact: compare log plus frame-time line plus transcript.
PASS: compare within tolerance, no stall, no fallback warning.

## §6 — VT, NVDEC, D3D11 rows — T2 (one case per row)

Same shape as T1 when each Phase lands.
Windows D3D11VA: staging texture plus `Map` readback (staging desc
per `hwdec_dxva2dxgi.c:211-225`, copy plus `Map` per `:324-334`), `UpdateSubresource` upload.
macOS VideoToolbox: lock plus bytes readback, Metal buffer upload.
Linux NVDEC: sync `cuMemcpy2D` readback (per `hwdec_cuda.c:248-258`).
Async variant deferred (see interop arm docs).
Tolerance: zero-copy frame against readback frame pixel-compare on
real silicon, same 8-bit rounding rule as T1.
Artifact per row: compare log plus transcript plus envelope line.
Gate: the Phase that owns the row has landed (`docs/09` HW-gated rows).

## §7 — Audible proof with A and V sync — A1

Scope is the interim, not native WASAPI.
`cpal-output` (`cpal` with `rubato`, default off) already links on
Windows. The cpal WASAPI host is the sound path.
Native WASAPI stays Phase 5 (`docs/08-audio-design.md`).
Fixture: H.264 video with AAC audio (regen on the box from `testsrc2`
with `sine`, same family as `run.sh` `trackAV.mp4`).
Run: link `cpal-output` on the box, select it as playback backend,
play the fixture with the A and V sync path active.
Expected: synchronized audible audio with video.
Tolerance: lipsync within the 40 ms design tolerance (not sample-exact).
Delay check: `engine_audio_delay` reports greater than 0 while playing.
Proof rule: transducer-level evidence only (recorded output signal or
measured PTS-against-wallclock), never "no error returned".
Artifact: audio capture or PTS log plus transcript.
PASS: audible sync play, delay plausible, hotplug event observed on
device add or remove where the box allows it.

## §8 — Lavapipe Step 3 — L1 (CI plus box)

### What CI proves (new `lavapipe` job in `.github/workflows/ci.yml`)

The job mirrors the existing job shape exactly.
It installs `mesa-vulkan-drivers` (lavapipe ICD), `vulkan-tools`,
`xvfb`, with the standard native set.
It points `VK_ICD_FILENAMES` at the lavapipe JSON.
It builds `-p engine-ffi --example phase1_import` with
`linux-vaapi-vulkan,libplacebo`.
It regens one synthetic fixture (`testsrc2` MPEG-4, `run.sh` recipe).
Then it asserts three things.
ICD present: `vulkaninfo` names lavapipe.
Diagnostic contract: no-arg run prints usage and exits 1. Fixture run
under `xvfb-run` fails clean with `phase1_import failed`, exits 1,
never panics (this VM has no lavapipe ICD, so the contract is all CI
can assert on the example path).
Layers: one run with `VK_LAYER_KHRONOS_validation` forced on records
its log. Any validation ERROR line fails the job.

### What stays box-gated and why

Everything that touches a real driver stays on the box.
Pixels P0–P2 need a screen and a D3D11 GPU (runners have neither).
Tier-0 and forced Tier-1 need VAAPI and DMA-BUF import (the example
fails clean at `HwDeviceCtx::create` without `/dev/dri/renderD128`).
Audible A1 needs a playback device (runners are silent).
WARP or llvmpipe passes answer nothing about Intel FL 11.0 limits,
NV12 views, or decoder profiles, so they never count as pixel evidence.
The transcript plus PNG rule (§9) applies to box runs only.

### Box Step-3 smoke (Linux-lavapipe or Linux-GPU box)

```sh
vulkaninfo | grep -i lavapipe
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  phase1_lavapipe_smoke --frames 30
```
(Command shape. The exact binary name follows the landing PR, same as T0.)

Expected: the example binary exits 0 and acquires and releases N
frames through decode, import, render, acquire, release on a software
`VkImage` with `pl_renderer`.
Layers check: one run with validation forced on reports zero errors.
Artifact: transcript plus layers log.
This run unblocks frame-pool 2C observation (pool counters show reuse
under this load).

## §9 — Proof protocol (transcript plus PNG or it did not happen)

Visual proof is a file, never a sighting.
Remote and SSH sessions run outside the visible desktop, so "I saw it"
is not evidence.
Every Pixel stage saves its output (cleared color, presented frame) to
a PNG artifact.
PNG and media files are never committed (`target/`, `*.mp4`, `*.mkv`,
`*.webm` are gitignored. Keep PNGs in `%TEMP%` or `target/`).
Attach the PNG with the transcript to the PR.
A hardware transcript holds: the exact command, the envelope line, the
dims or compare lines, the exit code, the debug-layer log or the
explicit "layers unavailable" line.
Tolerances catalog: P0 has no pixel tolerance (solid color).
P1 and P2 check dims agree with the container and PTS obeys the
lower-bound rule (no proximity asserts, same as `smoke.c`).
T0, T1, T2 compare within 8-bit rounding, never bit-exact.
A1 allows 40 ms lipsync skew, never sample-exact.
WARP answers nothing about Intel limits, so a WARP pass is never pixel
evidence.

## §10 — Failure triage — env-missing against real bug

Env-missing (triage the machine, not the code):
`vainfo` prints `No VA display`.
`ls /dev/dri` is empty.
`vulkaninfo` misses the expected ICD.
`pactl info` fails to connect.
`cpal_probe` prints `SKIP: no cpal output devices` with exit 0.
Decode tests print `SKIP: ffmpeg CLI …`, `SKIP: … encoder missing`,
or `SKIP: … without the 'ffmpeg' feature` with exit 0.
R8 does not compile without ALSA headers.
`run.sh` or `run.ps1` aborts on missing ffmpeg CLI or C compiler.
The S7 pipe test returns `-1` on non-Unix by design
(`docs/16-libmpv-parity.md` Q6).

Real bug (file an issue, never run past it):
any assertion failure or non-zero exit while the env checks are green.
Validation-layer errors even when the image looks right.
`ENGINE_EVENT_WARNING` VAAPI-to-software fallback firing on a
Linux-GPU box (hardware present means Tier 0 must hold).
Pixel-compare beyond the stated tolerance.
Frame time at or above 2 times the Tier-0 median.
Harness hang (suspect an inverted `== 0` drain check, see
`ffi/tests/c/AGENTS.md`, or a post-seek PTS-proximity assert. Both are
forbidden).
`check-header` diff (a source changed the ABI without regen).

## §11 — Deferred-ports table (coverage closure)

Every mpv test the ledger (`docs/16-libmpv-parity.md` §5 with §2 CUT
lists) did NOT port, plus what the port headers record as CUT or SKIP.
"Ported subset" names the file that already covers part of the area.
Each row is about the remainder.
Reopening any NO row needs a `04-decisions.md` entry with new evidence
(ledger §5 rule), never just this table.

| # | mpv test (LOC) | Ported subset in tree | Deferred remainder | Machine or support needed before porting |
|---|---|---|---|---|
| D1 | `gl_video.c` (25) | none | `gl_video_scale_ambient_lux` whole file | Real GPU with a specified ambient-lux OSD feature (no consumer in any `gpu-*` crate. Headless can only constant-fold). |
| D2 | `scale_zimg.c` (56) | none | Whole file with `scale_test` driver use | zimg dependency adopted (relitigates the settled `04-decisions.md` 2026-10 ecosystem verdict) with a screen pipeline to compare against. |
| D3 | `scale_sws.c` (42) | none | Whole file (PNG-dump exact-compare) | Image-writer path outside the product shape (duplicates FFmpeg swscale tests, bind-don't-roll). |
| D4 | `img_format.c` (223) | `decode/tests/mpv_img_format.rs` (7 tests: descriptor round-trips, handle id preservation, HW-flag selection, never the snapshot) | Full `imgfmts[]` dump against per-version `test/ref/ffmpeg*/img_formats.txt` (98–113 KB) with stride and plane compare, `mp_get_regular_imgfmt`, ambiguous-alias scan | mpv imgfmt tables adopted with readiness to track FFmpeg internals release by release (version-fragile by design). |
| D5 | `repack.c` (554) | `decode/tests/mpv_repack.rs` (19 tests: 8-bit packed-planar kernels against exact `repack_tests[]` vectors) | 16-bit channel-routing rows (need u16 kernel). Big-endian rows (need byte-swap scaffolding). UYYVYY411 (dedicated kernel). Palettized expand-8bit (needs mpv palette LUT). `check_float_repack` f32-against-zimg with full `try_repack` matrix. `draw_bmp` OSD-bitmap matrix. | u16, BE, 411, palette: a production repacker consumer to pin behavior against (bind-don't-roll forbids standalone reimplementation). Float and matrix: zimg with swscale and mpv imgfmt tables. draw_bmp: future sub and OSD slice. |
| D6 | `avio_crypto.c` (216) | none | AES-CBC AVIO decrypt whole file (libcurl-gated upstream) | HLS support landed (no HLS or crypto surface today. Stream-cb registry is read-only by design). |
| D7 | `libmpv_test_lavfi_complex.c` (71) | `ffi/tests/c/mpv_lavfi_complex.c` (14 CHECKs: input side only: counts, codecs, acquirable frame. Filter-graph names to `-6` SKIP record) | `external-files`, `video-add`, `lavfi-complex` graph semantics | Filter-graph and compositor API with full player loop and vo (no composition API in the product shape). |
| D8 | `libmpv_encode.c` (121) | none | Encode-to-file whole file (`o` and `of` options) | Product-shape reversal (encoding is frontend and ffmpeg territory). |
| D9 | `libmpv_test_track_selection.c` (539) | `ffi/tests/c/mpv_track_selection.c` (24 CHECKs: stream counts, codec strings, 6 selection-surface SKIP probes asserting `-6` and `-1`) | Full 13-file with multiprograms.ts assertion matrix (dispositions, alang and slang, editions, programs) | Future slice adding `track-list` and `current-tracks` props (`decode/src/demux.rs` `TrackEntry` plumbing exists) with fixture-matrix recipe in `run.sh` (lavfi `testsrc` with `sine` and `-c copy`, ffmpeg 6.1 CLI or later) with `LANG=C` for `locale*.mkv` branches. |
| D10 | `libmpv_test_sdh_filter.c` (104) | none (8-cell expectation table parked as spec, ledger §2 row 13) | Whole file (4 files times default and harder) | Sub pipeline landed per `docs/10-subtitle-design.md` (libass on render thread). 4 `.srt` committable as text, audio with mkv muxed at test time. |
| D11 | `language.c` guess-half (`:60–129`, about 60 rows) | `audio/tests/mpv_language.rs` (4 tests: `mp_match_lang` table only) | `mp_guess_lang_from_filename` (three styles with `hi`, `sdh`, `forced`, `default` flags) | Filename-guess fn in `core` with a subtitle-selection consumer (`docs/10-subtitle-design.md`). Pure logic, no hardware needed. |
| D12 | `chmap.c` AV halves (`:68–150`) | `audio/tests/mpv_chmap.rs` (6 tests: `test_sel` fallback table with `na-` layouts and channel counts) | `AVChannelLayout` round-trip loops over all builtin and standard layouts | `ffmpeg-sys-next` dependency in `engine-audio` (none today). Pure logic behind the `ffmpeg` feature flag, no HW needed. |
| D13 | `swresample.c` `check_reference` (`:633–753`) | `audio/tests/mpv_swresample.rs` (8 tests: VAL and weight, output length, tolerance tiers, clamping, speed ratios, never the coefficient table. Header records the skip) | About 30 hand-computed downmix-coefficient rows. FLAG: the ledger (§2 row 9) prescribes porting this table as the downmix spec, but the ported file skips it. Reconciling that divergence belongs to the downmix slice. | Downmix path landed in production (rubato-based per `docs/08-audio-design.md`). Then the table becomes its spec. Filter-driver, matrix, shuffle, wide, reconfigure, speed, options loops stay cut (no `mp_filter` graph). |
| D14 | `codepoint_width.c` (103) | none (table preserved as spec, ledger §2 row 14) | Whole file (grapheme, ANSI, width, `cut_pos` truncation) | Terminal or OSD consumer in a libmpv-shape library. Pure logic, no HW needed. |
| D15 | `libmpv_test_options.c` vo rows (7 names) | `ffi/tests/c/mpv_options.c` (34 CHECKs: speed, volume, mute, pause round-trips with 7 SKIP probes) | `screen-name`, `save-position-on-quit`, `cursor-autohide`, `fs-screen-name`, `shuffle`, `sub-pos`, `window-scale` | vo and frontend surface that the ABI never defines (screen with config domain). |
| D16 | `paths.c` DOS rows | `core/tests/mpv_ports_paths.rs` (7 tests: Unix subset with `MediaInfo::filename` overlap) | Every `HAVE_DOS_PATHS` row with `mp_get_user_path` and config-dir machinery and `mp_path_exists`, `isdir`, `mkdirp` | Windows target (DOS rows) or config system (path rows, product cut, never planned). |
| D17 | `timer.c` sleep asserts | `core/tests/mpv_ports_clock.rs` (3 tests: exact arithmetic with loose timekeeping) | Exact sleep-duration asserts | Real-time machine with single-threaded run (flaky under parallel `cargo test`, deliberately loose). |
| D18 | `format.c` non-overlap matrix | `core/tests/mpv_ports_format.rs` (2 tests: full 80-case replica with Q2-overlap pins) | `plus_sign`, `percent_sign`, precision-2, untrimmed-6, `inf` rows as production asserts | OSD rules that print them (today none, parked as `mpv-diverges`, asserted only in the replica). |
| D19 | `libmpv_lifetime.c` dlopen and LSAN | `ffi/tests/c/mpv_lifetime.c` (6 CHECKs: 2 by 2 create, load, destroy with order and NULL-safe destroy) | `dlopen`, `dlsym`, `dlclose` cycles with LSAN leak checks and two-phase init rows | CI ASAN job (leaks) with a dlopen harness on Linux (loadability proven today by the build-time link in `run.sh`). |
| D20 | `libmpv_test_file_loading.c` init rows | `ffi/tests/c/mpv_file_loading.c` (14 CHECKs with missing-file negative edge) | `initialize(vo=null, ao=null, log-level)` rows | Two-phase init with vo and ao option stage (engine has neither. `engine_create` returns ready). |

## §12 — Known headless skips (EXPECT-REVALIDATION)

These pass in the VM today but prove little without hardware.
Each carries an EXPECT-REVALIDATION mark.
The box session re-runs each on real iron and promotes the result from
"compiles and passes-vacuous" to "executes".
Pure-logic ports (`mpv_ports_json`, `clock`, `format`, `paths`,
`collections`, `mpv_chmap` fallback math, `mpv_language` match table,
`mpv_swresample` ratio math, repack byte-kernels) are DONE headless and
are NOT listed here.
Re-running them on HW adds nothing.

| # | Test or path | Why the headless pass is weak | Revalidation is done when |
|---|---|---|---|
| V1 | `interop/src/linux_vaapi_vulkan.rs` (COMPILE per `docs/09-master-plan-status.md`) | Never runtime-checked. DMA-BUF import unexecuted | T1 green on Linux-GPU. EXPECT-REVALIDATION. |
| V2 | `interop/src/linux_nvdec_vulkan.rs`, `windows_d3d11va_d3d.rs`, `windows_d3d11va_vulkan.rs`, `macos_videotoolbox_metal.rs` | Skeletons or compile-only | T2 green per row. EXPECT-REVALIDATION. |
| V3 | `render/src/pipeline.rs` with `render/src/engine_placebo_shim.c` (`pl_renderer` never executed) | Compile and link only, no sw Vulkan ICD in VM | L1 box smoke then P-row green. EXPECT-REVALIDATION. |
| V4 | `present/` with `gpu-vulkan/src/swapchain.rs` | No screen server. Present path unexecuted | Visible correct image in a window (P1 or P2). EXPECT-REVALIDATION. |
| V5 | `audio/tests/cpal_probe.rs` | Passes-vacuous through the `SKIP` print on headless (by design) | R7 lists devices with default flagged. EXPECT-REVALIDATION. |
| V6 | `audio/tests/av_sync_roundtrip.rs` with `NullBackend` negotiation tests | Sync math against null sink only. Device-delay correction unproven | A1 shows plausible delay with A and V in sync on an audible backend. EXPECT-REVALIDATION. |
| V7 | `decode/tests/format_coverage.rs` | Software-decode matrix only. HW decode paths untouched | Same matrix green through VAAPI or NVDEC decode on HW (Phase 5 row). EXPECT-REVALIDATION. |
| V8 | All 10 `ffi/tests/c/` binaries | Software-decode path only (`run.sh` never touches GPU or screen init). VAAPI-to-SW fallback warning skipped in `common.h` | Full matrix green on Linux-GPU with NO fallback warning. `phase1_import.rs` window present. EXPECT-REVALIDATION. |
| V9 | `decode/tests/mpv_img_format.rs` curated table | Descriptor props only, no snapshot, no real-frame formats | Spot-check against live decoder output pixfmts on HW. EXPECT-REVALIDATION. |
| V10 | `audio/tests/mpv_chmap.rs` count-level tie-in | No `AVChannelLayout` round-trip (D12). Adopted-count echo unproven against a real device | Device with non-stereo layout negotiates and falls back audibly (A1). EXPECT-REVALIDATION. |
| V11 | S11 divergence (`docs/16-libmpv-parity.md` §1c) | Pull-model fork justified partly by "no HW to test FBO model" | Conditions (a) to (d) evaluated with (a) and (c) now measurable (P-row evidence). EXPECT-REVALIDATION. |
| V12 | Tier-1 prober and `CpuFrame` unit tests (when they land, `docs/14-tier1-fallback-design.md` §10.1–§10.5) | Mock-opener math. No driver in the loop | T0 through T2 green. EXPECT-REVALIDATION. |
| V13 | Step 2C frame-pool observation (`docs/05-next-steps.md`) | No pool code exists. "Reuse" is unobservable without runnable libplacebo | Pool counters show reuse under L1 or P-row load. EXPECT-REVALIDATION. |
| V14 | OSD ground-truth freeze (`docs/16-libmpv-parity.md` Q2, resolved from mpv source) | Source-derived, never compared against mpv on a real file | `playlist.c` OSD asserts eyeballed against the `mpv` binary output on the same fixture. EXPECT-REVALIDATION. |

## §13 — Sign-off checklist (tick per machine)

Copy this section into the session notes.
Use one column per machine actually run.

### Linux-GPU (primary: Tier-1, Step 4, P-rows where Linux owns them)

- [ ] §1 Linux-GPU checks green (`vainfo`, `vulkaninfo --summary`, `/dev/dri`, screen server)
- [ ] R1–R6 with R9–R10 green
- [ ] R7–R8 green (needs §1 Audio-Linux with Audio-build)
- [ ] R11 `ALL C HARNESSES GREEN`, no fallback warning (V8)
- [ ] T0–T1 green (V1, V3, V12)
- [ ] A1 PipeWire or PulseAudio green (V6, V10)
- [ ] Subtitle HW composite green (§5 row S1 in the old numbering, V3)
- [ ] Step-4 window present with zero-copy profiling (V4)
- [ ] S11 (a) with (c) evidence recorded for the `04-decisions.md` retiring entry (V11)
- [ ] OSD eyeball against mpv binary (V14)

### Windows baseline (Phase 4, Tier-1-D3D11, WASAPI interim)

- [ ] §1 Windows checks green (D3D11 GPU, playback device, OS build on record)
- [ ] R1–R6 with R9–R10 green (MSVC and stable cargo. `get_wakeup_pipe` to `-1` expected, Q6)
  - Full-feature R1–R2 need libplacebo, which has no Windows build yet per `docs/22` §5. On this box they are Linux-only.
  - `verify.ps1` covers stub, pure-Rust, decode-ffmpeg, cpal, and header.
- [ ] R11 green (the nix `LD_LIBRARY_PATH` discovery in `run.sh` §4 never applies)
  - `run.ps1` links the cdylib import lib with clang. Native deps resolve via `Enable-AvioEnv` plus `FFMPEG_DIR`. No CMake involved.
- [ ] P0–P2 green with transcript, PNG, layers log (V4)
- [ ] Oracle mpv and ffmpeg transcripts on record (first PR evidence)
- [ ] T2 D3D11VA row green (V2)
- [ ] A1 audible sync green with PTS log (V6)
- [ ] DOS-path rows evaluated for D16 when a path helper is ever planned

### macOS (Phase 3, Tier-1-VT, AUHAL)

- [ ] §1 macOS checks green (Metal family, output device)
- [ ] R1–R6 with R9–R10 green
- [ ] R11 green (same `run.sh` caveat as Windows)
- [ ] T2 VideoToolbox row green (V2)
- [ ] A1 AUHAL pull-callback green (V6)

### Lavapipe box (Step 3 with Tier-1 loop only, no GPU needed)

- [ ] §1 Linux-lavapipe checks green
- [ ] CI `lavapipe` job green (ICD present, diagnostic contract, layers log)
- [ ] L1 box smoke green (V3)
- [ ] T0 loop green (V12)
- [ ] Subtitle headless-half green (ASS bitmap non-empty at active PTS, empty at idle PTS. Overlay-composite math byte-exact)
