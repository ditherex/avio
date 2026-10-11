# Live-Environment Test Catalog — Real-Hardware Validation

> **DOCS-ONLY.** Branch `agent/liveenv` (worktree `../avio-liveenv`), written
> against main @ `44fcc57` (mpv test-port wave 1 merged) with `../mpv/` as the
> reference checkout. This file runs nothing and implements nothing: it is the
> checklist the user executes **on their own real machine** (GPU, display,
> audio hardware), because the build VM is headless (see
> `docs/03-environment.md` "Hardware reality"). Three sibling audit agents
> concurrently own the ported test files — this doc only *cites* them.
> Every path cited below was verified to exist in this worktree at write time
> (the one exception, `core/sync.rs` as cited in `docs/09-master-plan-status.md`,
> is corrected here to `core/src/sync.rs`, verified).

## §1 — Machine-requirements matrix

No single machine covers everything. Match the category to the hardware:

| Category | Needs | OS | Concrete check commands (run first) |
|---|---|---|---|
| **Linux-GPU (Tier-0/1 + Step 4 present)** | Intel/AMD GPU with VAAPI driver + Vulkan ICD + display server | Linux | `lspci \| grep -i vga` · `ls /dev/dri` (expect `card0`, `renderD128`) · `vainfo` (driver prints, no "No VA display") · `vulkaninfo --summary` (GPU device, not only llvmpipe) · `echo $DISPLAY` / `echo $WAYLAND_DISPLAY` (+ `xdpyinfo` on X11) |
| **Linux-lavapipe (Step 3 only)** | Software Vulkan ICD, no GPU required | Linux | `vulkaninfo \| grep -i lavapipe` · `ls /usr/share/vulkan/icd.d` (lavapipe JSON present) |
| **Linux-NVIDIA (NVDEC row)** | NVIDIA GPU + proprietary driver + Vulkan ICD | Linux | `nvidia-smi` · `ls /dev/dri` · `vulkaninfo --summary` |
| **Windows (Phase 4 + WASAPI)** | D3D11/12-capable GPU + playback audio device | Windows | Device Manager → Display adapters · `dxdiag` (Display + Sound tabs green) · Sound control panel shows an enabled playback device |
| **macOS (Phase 3 + AUHAL)** | Any modern Mac (VideoToolbox + Metal + CoreAudio are OS-provided) | macOS | `system_profiler SPDisplaysDataType` (Metal family line) · `system_profiler SPAudioDataType` (output device present) |
| **Audio-Linux (native backends)** | PipeWire *or* PulseAudio server running | Linux | `pactl info` (Server Name shows PipeWire or pulseaudio) · `pw-cli info` (PipeWire only) |
| **Audio-build (cpal interim)** | System audio headers at compile time | Linux | ALSA dev headers installed (`/usr/include/alsa`, or distro `alsa-lib-devel`/`libasound2-dev`); build is the check — `cpal-output` is **default-off** (`audio/Cargo.toml`) |
| **Fixture generation (all machines)** | FFmpeg CLI ≥ 6.1 with encoders | any | `ffmpeg -version` · `ffmpeg -encoders \| grep -E 'libx264|libvpx|aac'` |

Headless-VM contrast (what the build box has — i.e. none of the above):
no VAAPI GPU, no display server (`$DISPLAY=:0` is dead), no
`vulkaninfo`/`vainfo` binaries, no lavapipe ICDs (`docs/03-environment.md`).
Anything below marked hardware-gated was compile/link-verified only.

## §2 — Run list (execution order for the user's session)

Work top to bottom. Stop at the first red item and triage per §2d before
continuing — a green later item means nothing if an earlier gate is red.

### (a) Cargo matrix — R1–R10

Run from the repo root. On the live machine there is no `/tmp/avio-env.sh`;
instead the native libs must be installed system-wide (reference install
list: `docs/03-environment.md` "Reference: full env-setup script").

