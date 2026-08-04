# Current State

> Consolidated from the three `Handoff Summary` docs and the colour-conversion start handoff. For "why", see `04-decisions.md`; for "what next", see `05-next-steps.md`.

## Verified build baseline

```sh
cd engine && cargo check --workspace --features linux-vaapi-vulkan,libplacebo
```

→ **zero errors, warnings only.** This is the canonical baseline. If a fresh session's first check does not match this, something regressed or the environment differs — investigate before assuming new work broke it.

Also expected clean: `cargo check --workspace` (default), `cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo`.

## Done

### 1. Workspace scaffold — complete
All 10 crates exist and are wired correctly with per-platform feature gates: `core`, `decode`, `gpu-vulkan`, `gpu-d3d`, `gpu-metal`, `interop`, `render`, `present`, `ffi`, `xtask`. Dependency graph and platform gating verified.

### 2. Public C ABI (`engine.h`) — complete and **generated**, not hand-maintained
Opaque pointers throughout, `ENGINE_API_VERSION` versioning, explicit struct padding, return-code + `engine_last_error` error convention, first-class backend selector (`engine_backend_t`: Vulkan / D3D11 / D3D12 / Metal). Generated via cbindgen from the `ffi` crate — see §9 below for the 2026-08 reconciliation that made generation reproducible.

### 3. Interop — Linux VAAPI↔Vulkan is real code; the other four are skeletons
- `linux_vaapi_vulkan.rs` — real DMA-BUF import implementation (`VASurfaceID` → DRM fd → `VK_EXT_external_memory_dma_buf`), compiles clean.
- `linux_nvdec_vulkan.rs`, `windows_d3d11va_d3d.rs`, `windows_d3d11va_vulkan.rs`, `macos_videotoolbox_metal.rs` — intentional skeletons with `TODO(Phase N)` markers (Phases 3–4).

### 4. Phase 0 — Linux decode path — functionally complete
FFmpeg demux/decode producing `HwFrame`s with `VASurfaceID` handles, plus a CLI dump example. `AVMasteringDisplayMetadata` / `AVContentLightMetadata` are manually defined `repr(C)` structs (stable FFmpeg ABI, not bound by `ffmpeg-sys-next`). Compiles clean.

### 5. Phase 1 — Linux/Vulkan vertical slice — code complete, compile-verified, runtime-unverified
- ash-based Vulkan device/queue code with `memory_properties()` accessor for interop.
- VAAPI → DMA-BUF → VkImage import (the `push_next` double-`&mut` bug fixed).
- libplacebo render shim (`engine_placebo_shim.c` + `build.rs` pkg-config probe).
- Vulkan swapchain (`swapchain.rs`) + presenter + `ffi/examples/phase1_import.rs` end-to-end example.

### 6. Colour conversion — verified against mpv, four bugs fixed (2026-08)
1. Hand-rolled AV→PL colour tables replaced with libplacebo's own `pl_primaries_from_av` / `pl_transfer_from_av` / `pl_system_from_av` / `pl_levels_from_av` / `pl_chroma_from_av` — the same mapping mpv's `mp_image.c:1122-1130` uses.
2. HDR metadata now forwarded decode → pipeline → shim into `pl_color_space.sig_peak`/`sig_avg`.
3. Chroma location threaded through as `AVChromaLocation` → `pl_frame_set_chroma_location` (matches mpv `vo_gpu_next.c`).
4. Explicit non-HDR zeroing of `sig_peak`/`sig_avg`.

### 7. First C-ABI wiring slice — done, verified (2026-08)
- `engine_init_renderer(ctx, native_vk_device)` — creates a `VulkanDevice` + libplacebo `RenderPipeline` on the ctx (feature-gated on `libplacebo`).
- `engine_renderer_ready(ctx)` — 1/0 query.
- `ENGINE_API_VERSION` bumped 0.1 → 0.2 (additive).
- Symbols confirmed exported from `libengine_ffi.so`.
- Drop-order safety: `RenderPipelineHandle` declares `pipeline` before `device`.
- Pre-existing bug fixed: `engine-render`'s build.rs used the optional `cc` dep unconditionally, breaking default `cargo check --workspace`; `cc` is now a non-optional build-dependency.

