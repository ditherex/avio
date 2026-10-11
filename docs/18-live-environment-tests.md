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
| R11 | `ffi/tests/c/run.sh` | Builds `-p engine-ffi --features linux-vaapi-vulkan,libplacebo`, regens 4 lavfi fixtures (`smoke.mp4`, `playA/B.mp4`, `trackAV.mp4` — needs ffmpeg CLI), compiles **10** binaries, runs all under `timeout 120`: `smoke`, `props`, `eof`, `playlist`, `node`, `mpv_lifetime`, `mpv_file_loading`, `mpv_lavfi_complex`, `mpv_options`, `mpv_track_selection` | Final line `ALL C HARNESSES GREEN (…)`. Per-binary meaning: `smoke` = load→play→3 paced frames→seek→`SEEK_DONE`; `props` = 32 property/observe edges; `eof` = full play-through→`ENDED`→resume + S7 wakeup/mask/pipe; `playlist` = 0.7 queue + S8 lifecycle/O
...[truncated 11969 chars]