| # | Command | What it exercises | PASS criteria |
|---|---|---|---|
| R1 | `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` | Baseline: full-feature compile incl. interop + render | Zero errors, warnings only |
| R2 | `cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo` | Baseline incl. all test/example targets | Zero errors |
| R3 | `cargo test --workspace --no-default-features` | Pure-Rust headless suite (all `mpv_ports_*`, audio math, decode stubs) | All green; `SKIP:` lines are informational, not failures |
| R4 | `cargo test --workspace` | Default-feature suite. NOTE: every crate's `default = []`, so `cpal-output` stays **OFF** here — R4 ≈ R3 plus default-gated targets | All green |
| R5 | `cargo test -p engine-decode --features ffmpeg` | Decode incl. `format_coverage` matrix + `mpv_img_format` / `mpv_repack` ffmpeg-gated parts + `demux_*` / `audio_decode` (each skips gracefully without CLI/encoder/feature) | Present encoders decode+seek green; missing encoders print `SKIP`, never fail |
| R6 | `cargo test -p engine-audio --features ffmpeg` | `av_sync_roundtrip` (`audio/tests/av_sync_roundtrip.rs`): real decode → PTS queue → null sink → clock correction | Green where ffmpeg CLI exists; `SKIP` print otherwise |
| R7 | `cargo test -p engine-audio --features cpal-output --test cpal_probe` | `cpal_probe` (`audio/tests/cpal_probe.rs`): device enumeration, never panics | **Live machine: must list ≥1 device and assert a default exists.** `SKIP` print = headless behavior, i.e. a FAIL of the machine setup, not of the test |
| R8 | `cargo test -p engine-audio --features cpal-output` | Full audio suite (21+1 per `docs/09-master-plan-status.md`) incl. audible-path negotiation | Green; needs the §1 Audio-build headers or R8 does not compile (env-missing, not a bug) |
| R9 | `cargo test -p engine-core` | Core unit tests (clock, event bus, playlist, property, node, sync) | Green |
| R10 | `cargo xtask check-header` | `ffi/include/engine.h` matches `ffi/` sources (cbindgen-generated, never hand-edited) | Green, no diff |

### (b) C-harness matrix — R11

| # | Command | What it exercises | PASS criteria |
|---|---|---|---|
| R11 | `ffi/tests/c/run.sh` | Builds `-p engine-ffi --features linux-vaapi-vulkan,libplacebo`, regens 4 lavfi fixtures (`smoke.mp4`, `playA/B.mp4`, `trackAV.mp4` — needs ffmpeg CLI), compiles **10** binaries, runs all under `timeout 120`: `smoke`, `props`, `eof`, `playlist`, `node`, `mpv_lifetime`, `mpv_file_loading`, `mpv_lavfi_complex`, `mpv_options`, `mpv_track_selection` | Final line `ALL C HARNESSES GREEN (…)`. Per-binary meaning: `smoke` = load→play→3 paced frames→seek→`SEEK_DONE`; `props` = 32 property/observe edges; `eof` = full play-through→`ENDED`→resume + S7 wakeup/mask/pipe; `playlist` = 0.7 queue + S8 lifecycle/OSD/seek chain; `node` = S5/S6 NODE core; `mpv_lifetime` = create→load→destroy ×4 + `START_FILE`-before-`FILE_LOADED` order; `mpv_file_loading` = load→`FILE_LOADED`→`END_OF_FILE` + missing-file negative edge; `mpv_lavfi_complex` = composite A/V surfaces counts+codecs+frame, filter-graph names → `-6` SKIP record; `mpv_options` = set→get round-trips + 7 vo/frontend SKIP probes; `mpv_track_selection` = stream counts + 6 selection-surface SKIP probes (full matrix needs track-list props, §3 row T1) |

NOTE: `ffi/tests/c/README.md`'s harness×assertion matrix documents only the
5 classic binaries (`smoke/props/eof/node/playlist`); the 5 `mpv_*` binaries'
assertions live in their own file headers (§3 rows cite them). The ledger's
row-4 request (a 3-line file-loading equivalence note in that README) was
**not found** in this tree — treat `smoke.c` + `mpv_file_loading.c` as the
file-loading evidence instead.