### 8. cbindgen reconciliation — done, verified (2026-08) — closes the old "red check-header" debt
`engine.h` is now genuinely cbindgen-generated from the Rust source (Rust is the source of truth). `cargo xtask check-header` is green and `gen-header` produces zero diff. Full audit trail and implementation log in `docs/06-cbindgen-reconciliation.md`. Highlights:
- Root cause fixed: `cbindgen.toml` had an invalid key (`align_n`) that made `Config::from_file` fail; xtask silently fell back to defaults. Config loading now `.expect(...)`s so typos fail loudly.
- Rust source aligned to the intended C ABI: `engine_backend_t` alias, `_pad`/`seek_position_seconds` fields, 7 `ENGINE_EVENT_*` constants, and 5 new symbols (`engine_pause`, `engine_frame_pts/width/height`, `engine_backend_name`).
- cbindgen bumped 0.27 → 0.29.4; `cargo xtask` alias added to `.cargo/config.toml`.
- Latent `engine_wait_event` bug fixed (SeekComplete/Warning/Error previously fell through to NONE).
- Verified by a C and a C++ consumer compiling against `engine.h` with `-Wall -Wextra -pedantic`, linking `libengine_ffi.so`, all ABI checks passing at runtime.

### 9. Phase-1 vertical slice: decode→render→output queue + seek — done, verified (2026-08)
Closes the "engine_acquire_frame is a stub" debt and makes seek work end-to-end over the C ABI.
- **Thread model:** two worker threads — `engine-decode` (FFmpeg demux/decode via the `DecodeSource` trait) and `engine-render` (owns the `Renderer`, the output queue, and the recycle channel, so all GPU teardown runs on its thread). Implementation: `engine/ffi/src/playback.rs`.
- **Acquire/release:** `engine_acquire_frame` pops non-blocking from a bounded output queue (cap 3, **evicts oldest** so the caller always gets the freshest frame — mpv semantics); `engine_release_frame` hands the frame back over the recycle channel; the frame's drop closure runs on the render thread.
- **Seek:** `engine_seek` → ctrl channel → decode thread seeks the demuxer mpv-faithfully (`AVSEEK_FLAG_BACKWARD` + retry, `demux_lavf.c:1827-1828`/`1877-1883`), flushes the codec, then sends a blocking `SeekFlush` marker on the FIFO frame channel. The render thread drains the channel, clears pre-seek frames from the output queue, and fires exactly one `SeekComplete` (position from `seek_target_us`) on the first post-seek frame.
- **Frame lifetime:** decode attaches a refcounted `AVFrame` clone (`AvFrameGuard`) to each `HwFrame`, so the backing VAAPI surface / software buffer stays alive until the pipeline is done with it.
- **Interruptible shutdown:** a shared `Arc<AtomicBool>` cancellation flag is installed on the demuxer's `fmt_ctx` via `AVIOInterruptCB`; `shutdown()` sets it first, so a decode thread blocked in FFmpeg I/O aborts (`AVERROR_EXIT` → `DecodeError::Interrupted`, a clean stop, mpv semantics). `engine_destroy` → `session.shutdown()` is non-blocking even on unresponsive sources.
- **Verified (headless):** a C smoke test (`smoke_test.c`, lives in `/tmp/opencode/`) opens `smoke.mp4` (2s, 25fps, mpeg4), plays 3 frames, seeks to 0.5s → `seek_done pos=0.500` → acquires a post-seek frame `pts=0.480` → **PASS** (re-run against the interrupt-callback build). Rust unit tests: `output_queue_evicts_oldest`, `session_roundtrip_software_frames`, `session_seek_clears_output_and_emits_complete`, `session_shutdown_interrupts_blocked_source` (all green). `cargo check -p engine-ffi --features linux-vaapi-vulkan,libplacebo` zero errors; `cargo xtask check-header` green; `engine_seek`/`engine_acquire_frame`/`engine_release_frame` exported from `libengine_ffi.so`.
- **Known limitation:** decode is un-paced (no A/V clock yet), so after a seek the caller may pop a frame near EOF rather than the exact target PTS. Clock pacing is the next step toward "real playback".