### (c) Per-area gates (run as each lands) — R12–R18

| # | Gate (source) | Machine | PASS criteria |
|---|---|---|---|
| R12 | Step 3 lavapipe smoke (`docs/05-next-steps.md` Step 3) | Linux-lavapipe or Linux-GPU | `vulkaninfo` on that machine shows `lavapipe`; the example binary exits 0 and acquires/releases N frames; validation layers report zero errors (run once with layers forced on) |
| R13 | Tier-1 lavapipe loop (`docs/14-tier1-fallback-design.md` §10.6–10.7) | Linux-lavapipe | Synthetic `CpuFrame` → `render_software_upload` → hold-for-blit: non-zero output handle + correct dimensions; Tier-1 output pixel-matches Tier-0 wrap on equivalent content; same `ColorMetadata` (incl. HDR10) through both entry points ⇒ identical `render_image` args |
| R14 | Tier-1 VAAPI HW (`docs/14-tier1-fallback-design.md` §10.8) | Linux-GPU | H.264 VAAPI decode → forced Tier 1 (import-disabling flag) → readback → upload → pixel-compare vs Tier-0 within 8-bit rounding tolerance (NOT bit-exact); frame time < 2× Tier-0 median, no stall |
| R15 | Tier-1 Win/Mac/NVDEC rows (`docs/14-tier1-fallback-design.md` §10.9) | Windows / macOS / Linux-NVIDIA | Same shape as R14 per row when its Phase lands (staging+Map / VT lock+bytes / `cuMemcpy2D`); zero-copy vs readback pixel-compare on real silicon |
| R16 | Audio native backends (`docs/08-audio-design.md` §6) | per-OS audio machine | Null-backend playback → PipeWire/PulseAudio on a real desktop → WASAPI on Windows → AUHAL on macOS; `engine_audio_delay` plausible (> 0 while playing); `AUDIO_RECONFIG` fires on device change; hotplug event on device add/remove |
| R17 | Subtitle runtime (`docs/10-subtitle-design.md` §7) | any GPU machine + Linux-lavapipe for the headless half | Headless: ASS track renders non-empty bounded bitmap at active PTS, empty at idle PTS; byte-level overlay-composite math green. HW: on-screen composite via real libplacebo; subtitle at 0:10 survives seek-to-0:10; bitmap-sub decode against real PGS/DVB fixtures |
| R18 | Render-parity S11 + Phase slices (`docs/16-libmpv-parity.md` S11; `docs/05-next-steps.md` Steps 4–7; `docs/09-master-plan-status.md` HW-gated rows) | Linux-GPU / Windows / macOS | S11 opens only when ALL of (a) Tier-0/1 executes on a real GPU (lavapipe does NOT count — needs `VK_EXT_external_memory` + import), (b) a consumer demonstrates the FBO-model need, (c) layers clean + profiler evidence, (d) a `04-decisions.md` entry retires the pull-model divergence. Steps 4/5/6: `ffi/examples/phase1_import.rs` to a bare window — visible correct image, `vainfo`+`vulkaninfo` functional, zero-copy proven by profiling (no CPU round-trip). Phase 5: NVDEC fast path, HDR tone-map correctness, format coverage on HW, seek edges. Frame-pool 2C: texture reuse observable through the runnable libplacebo path |

### (d) Failure triage — env-missing vs real bug

**Env-missing (SKIP, fix the machine, not the code):** `vainfo` → "No VA
display" · `ls /dev/dri` empty · `vulkaninfo` missing the expected ICD ·
`pactl info` connection failure · `cpal_probe` prints `SKIP: no cpal output
devices` (exit 0) · decode tests print `SKIP: ffmpeg CLI …` /
`SKIP: … encoder missing` / `SKIP: … without the 'ffmpeg' feature` (exit 0)
· R8 fails to compile without ALSA headers · `run.sh` aborts on missing
ffmpeg CLI or C compiler · S7 pipe test on non-Unix returns `-1` (by design,
`docs/16-libmpv-parity.md` Q6).