### 10. Clock pacing + seek hardening + EOF deferral + audio design — done, verified (2026-08)
Closes the un-paced-decode limitation (§9) and the Phase-5 seek-edge cases that are testable headlessly. Every change references `attached_assets/mpv/`.
- **Pacing (Step 2B):** `core::MediaClock` is wired into the render thread. `pace_frame` sleeps (≤10 ms slices) until the clock reaches each frame's PTS before presenting; decode still races ahead into the bounded frame channel, but the output queue never holds future-due frames. The first frame of a segment re-anchors the clock to its own PTS (`anchor_pending`, set on spawn and by `handle_seek_flush`), so post-seek playback resumes immediately at the keyframe. Model: mpv's VO thread (`vo.c` `vo_queue_frame`/`wait_until`, `:877-916`). Smoke test now prints paced `pts=0.000/0.040/0.080` and a post-seek frame at `pts=0.480`.
- **Seek hardening (Step 2D):** `clamp_seek_us` clamps absolute targets to `[0, duration]` when known (`get_playback_time` `[0, length]`, `playloop.c:555-569`; `cmd_seek` `MPMAX(0, len + v)`, `command.c:5960`). `handle_seek_command` coalesces rapid seeks — drains the ctrl channel, keeps the last target — like mpv `queue_seek` (`playloop.c:454`), so a trailing seek wins and the source sees exactly one seek.
- **EOF deferral (Step 2D):** the decode thread pushes a FIFO `EndOfStream` marker behind the final frame; the render thread, only after all frames are presented, enters `Ended`, emits `EndOfFile`, and pauses the clock (mpv `STATUS_DRAINING`→`STATUS_EOF`, `video.c:1092-1121`). `Ended` keeps `can_seek`/`can_play`; post-EOF seek resumes via `wait_for_seek_or_shutdown`.
- **Audio design (Step 2E):** `docs/08-audio-design.md` — `AudioBackend` trait modeled on `struct ao_driver` (`audio/out/internal.h:130-199`), push/pull split, PTS-tagged frames, delay-exposing state; ABI additions sketched. Implementation hardware-gated (Phase 5).
- **Frame pool (Step 2C) re-scoped hardware-gated:** reuse is only observable through the runnable libplacebo path (C shim), unavailable in this VM. Recycle-channel plumbing is in place; allocation reuse is deferred until Step 3.
- **Verified (headless):** C smoke test **PASS** (paced PTS + post-seek frame at target); new C EOF/seek-clamp test **PASS** (seek 99.0s on a 2.0s file → `pos=2.000`; `end_of_file duration=2.000`); 8/8 Rust tests (3 new) green under both feature sets; workspace `check --all-targets` 0 errors both feature sets; `cargo xtask check-header` green (no ABI change).

### 11. Property/state queries + event-queue overflow + seek clock-freeze — done, verified (2026-08)

Additive ABI + behavior refinements (Step 2F), every change mpv-referenced:
- **Pollable properties (ABI 0.2 → 0.3):** `engine_position(ctx)` — playback position in seconds clamped to `[0, duration]`, -1.0 when no file (mpv `time-pos`/`get_playback_time`, `playloop.c:555-569`); `engine_duration(ctx)` — -1.0 when unknown; `engine_state(ctx)` — returns an `ENGINE_STATE_*` code (`engine/ffi/src/lib.rs`, `core/state.rs` `to_c_code`).
- **Seek clock-freeze (behavior fix):** the clock previously ran during the decode+flush window, so `engine_position` was ~0.25s past the target by the time `SEEK_DONE` fired (observed `0.760` for a seek to `0.5`). `engine_seek` now freezes the clock at the target (mpv reports `last_seek_pts` while seeking); the first post-seek frame unpauses and re-anchors it (`playback_pts = video_pts`, `playloop.c:1135`). Now `pos_after_seek=0.500`.
- **Clock reset on load:** `MediaClock::reset()` (mpv resets `playback_pts` before a file starts, `playloop.c:266`); a freshly loaded file reports position 0, not the previous file's position.
- **Event-queue overflow:** full queue → overflow recorded → single `ENGINE_EVENT_QUEUE_OVERFLOW` surfaced once drained (mpv `choked` → `MPV_EVENT_QUEUE_OVERFLOW`, `client.c:720-735`/`:913-925`); critical events are no longer silently dropped.
- **Commands accepted while `Seeking`:** `can_play`/`can_pause`/`can_seek`/`can_load` all include `Seeking` (mpv: seek is async, commands always accepted; consecutive seeks coalesce to the last target).
- **Verified (headless):** 16/16 Rust tests green under **both** feature sets (7 core: 3 event-queue + 4 state; 8 ffi playback; 1 doc); `cargo xtask check-header` green; new C test `props_test.c` — 21 checks PASS (`pos_after_seek=0.500`, position-advance, target-during-seek, seek/play-while-seeking, position-reset-on-reload); `eof_test.c` re-run PASS.