**Real bug (file an issue, do not re-run past it):** any assertion failure
or non-zero exit where the env checks above are green · validation-layer
errors even when the image "looks right" · `ENGINE_EVENT_WARNING`
VAAPI→software fallback firing on a Linux-GPU machine (HW present ⇒ Tier 0
must hold) · pixel-compare beyond the stated tolerance · frame-time ≥ 2×
Tier-0 median · harness hang (suspect an inverted `== 0` drain check —
`ffi/tests/c/AGENTS.md` — or post-seek PTS-proximity assert, both forbidden)
· `check-header` diff (means a source changed the ABI without regen).

## §3 — Deferred-ports table (coverage closure)

Every mpv test the ledger (`docs/17-mpv-test-ports.md` §5 + §2 CUT lists)
did NOT port, plus what the port *headers* record as CUT/SKIP. "Ported
subset" names the file that already covers part of the area — the row is
about the *remainder*. Reopening any NO row needs a `04-decisions.md` entry
with new evidence (ledger §5 rule), not just this table.

| # | mpv test (LOC) | Ported subset in tree | Deferred remainder | Machine / support needed before porting |
|---|---|---|---|---|
| D1 | `gl_video.c` (25) | none | `gl_video_scale_ambient_lux` whole file | Real GPU + a specified ambient-lux OSD feature (no consumer in any `gpu-*` crate; headless can only constant-fold) |
| D2 | `scale_zimg.c` (56) | none | whole file + `scale_test` driver use | zimg dependency adopted (relitigates the settled `04-decisions.md` 2026-10 ecosystem verdict) + a display pipeline to cross-check against |
| D3 | `scale_sws.c` (42) | none | whole file (PNG-dump exact-compare) | Image-writer/encoder path outside the product shape; duplicates FFmpeg's own swscale tests (bind-don't-roll) |
| D4 | `img_format.c` (223) | `decode/tests/mpv_img_format.rs` (7 tests: descriptor-property round-trips, handle id preservation, HW-flag selection — NOT the snapshot) | Full `imgfmts[]` dump vs per-version `test/ref/ffmpeg*/img_formats.txt` (98–113 KB) + stride/plane cross-check + `mp_get_regular_imgfmt` + ambiguous-alias scan | mpv imgfmt tables adopted + willingness to track FFmpeg internals release-by-release (version-fragile by design) |
| D5 | `repack.c` (554) | `decode/tests/mpv_repack.rs` (19 tests: 8-bit packed↔planar kernels vs exact `repack_tests[]` vectors) | 16-bit channel-routing rows (`:66–89`, `:152–173`, `:177–179`, needs u16 kernel) · big-endian rows (needs byte-swap scaffolding) · UYYVYY411 (`:174–176`, dedicated kernel) · palettized expand-8bit (`:90–137`, needs mpv palette LUT) · `check_float_repack` f32-vs-zimg (`:335–442`) + full `try_repack` matrix (`:195–333`) · `draw_bmp` OSD-bitmap matrix (`:444–553`) | u16/BE/411/palette: a production repacker consumer to pin behavior against (bind-don't-roll forbids standalone reimplementation). float/matrix: zimg + swscale + mpv imgfmt tables. draw_bmp: future sub/OSD slice |
| D6 | `avio_crypto.c` (216) | none | AES-CBC AVIO decrypt whole file (libcurl-gated upstream) | HLS support landed (no HLS/crypto surface today; stream-cb registry is read-only by design) |
| D7 | `libmpv_test_lavfi_complex.c` (71) | `ffi/tests/c/mpv_lavfi_complex.c` (14 CHECKs: input side only — counts, codecs, acquirable frame; filter-graph names → `-6` SKIP record) | `external-files` / `video-add` / `lavfi-complex` graph semantics | Filter-graph/compositor API + full player loop + vo (no composition API in the product shape) |
| D8 | `libmpv_encode.c` (121) | none | encode-to-file whole file (`o`/`of` options) | Product-shape reversal (encoding is frontend/ffmpeg territory) |
| D9 | `libmpv_test_track_selection.c` (539) | `ffi/tests/c/mpv_track_selection.c` (24 CHECKs: stream counts, codec strings, 6 selection-surface SKIP probes asserting `-6`/`-1`) | Full 13-file + multiprograms.ts assertion matrix (dispositions, alang/slang, editions, programs) | Future slice adding `track-list`/`current-tracks` properties (`decode/src/demux.rs` `TrackEntry` plumbing exists) + fixture-matrix recipe in `run.sh` (lavfi `testsrc`+`sine`+`-c copy`, ffmpeg ≥ 6.1 CLI) + `LANG=C` for `locale*.mkv` branches |
| D10 | `libmpv_test_sdh_filter.c` (104) | none (8-cell expectation table parked as spec, ledger §2 row 13) | whole file (4 files × default/harder) | Sub pipeline landed per `docs/10-subtitle-design.md` (libass on render thread); 4 `.srt` committable as text, audio+mkv muxed at test time |
| D11 | `language.c` guess-half (`:60–129`, ~60 rows) | `audio/tests/mpv_language.rs` (4 tests: `mp_match_lang` table only) | `mp_guess_lang_from_filename` (`.`, `[]`, `()` styles + `hi/sdh/forced/default` flags) | A filename-guess fn in `core` + a subtitle-selection consumer (`docs/10-subtitle-design.md`) — pure logic, NO hardware needed |
| D12 | `chmap.c` AV halves (`:68–150`) | `audio/tests/mpv_chmap.rs` (6 tests: `test_sel` fallback table + `na-` layouts + channel counts) | `AVChannelLayout` round-trip loops over all builtin/standard layouts | `ffmpeg-sys-next` dependency in `engine-audio` (it has none today) — pure logic behind the `ffmpeg` feature flag, no HW needed |
| D13 | `swresample.c` `check_reference` (`:633–753`) | `audio/tests/mpv_swresample.rs` (8 tests: VAL/weight, output-length, tolerance tiers, quantization/clamping, speed ratios — **NOT** the coefficient table; header records the skip) | ~30 hand-computed `{in,out,expected[],mix}` downmix-coefficient rows. FLAG: the ledger (§2 row 9) prescribes porting this table as the downmix spec, but the ported file skips it — reconciling that divergence belongs to the downmix slice | Downmix path landed in production (rubato-based per `docs/08-audio-design.md`); then the table becomes its spec. Filter-driver/matrix/shuffle/wide/reconfigure/speed/options loops stay cut (no `mp_filter` graph) |
| D14 | `codepoint_width.c` (103) | none (table preserved as spec, ledger §2 row 14) | whole file (grapheme/ANSI/width + `cut_pos` truncation) | A terminal/OSD consumer in a libmpv-shape library — pure logic, no HW needed |
| D15 | `libmpv_test_options.c` vo rows (7 names) | `ffi/tests/c/mpv_options.c` (34 CHECKs: speed/volume/mute/pause round-trips + 7 SKIP probes) | `screen-name`, `save-position-on-quit`, `cursor-autohide`, `fs-screen-name`, `shuffle`, `sub-pos`, `window-scale` | vo/frontend surface that the ABI does not define (display + config domain) |
| D16 | `paths.c` DOS rows | `core/tests/mpv_ports_paths.rs` (7 tests: Unix subset + `MediaInfo::filename` overlap) | Every `#if HAVE_DOS_PATHS` row + `mp_get_user_path`/config-dir machinery + `mp_path_exists/isdir/mkdirp` | Windows target (DOS rows) / config system (path rows — product cut, never planned) |
| D17 | `timer.c` sleep asserts | `core/tests/mpv_ports_clock.rs` (3 tests: exact arithmetic + loose timekeeping) | Exact sleep-*duration* asserts | Real-time machine AND single-threaded run (flaky under parallel `cargo test` — deliberately loose) |
| D18 | `format.c` non-overlap matrix | `core/tests/mpv_ports_format.rs` (2 tests: full 80-case replica + Q2-overlap pins) | `plus_sign` / `percent_sign` / precision-2 / untrimmed-6 / `inf` rows as *production* asserts | OSD rules that print them (today: none — parked as `mpv-diverges`, not asserted beyond the replica) |
| D19 | `libmpv_lifetime.c` dlopen/LSAN | `ffi/tests/c/mpv_lifetime.c` (6 CHECKs: 2×2 create→load→destroy + order + NULL-safe destroy) | `dlopen`/`dlsym`/`dlclose` cycles + LSAN leak checks + two-phase init rows | CI ASAN job (leaks) + a dlopen harness on Linux (loadability is currently proven by the build-time link in `run.sh`) |
| D20 | `libmpv_test_file_loading.c` init rows | `ffi/tests/c/mpv_file_loading.c` (14 CHECKs incl. missing-file negative edge) | `initialize(vo=null, ao=null, log-level)` rows | Two-phase init + vo/ao option stage (engine has neither — `engine_create` returns ready) |

Ledger correction worth knowing before the session: `docs/17-mpv-test-ports.md`
§2 says the json test holds "5 expect_fail / 4 extension" rows — the ported
file recounts **6** `expect_fail` + **5** extension rows from `json.c:41–72`
(`core/tests/mpv_ports_json.rs` header is authoritative).

## §4 — Known headless skips (EXPECT-REVALIDATION)

These pass in the VM today but prove little without hardware. Each carries
an **EXPECT-REVALIDATION** mark: the user's session must re-run it on real
iron and promote the result from "compiles/passes-vacuous" to "executes".
Pure-logic ports (`mpv_ports_json/clock/format/paths/collections`,
`mpv_chmap` fallback math, `mpv_language` match table, `mpv_swresample`
ratio math, repack byte-kernels) are DONE headless and are NOT listed here —
re-running them on HW adds nothing.

| # | Test / path | Why the headless pass is weak | Revalidation = done when |
|---|---|---|---|
| V1 | `interop/src/linux_vaapi_vulkan.rs` (COMPILE per `docs/09-master-plan-status.md`) | Never runtime-validated; DMA-BUF import unexecuted | R14 green on Linux-GPU **EXPECT-REVALIDATION** |
| V2 | `interop/src/linux_nvdec_vulkan.rs`, `windows_d3d11va_d3d.rs`, `windows_d3d11va_vulkan.rs`, `macos_videotoolbox_metal.rs` | Skeletons / compile-only | R15 green per row **EXPECT-REVALIDATION** |
| V3 | `render/src/pipeline.rs` + `render/src/engine_placebo_shim.c` (`pl_renderer` never executed) | Compile/link only, no sw Vulkan ICD in VM | R12 then R18-Step-4 green **EXPECT-REVALIDATION** |
| V4 | `present/` + `gpu-vulkan/src/swapchain.rs` | No display server; present path unexecuted | Visible correct image in a window (R18) **EXPECT-REVALIDATION** |
| V5 | `audio/tests/cpal_probe.rs` | Passes-vacuous via the `SKIP` print on headless (by design) | R7 lists devices + default flagged **EXPECT-REVALIDATION** |
| V6 | `audio/tests/av_sync_roundtrip.rs` + `NullBackend` negotiation tests | Sync *math* vs null sink only; device-delay correction unproven | R16: delay plausible + A/V stays in sync on audible backend **EXPECT-REVALIDATION** |
| V7 | `decode/tests/format_coverage.rs` | Software-decode matrix only; HW decode paths untouched | Same matrix green via VAAPI/NVDEC decode on HW (Phase 5 row) **EXPECT-REVALIDATION** |
| V8 | All 10 `ffi/tests/c/` binaries | Software-decode path only (`run.sh`: "never attempts GPU/display initialisation"); VAAPI→SW fallback warning skipped in `common.h` | Full matrix green on Linux-GPU with NO fallback warning; `phase1_import.rs` window present **EXPECT-REVALIDATION** |
| V9 | `decode/tests/mpv_img_format.rs` curated table | Descriptor properties only, no snapshot, no real-frame formats | Spot-check against live decoder output pixfmts on HW **EXPECT-REVALIDATION** |
| V10 | `audio/tests/mpv_chmap.rs` count-level tie-in | No `AVChannelLayout` round-trip (D12); adopted-count echo unproven against a real device | Device with non-stereo layout negotiates + falls back audibly (R16) **EXPECT-REVALIDATION** |
| V11 | S11 divergence (`docs/16-libmpv-parity.md` §1c) | Pull-model fork justified partly by "no HW to test FBO model" | Conditions (a)–(d) evaluated with (a) and (c) now measurable (R18) **EXPECT-REVALIDATION** |
| V12 | Tier-1 prober/`CpuFrame` unit tests (when they land, `docs/14-tier1-fallback-design.md` §10.1–10.5) | Mock-opener math; no driver in the loop | R13–R15 green **EXPECT-REVALIDATION** |
| V13 | Step 2C frame-pool observation (`docs/05-next-steps.md`) | No pool code exists; "reuse" unobservable without runnable libplacebo | Pool counters show reuse under R12/R18 load **EXPECT-REVALIDATION** |
| V14 | OSD ground-truth freeze (`docs/16-libmpv-parity.md` Q2, resolved from mpv source) | Source-derived, never compared against mpv on a real file | `playlist.c` OSD asserts eyeballed against `mpv` binary output on the same fixture **EXPECT-REVALIDATION** |

## §5 — Sign-off checklist (tick per machine)

Copy this section into the session notes; one column per machine actually run.

### Linux-GPU (primary: Steps 3–4, Tier-1, S11-a/c)

- [ ] §1 Linux-GPU checks green (`vainfo`, `vulkaninfo --summary`, `/dev/dri`, display)
- [ ] R1–R6 + R9–R10 green
- [ ] R7–R8 green (needs §1 Audio-Linux + Audio-build)
- [ ] R11 `ALL C HARNESSES GREEN`, no fallback warning (V8)
- [ ] R12–R14 green (V1, V3, V12)
- [ ] R16 PipeWire/PulseAudio green (V6, V10)
- [ ] R17 HW composite green
- [ ] R18 Step-4 window present + zero-copy profiling (V4)
- [ ] S11 (a)+(c) evidence recorded for the `04-decisions.md` retiring entry (V11)
- [ ] OSD eyeball vs mpv binary (V14)

### Windows (Phase 4, Tier-1-D3D11, WASAPI)

- [ ] §1 Windows checks green (D3D GPU, playback device)
- [ ] R1–R6 + R9–R10 green (MSVC/stable cargo; `get_wakeup_pipe` → `-1` expected, Q6)
- [ ] R11 green (nix-specific `LD_LIBRARY_PATH` discovery in `run.sh` §4 does not apply — CMake/native-deps path TBD by the Windows agent)
- [ ] R15 D3D11VA row green (V2)
- [ ] R16 WASAPI shared-mode green (V6)
- [ ] DOS-path rows evaluated for D16 if a path helper is ever planned

### macOS (Phase 3, Tier-1-VT, AUHAL)

- [ ] §1 macOS checks green (Metal family, output device)
- [ ] R1–R6 + R9–R10 green
- [ ] R11 green (same `run.sh` caveat as Windows)
- [ ] R15 VideoToolbox row green (V2)
- [ ] R16 AUHAL pull-callback green (V6)

### Lavapipe box (Step 3 + Tier-1 loop only, no GPU needed)

- [ ] §1 Linux-lavapipe checks green
- [ ] R12 green (V3)
- [ ] R13 green (V12)
- [ ] R17 headless-half green