### 12. Master-plan gap analysis + §8 decisions ratified — done (2026-08)

`docs/09-master-plan-status.md` is now the authoritative traceability matrix: every deliverable in `01-master-plan.md` mapped to status (DONE / COMPILE / DESIGNED / PARTIAL / NOT STARTED) with file pointers, plus a consolidated "what is left out" plan split into **VM-doable now** (property observe, dead-code cleanup, frame-pool plumbing tests, format-coverage tests, subtitle design doc, CI) and **hardware-gated** (lavapipe runtime → real GPU → macOS → Windows → Phase 5 → freeze 1.0). The last three unresolved §8 open decisions (subtitle rendering, `engine_wait_event` threading model, error-handling convention) were ratified in `04-decisions.md`; a design doc for subtitles (`docs/10-subtitle-design.md`) is scheduled.

### 13. Product shape ratified: libmpv-only library; frontend is consumer's job — done (2026-08)

Full-source analysis of `attached_assets/mpv/` (all ~13 subsystems surveyed) established where the mpv/libmpv line is and what that means for us:

- **The line is not in the engine.** `mpv` (binary) and `libmpv` (library) share one identical core (`MPContext`, `playloop.c`, demux/decode/filters/VO/AO, `command.c`). The only difference is what is bolted around it: mpv adds a *frontend* (terminal, keybindings, config files, scripting, JSON IPC); libmpv adds the *public C API* (`player/client.c` + `video/out/libmpv/render.c`) instead. Our `engine/core/` + `engine/ffi/` are exactly that "shared core + client API" pairing.
- **We are libmpv-only, deliberately.** `engine.h` = libmpv `client.h` + `render.h`. The app-side surface (input, config-frontend, scripting, IPC) is permanently out of scope — an embedding host never gets those from libmpv anyway.
- **Frontends/UI are built by others on top of us.** An mpv-like player UI is a consumer product over the library, not something we ship. We provide the embeddable lib, usable in various places.
- Recorded in `04-decisions.md`; the traceability matrix rows for `input/`/scripting/config-frontend are dropped.

### 14. Property observe + seek/pacing deadlock fix + dead-code removal (Step 2G) — done, verified (2026-08)

Step 2G of `05-next-steps.md`:
- **Property observe/subscribe (2G-1).** mpv `mpv_observe_property` analog, `client.c:1538`/`:1755`:
  - `engine/core/src/property.rs`: `PropertyKind` (Position/Duration/State), `PropertyRegistry` (per-observer id → kind + last value; `f64::NAN` forces the initial event). `pump()` does bit-wise `to_bits` change detection so events fire only on real change; getters and observers share `engine_core::value_for`, so polled and observed values can never disagree.
  - ABI 0.3 → 0.4 (additive): `engine_observe_property(ctx, id, name)`, `engine_unobserve_property(ctx, id)` (id 0 = remove all), `ENGINE_EVENT_PROPERTY_CHANGED` with `property_id`/`property_kind`/`property_value`. Errors: unknown property = `EngineError::NotFound` (-6), duplicate id = `InvalidState` (-5).
  - Initial event forced per observer (mpv sends the current value on observe); flushes wired into `engine_load_file`/`engine_play`/`engine_pause`/`engine_seek` and the render thread's per-tick pump (both playing and paused branches).
  - **Union layout bug found + fixed:** separate `property_id`/`property_kind`/`property_value` members in the C union corrupt one another (union members share offset 0); the payload is now a single packed `PropertyChangedData` struct member.
- **Seek/pacing deadlock (found while wiring observes):** `engine_seek` freezes the clock at the target; the decode thread races up to `CAP` frames ahead, so a pre-seek frame can carry a PTS *beyond* the target and be paced against the frozen clock forever — the render thread never reaches the blocking `SeekFlush` send, and the seek never completes (`saw seek_done` FAIL, deterministic for seeks issued ≥ ~250 ms into playback). Fixed with a shared `seek_in_flight` gate: `engine_seek` arms it, `pace_frame` skips pacing while armed (pre-seek frames are discarded, not presented), `handle_seek_flush` clears it. Regression test `session_seek_past_prefetch_does_not_deadlock` (the pre-fix build hangs on it) + C repro `seek_min_late` (seek at 400 ms now emits `SEEK_DONE pos=0.500`).
- **Dead-code removal (2G-2):** `core/thread_model.rs` (`ThreadSet`/`ShutdownToken`) deleted — it was an early 3-thread design (decode/render/event) superseded by `playback.rs`, which spawns its two threads directly. One threading model only, as planned.
- **Frame-pool plumbing tests (2G-3) re-scoped:** the plan assumed a keyed-LRU pool existed to unit-test, but the render-output frame pool (Step 2C) is NOT STARTED / hardware-gated, so there is no pool code. Writing a speculative LRU pool with no consumer would create the exact dead code 2G-2 removes. Recorded in `09-master-plan-status.md`; pool tests stay with 2C.
- **Verified (headless):** `cargo test --workspace --no-default-features` → 14 core + 10 ffi green (incl. the new deadlock regression test, 5 consecutive runs); `cargo check --workspace --all-targets` clean under both feature sets; `cargo xtask check-header` green (header unchanged by the fix — internal only); **`props_test.c` now 32/32 PASS** (`saw seek_done`, `no events after unobserve` fixed), `eof_test.c` 11/11 PASS, `seek_min_late`/`seek_min2` emit `SEEK_DONE` — all run with `LD_LIBRARY_PATH` prefixed with the Nix `glibc-2.40-36` + `gcc-15.2.0-lib` stores (the FFmpeg-flag-linked `.so` otherwise resolves the old `glibc-2.33`/`libstdc++`).

### 15. Audio decode + A/V sync + format coverage + subtitle doc + CI (Step 2G-4/5/6 + audio pipeline) — done, verified (2026-08)

The remaining VM-doable master-plan leftovers, plus the audio pipeline's headless-testable core:

- **Format-coverage decode tests (2G-4).** `engine/decode/tests/format_coverage.rs` — 3 tests / 6 codecs, all PASS headless:
  - `decodes_and_seeks_every_available_codec`: h264, mpeg4, vp8, vp9, av1, av1-aom — 10 frames each, monotonic PTS, backward seek ≥ 0.3 s (fixtures: VP8/VP9 in `.webm`, the rest in `.mp4`; encoder probing filters out audio-only encoders).
  - `video_decoder_skips_audio_packets`: interleaved libx264+aac — audio packets are skipped, not decoded as video.
  - `audio_only_container_reports_no_video_stream`: `DecodeError::NoVideoStream`.
- **Audio decode (Phase 2a).** `engine/decode/src/audio.rs` — `AudioDecoder` (`AVMEDIA_TYPE_AUDIO` stream select, send/receive loop, `AVERROR_EAGAIN` + flush-on-EOF, `avcodec_flush_buffers` on seek, interrupt flag) + `AudioFrame` (PTS, sample rate/channels/`AVSampleFormat`, plane-by-plane owned `data`). `DecodeError::NoAudioStream` added; `StreamInfo` gains `sample_rate`/`channels`. `tests/audio_decode.rs` 4/4 PASS (PCM + AAC both decode, metadata/sample-byte consistency, seek resumes ≥ target, video-only rejection).
- **`engine/audio` crate (Phase 2b).** New 11th workspace member (default-members too): `AudioBackend` trait modeled on mpv `struct ao_driver` (`init`/`uninit`/`reset`/`set_pause`/`start`/`write`/`get_state`/`list_devs`), `AudioFormat`/`SampleFormat` negotiation types (AV_SAMPLE_FMT-aligned), `AudioBackendState` (playing/delay/free/queued), `NullBackend` (mpv `ao_null`: bounded or unbounded buffer, simulated device consumption via `advance()`, pause/reset semantics). 6/6 unit tests green.
- **Core A/V sync (Phase 2c).** `engine/core/src/sync.rs` — `PtsQueue<T>` (PTS-ordered FIFO, stale-drop + binary-insert, seek-clear), `AudioSync` (`playing_audio_pts = written PTS − sink delay`, mpv `ao->pts − ao_get_delay`), `AvSync` (clock master switch + `SYNC_TOLERANCE_US` delay→clock correction). `TimedChunk` implemented for `AudioFrame`. 8/8 unit tests green. Capstone integration: `engine/audio/tests/av_sync_roundtrip.rs` (feature `ffmpeg`) decodes real WAV audio, buffers by PTS (feeds reversed, drains ordered), drains into a `NullBackend`, and proves the clock follows the speaker position — 2/2 PASS.
- **Subtitle design doc (2G-5).** `docs/10-subtitle-design.md` — libass via FFI (decision already made), `ass_library`+`ass_renderer` owned by the render thread, PTS-driven rendering composited as a BGRA overlay in the libplacebo pass, bitmap subtitles (PGS/DVB) via libavcodec converging on one overlay type, `engine_set_subtitles` ABI sketch, feature-gated so the default build stays libplacebo-only.
- **CI workflow (2G-6).** `.github/workflows/ci.yml` — `fmt`; headless tests on ubuntu/macOS/windows (`--no-default-features`); ffmpeg-gated decode + A/V-sync tests on ubuntu (apt `ffmpeg` + `libclang-dev`, drops the VM-only `.cargo/config.toml` env pins, locates libclang dynamically); `check-header` (via `cargo run -p xtask -- check-header`, verified green with the exact CI command); and a `matrix-plan` job that feeds `cargo xtask ci-matrix` JSON into the `feature-matrix` job via `fromJson` (best-effort: native-feature configs are runner-dependent per `03-environment.md`).
- **Workspace:** default-members now `core`/`decode`/`audio`/`ffi`; `cargo test --workspace --no-default-features` green everywhere (core 24, audio 6, decode audio-decode 4 + format-coverage 3, ffi 10); `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` zero errors.

## NOT real yet

| Item | Status |
|---|---|
| `engine_acquire_frame` | **Real** — pops a bounded evict-oldest output queue fed by decode/render (done 2026-08, see §9) |
| Seek end-to-end | **Working** — mpv-faithful demux seek + blocking `SeekFlush` marker + single `SeekComplete` (done 2026-08); clamped + coalesced (done 2026-08, see §10) |
| A/V clock pacing | **Real** — render thread paces each frame to the `MediaClock`; first post-seek frame re-anchors the clock (done 2026-08, see §10) |
| EOF / state machine | **Real** — `Ended`/`EndOfFile`/clock-pause deferred to the render thread after the last frame is presented (done 2026-08, see §10) |
| Property/state queries | **Real** — `engine_position`/`engine_duration`/`engine_state` over the C ABI; position clamps to `[0, duration]` and reports the seek target while seeking (done 2026-08, see §11) |
| Property observe/subscribe | **Real** — `engine_observe_property`/`engine_unobserve_property` + `ENGINE_EVENT_PROPERTY_CHANGED`, headless-verified (done 2026-08, see §14) |
| Render pipeline runtime | Compiles; `pl_renderer` never executed in this VM (software-decode path runtime-verified) |
| Frame-pool reuse | Not started (hardware-gated — needs runnable libplacebo, Step 2C) |
| Audio | **Partial** — `AudioBackend` trait + `NullBackend` + negotiation + core A/V sync (PTS FIFO, delay→clock correction) implemented + headless-tested (2026-08); platform backends (PipeWire/WASAPI/AUHAL) not coded (Phase 5, hardware-gated) |
| Subtitle rendering | Designed (`docs/10-subtitle-design.md`, libass via FFI); not implemented (Phase 5) |
| Interop matrix (NVDEC, D3D11VA×2, VideoToolbox) | Skeletons (Phases 3–5); only VAAPI→Vulkan is real code (compile-verified) |
| Present loop / on-screen playback | Impossible in this headless VM (no GPU, no live display server) |
| macOS/Metal + Windows/D3D | Skeletons (Phases 3–4) |
| Subtitles, NVDEC fast path | Not started (Phase 5) |

## Known debt

- **Runtime validation is impossible here** (headless VM): verify at compile/link level only; do not attempt on-screen presentation.
- **CI workflow committed but not yet run** — `.github/workflows/ci.yml` is written against `cargo xtask ci-matrix` + `check-header` and validated command-by-command in this VM, but no runner has executed it yet (repo has no remote/CI). First green run is expected on a Linux runner with ffmpeg + libclang + the native dev packages installed.

---

> **ARCHIVED (2026-08).** Superseded. See `../README.md` for the current doc map. Kept verbatim for provenance/session history.
