# Decisions Log

Recorded decisions with rationale. New entries go on top. Dates are approximate (session dates).

## 2026-10 — Bind, don't hand-roll: scope of the reuse rule (+ test-against policy)

Affirmed (verified 2026-10: every reuse binding is both declared AND used —
`ash` in `gpu-vulkan/src/{device,frame,swapchain}.rs` + `present/src/presenter.rs`
+ `interop/src/linux_vaapi_vulkan.rs`, `windows`/`objc2-metal` behind their
feature gates, `gpu_allocator::vulkan::Allocator` owned by `VulkanDevice`,
`raw-window-handle` throughout `present/`, FFmpeg behind `decode`,
`cpal`/`rubato` behind `cpal-output`; FFmpeg build confirmed with
`--enable-libdav1d`, so Tier-2 AV1 needs no direct dep). The rule, stated
precisely so agents stop at the right line:

- **Banned:** hand-written GPU algorithms — tone mapping, color science,
  texture-sharing protocols, memory allocators, window-system bindings,
  codec internals. If a mature crate/C-lib owns it, depend on it.
- **Required hand-work (the actual product):** the *sequences and
  orchestration* no library provides — per-pair import steps (export surface →
  image with modifiers → plane binding → sync), present blit loops, clock/
  threading/sync state machines, and the C ABI design itself. A binding
  existing never means integrated: `gpu-allocator` is wired yet frame-pool
  reuse (Step 2C) is still NOT STARTED — crates don't do the work for us.
- **Glue exception:** thin hand-written bridges where bindgen is fragile
  (`render/src/engine_placebo_shim.c` builds `pl_*` structs in C) are *using*
  the library, not reimplementing it. Same allowance for future libass glue.
- **Test-against policy (new):** bindings are proven only against real
  implementations — validation layers ON for every debug GPU run (wired at
  Phase-1 hardware time, not here), lavapipe/SwiftShader as the CI
  software-Vulkan floor (Step 3), and zero-copy claimed only with profiler
  evidence (`05-next-steps.md` Steps 3–4 verification updated accordingly).
  Correctness comes from usage patterns validated against `../mpv`
  (`vo_gpu_next.c`, `hwdec/*`), never from a binding's existence.

## 2026-10 — libmpv diff: two unbucketed items (per-symbol audit vs `../mpv`)

A per-symbol audit of our 22-function ABI 0.4 against libmpv's 45 `client.h`
functions found two items with no roadmap bucket:

- **Async request/reply plumbing** (`mpv_command_async`, `mpv_set/get_property_async`,
  `mpv_abort_async_command`, `mpv_wait_async_requests`, reply events
  `MPV_EVENT_COMMAND_REPLY`/`GET_PROPERTY_REPLY`/`SET_PROPERTY_REPLY`) →
  **post-1.0 decision, not 0.5–0.9.** Our event bus is synchronous push by
  design (`04-decisions.md` threading entry); async-over-C adds a request-table
  + cancellation + reply-routing layer the 0.x ABI does not need. Revisit only
  if a consumer proves sync dispatch insufficient.
- **`mpv_del_property`** → **fold into ABI 0.5** (one-line addition to plan 11's
  setter table: unknown/writable-name handling already exists; deletion is only
  meaningful once set exists). Proposed, not yet in `11-next-feature-plan.md`.
- Adjacent: log-message subscription (`MPV_EVENT_LOG_MESSAGE`) stays out —
  `tracing` internally, `WARNING`/`ERROR` + `engine_last_error` cover the
  embedder-visible subset (post-1.0 call if a log stream is ever wanted).

## 2026-10 — Correction: scripting/IPC/config ship *inside* libmpv (survey of `../mpv` @ 0.41)

Ground-truth survey (634 C/H/M/Swift files, ~232.6k lines — supersedes the
older 606/221k count): `meson.build` compiles `input/` (incl. IPC), `player/`
scripting (`lua.c`/`javascript.c`), `osdep/terminal-*`, and config parsing
**into the `libmpv` shared library**; the `mpv` binary is effectively just
`main()`. So the 2026-08 product-shape rationale ("an embedding host never gets
those from libmpv anyway") is factually wrong: a host *can* drive scripting,
client messages, and config files through `client.h` (`mpv_load_config_file`,
`MPV_EVENT_CLIENT_MESSAGE`, script-message commands).

What stands unchanged is the **scope decision itself**: we will not offer
scripting/IPC/config/terminal APIs (no `mpv_load_config_file`,
`mpv_create_client`, `MPV_EVENT_CLIENT_MESSAGE` analogs) — now justified as a
deliberate product cut (embeddable library, consumer owns the frontend), not as
a technical impossibility. Same for the full option layer (`mpv_set_option*`),
multi-client handles, OSD, and explicit hwdec selection.

Coverage snapshot from the per-symbol audit (ABI 0.4 vs libmpv client API 2.5):
**6/45 functions** (8 counting partials), **5/19 events** (mpv IDs have gaps —
do not map to a dense enum), **~4/21 error codes**, **0/10 formats** (everything
is `double` until 0.6), **0/8 render.h symbols** (FBO model replaced by
texture-grab). Property surface for parity: ~170 `command.c` table entries from
160 `mp_property_*` handlers; 87 commands in `mp_cmds[]`. Our roadmap (0.5→0.9)
covers the playback core of that; the rest is NEVER-scope above.

## 2026-10 — Ecosystem fit: what we adopt, reject, or defer (Tier ladder + no-wgpu + cpal interim)

Full per-layer mapping was worked out against the crates.io/C ecosystem (FFmpeg,
wgpu, libplacebo, VideoToolbox/MediaFoundation/VA-API bindings, cpal, libass,
streaming libs) and the real `../mpv` checkout. Rules below are binding; proposing
otherwise means reopening this entry with new evidence.

- **Runs-anywhere = Tier ladder, not "HW decode everywhere".** HW decode is
  per-silicon-per-codec (old iGPUs are H.264-only; Vulkan Video needs modern
  drivers), so Tier 0 can never cover "any device". The guarantee is playback
  anywhere: Tier 0 HW→zero-copy (Phases 1–4) → Tier 1 HW→readback→upload
  (fallback arm in each `interop/` row — design pending, headless-doable, highest
  robustness-per-effort) → Tier 2 SW decode→upload (`HwFrame::Software` path,
  half-built, never executed) → Tier 3 CPU present (`softbuffer`, last resort).
  Per-codec runtime probing selects the tier (study `mediadecode-ffmpeg`'s probe
  order). Tier 2, not Tier 0, is the "any device" answer.
- **wgpu rejected as core renderer.** It is a lowest-common-denominator layer
  (violates `01-master-plan.md` principle #2), breaks Tier 0 (HAL-only import,
  external textures DX12+Metal-only, fast API churn, no D3D11 backend — and our
  Windows target is D3D11/FL 11.0), and yields `wgpu::Texture` where our
  compositor contract needs native handles. Narrow Tier-3 evaluation only, and
  even there `softbuffer` is the default candidate. Same verdict for `naga`
  (wgpu-only), `glow`/`glutin`/`ANGLE` (no raw-GL path), `Geyser` (not ready).
  `surfman` skipped (context manager, not renderer; surfaces come from
  `raw-window-handle`).
- **libplacebo stays (v1); WGSL rewrite stays v2.** The "no Rust story" claim is
  false for us: `render/src/engine_placebo_shim.c` + `render/src/ffi.rs` +
  `render/src/pipeline.rs` is the committed pattern and tracks v7. `librashader`
  rejected for the engine (consumer-side FX).
- **Decode backbone stays `ffmpeg-sys-next`.** Rejected: `ffmpeg-next` 9
  (maintenance-only), `rsmpeg` (revisit on FFmpeg-major need only), direct
  codec crates (`openh264`/`libde265`/`vpx-rs` — FFmpeg covers them),
  pure-Rust H.264 (not production), GStreamer (heavier, placeholder Vulkan),
  libmpv/VLC wrappers (wrapping mpv contradicts the project). dav1d comes via
  the FFmpeg build, not direct. Study list: `cros-codecs` (post-1.0 native Linux
  path), `vk-video` (H.264-only today), `symphonia` (pure-Rust audio path).
- **Native HW APIs at their phases:** `objc2-video-toolbox`/`core-video`
  (Phase 3), `windows` Media Foundation/D3D11 (Phase 4; expect AV1→SW routing
  and D3D11↔DX12 sync pain per prior art), QSV/AMF/CUDA stay via FFmpeg.
- **Audio interim: `cpal` + `rubato` first, native backends after.** `08-audio-
  design.md` stays the target (PipeWire/WASAPI/AUHAL), but today we ship
  silence (`NullBackend`). `cpal` buys audible audio on all three OSes fast;
  `rubato` covers device-rate resampling (mandatory). `rodio`/`kira` rejected
  (we own the trait); direct Opus deferred.
- **Subtitles: libass stays; `rassa` rejected for now** (too new, fansub-corpus
  risk); `cosmic-text` rejected for the engine (UI text is consumer-side).
- **Windowing: `winit` as dev-dependency only** (harnesses/examples); the library
  takes `raw-window-handle` surfaces. Streaming/adaptive (DASH/HLS/RTSP/WebRTC)
  is post-1.0, not 0.5–1.0.

## 2026-08 — Audio decode + A/V sync core + format coverage + subtitle doc + CI (Step 2G-4/5/6)

- **`AudioFrame` carries raw `AVSampleFormat` as an `i32`, and the backend layer maps it — not the decode layer.** `AudioFrame.sample_fmt` keeps the FFmpeg enum value so `engine-decode` stays a thin wrapper; `audio/`'s `SampleFormat` enum (`#[repr(i32)]`, values = `AV_SAMPLE_FMT_*`) owns the `bytes_per_sample`/`is_planar` mapping for negotiation. The decode crate's `bytes_per_sample()` helper keeps a non-ffmpeg fallback table so the crate compiles without the `ffmpeg` feature.
- **A/V sync lives in `engine-core` and is backend-agnostic by design.** `core` must not depend on `decode`/`audio` (audio depends on both), so `PtsQueue<T>`/`AudioSync`/`AvSync` deal in PTS integers + seconds + a `TimedChunk` trait; `engine-decode` implements `TimedChunk for AudioFrame` (legal: decode already depends on core). The ffi layer wires `PtsQueue<AudioFrame>` → `AudioBackend` concretely. `playing_audio_pts = written PTS − sink delay` (mpv `ao->pts − ao_get_delay`), correction re-anchors the clock only when audio is master and `|desync| > 40 ms`.
- **AAC overshoot is expected, not a bug.** AAC encodes 1024-sample frames, so 1 s@44.1 kHz yields ~45056 samples (44 × 1024); decode tests must tolerate the padding rather than assert exact 44100.
- **Feature-gate integration tests that decode real media.** `audio/`'s `av_sync_roundtrip` test is `required-features = ["ffmpeg"]` so `cargo test --workspace --no-default-features` stays pure-Rust (the `ffmpeg_available()` CLI check alone is insufficient — a present CLI + absent feature panics on `NotBuilt`).
- **CI deletes the VM-only `.cargo/config.toml` in jobs that need native deps.** Its Nix-store `LIBCLANG_PATH`/`PKG_CONFIG_PATH_FOR_TARGET` pins are `force = true`, so ambient env cannot override them; the workflow removes the file and locates libclang dynamically instead of fighting the pin with `--config`. The feature-matrix job is best-effort (`continue-on-error`) because native-feature configs are runner-dependent (see `03-environment.md`).
- **xtask expects CWD = workspace root** (it uses `current_dir()` as the workspace root for `cbindgen.toml`/`ffi/`). CI runs `cargo run -p xtask -- check-header` from the repo root.

## 2026-08 — Property observe (Step 2G-1) + seek/pacing deadlock fix + `thread_model.rs` removed

- **Observe = per-observer registry keyed by id, flushed per tick; getters and observers share one `value_for`.** `engine_observe_property(ctx, id, name)` registers `(PropertyKind, last_value)` in `core::property::PropertyRegistry`; a pump flushes changed values onto the event bus (bit-wise `to_bits` change detection, `f64::NAN` forces the initial event — mpv sends the current value on observe). Getters and observers both call `engine_core::value_for`, so a polled and an observed value can never disagree. `engine_unobserve_property(ctx, id)` removes one; id `0` removes all (mpv `mpv_unobserve_property`, `client.c:1576-1594`). Events already queued before unobserve are **not** withdrawn — exactly like mpv, which only unregisters the observer.
- **The `EngineEventData` union payload must be a single packed struct, not separate members.** The first version used separate `property_id`/`property_kind`/`property_value` fields; because they are union members they all live at offset 0 and overwrite each other. The payload is now one `PropertyChangedData` struct member.
- **A seek freezes the clock, so the render thread must not pace pre-seek frames past the target.** `engine_seek` pauses the clock at the target (mpv reports `last_seek_pts`); the decode thread races up to `CAP` frames ahead, so a pre-seek frame can carry a PTS beyond the target and `pace_frame` would sleep against the frozen clock forever — never reaching the blocking `SeekFlush` send (`do_seek`), deadlocking the seek (observed deterministically for seeks issued ≥ ~250 ms in). Fixed with a shared `seek_in_flight` atomic: `engine_seek` arms it, `pace_frame` returns immediately while armed (pre-seek frames are discarded, not presented), `handle_seek_flush` clears it, and `do_seek`'s error path releases it. Pre-seek output is still discarded by `handle_seek_flush`'s `output.clear_and_drop()`, so no stale frame is ever presented.

## 2026-08 — Product shape = libmpv-style library; the player frontend is out of scope

From the full-source analysis of `../mpv/` (606 files, ~221k lines; surveys of `video/`, `filters/`, `player/`, `demux/`-adjacent plumbing, the public API in `include/mpv/*.h`, options/input/threading):

- **Where the "mpv vs libmpv" line actually is:** there is **no** split in the playback engine. `mpv` (the binary) and `libmpv` (the library) share the *identical* core — `MPContext` + `playloop.c` + demux/decode/filters/VO/AO + `command.c` (`player/`). The separation is only the layer attached around that shared core:
  - **mpv binary** = shared core + a *frontend*: terminal UI, keybindings (`input/`), config-file loading (frontend half of `options/`), lua/js scripting, JSON IPC server.
  - **libmpv** = shared core + the *public C API* instead of that frontend: `player/client.c` (implements `client.h`) and `video/out/libmpv/render.c` (implements `render.h`). The embedder drives the same core via `mpv_command`/`mpv_wait_event`/render API; no auto-play, no terminal.
- **Decision: this project is libmpv-only.** Our `engine.h` is the analog of libmpv's `client.h` + `render.h`; our `core/` + `ffi/` map to the shared core + the client-API layer. Everything from mpv's *app* side — input keybindings, terminal, config-file auto-loading, JSON IPC, scripting — is **permanently out of scope**, not "later". Embedding hosts get none of that from libmpv anyway; they drive via the API.
- **Frontends/UI are the consumer's job.** An mpv-like UI or frontend (CLI player, GUI, web player) is a *product someone else builds on top of our library*, exactly as apps are built on top of libmpv today. We ship the embeddable library usable in various places; we do not ship a player application. Consumers bind `engine.h` and bring their own presentation/compositor/UI.
- **Consequences for the gap list:** `input/`, the config-frontend half of `options/`, and the scripting dirs are removed from the traceability matrix (`docs/09-master-plan-status.md`). What remains of "the libmpv layer" on our side is completing the `client.h` contract in `ffi/` (property observe → set/get property → command-as-node → wakeup callbacks → hooks) plus the render-API contract (our `engine_acquire_frame` texture-grab model vs mpv's render-into-your-FBO callback model).

## 2026-08 — Master-plan §8 open decisions ratified

These close out the remaining "don't defer these" decisions from `01-master-plan.md` §8. Full traceability: `docs/09-master-plan-status.md`.

- **Subtitle rendering = libass via FFI.** Same rationale as libplacebo: text shaping/rendering is correctness-heavy existing work, not differentiation (`01-master-plan.md` §9). Lifecycle: an `ass_library` + `ass_renderer` owned by the **render thread** (like the libplacebo pipeline), fed PTS-tagged subtitle events decoded alongside video, rendered to a BGRA overlay composited with the output texture. ABI sketch (future, Phase 5): `engine_set_subtitles(ctx, path)`, `engine_subtitles_enabled(ctx, bool)`, and the existing event bus carries `ENGINE_EVENT_SUBTITLE_TRACK_*` changes. Full design doc pending (`docs/10-subtitle-design.md`).
- **`engine_wait_event` threading model = blocking-wait-with-timeout over a bounded typed channel, no injected callbacks.** A consumer may block on `wait(timeout)` or poll via `try_recv`; producers push non-blocking and overflow surfaces as `ENGINE_EVENT_QUEUE_OVERFLOW`. This mirrors mpv's `mpv_wait_event` (a poll on a wakeup pipe) and keeps the Rust-side UI integration natural (async-channel compatible) without exposing any callback-based API across the C boundary.
- **Error handling convention = return codes (negative = error) + `engine_last_error(ctx)` C string; no out-parameters.** Applied uniformly since the first slice; now formally ratified. `ffi/src/lib.rs` design-rule #2.

## 2026-08 — Dead `core/thread_model.rs` (`ThreadSet`/`ShutdownToken`)

`playback.rs` spawns the decode/render threads directly with its own `Shared`/shutdown channels; the planned `ThreadSet` orchestrator is unused. Decision: **do not delete without a consumer** — next touch (Step 2G) either migrates `playback.rs` onto it or removes it, so the tree has exactly one threading model. **RESOLVED (2026-08, Step 2G-2):** deleted — `playback.rs` is the one threading model.

## 2026-08 — Phase-1 playback queue + seek

- **Two-thread model (decode + render) with a FIFO frame channel.** The decode thread owns FFmpeg demux/decode; the render thread owns the libplacebo pipeline, the output queue, and the recycle channel, so every GPU resource is torn down on its owning thread. mpv's structural equivalent is the filter chain + `vo` thread boundary.
- **`SeekFlush` uses a blocking `send`, never `try_send`.** The flush marker must be FIFO-ahead of every post-seek frame; a `try_send` against a full channel silently drops the marker and the render thread keeps stale pre-seek frames (this was the original end-to-end seek bug). Mirrors mpv `mp_seek` → `reset_playback_state` → `mp_filter_reset` ordering (`playloop.c:290`, `video.c:98-110`).
- **The output queue evicts the oldest frame when full** (freshest wins), matching mpv vo semantics. Consequence for un-paced decode: after a seek the caller may pop a frame near EOF rather than the exact target PTS, because decode races ahead before the caller acquires. The C smoke test therefore asserts only a lower bound on post-seek PTS (the flush clears the queue, so anything popped after `seek_done` is genuinely post-seek). Clock pacing is future work.
- **`SeekComplete` fires exactly once**, on the render thread, when the first post-seek frame arrives; the reported position is read from `seek_target_us`. Mirrors mpv `handle_playback_restart` (`playloop.c:1153`). The `awaiting_seek` latch is armed by `SeekFlush` and cleared by the first frame, so it cannot double-fire.
- **Demux seek is mpv-faithful:** `avformat_seek_file` with `AVSEEK_FLAG_BACKWARD` first, retry without the flag on failure — `demux_lavf.c:1827-1828` and `1877-1883`. Previously passed `0` (forward/any), which could seek past the target keyframe. Verified: `seek(500_000)` snaps to pts=0.480, the keyframe before the target.
- **Frame lifetime guard:** the decode crate attaches a refcounted `AVFrame` clone (`AvFrameGuard`) to each `HwFrame` so the backing VAAPI surface / software buffer stays alive until the interop + render pipeline is done with it; the old "unref immediately" behavior returned the surface to the pool too early.
- **`av_buffer_ref` NULL guard in `hw_accel.rs`:** software decode uses a null `av_hw_device_ctx`, and `av_ref()` must return NULL rather than dereferencing it, keeping `avctx->hw_device_ctx` NULL for the FFmpeg software path.
- **`shutdown()` is interruptible via an `AVIOInterruptCB` cancellation flag.** The decode thread can be blocked inside `av_read_frame`/`avformat_seek_file` on an unresponsive source, so `shutdown()` (and thus `engine_destroy`) could hang. Fix: a shared `Arc<AtomicBool>` flag is installed on the demuxer's `fmt_ctx` via `AVIOInterruptCB`; `shutdown()` sets it first, FFmpeg aborts I/O with `AVERROR_EXIT`, and the demux maps that to `DecodeError::Interrupted` — which the decode loop treats as a clean stop (mpv semantics: `AVERROR_EXIT` is a stop signal, not an error, `demux/demux.c`/`stream/stream.c` interrupt-callback pattern). The flag also outlives the format context: the demuxer's `Drop` closes `fmt_ctx` before the `Arc` field drops. Regression-tested by `session_shutdown_interrupts_blocked_source` (a source that blocks until the flag is set, asserting shutdown returns < 5s).

## 2026-08 — Clock pacing + seek hardening + EOF deferral (Steps 2B/2D)

- **The render thread is the pacing point, not the decode thread.** Decode races ahead into the bounded frame channel; `pace_frame` sleeps until the clock reaches each frame's PTS before presenting. This is mpv's VO-thread model (`vo.c` `vo_queue_frame` sets `wakeup_pts = frame->pts + MPMAX(frame->duration, 0)` at `:877-890`; `wait_until` sleeps at `:905-916`). Do not gate decode on the clock — it would defeat the decode-ahead buffering that keeps the pipeline fed.
- **First-frame-of-segment clock re-anchor (`anchor_pending`).** On spawn and after every `SeekFlush`, the first presented frame re-anchors the `MediaClock` to its own PTS, so post-seek playback starts immediately at the keyframe rather than waiting out the gap between the seek target and the keyframe. (mpv likewise starts the video clock at the first frame of a segment.)
- **Absolute seeks clamp to `[0, duration]`** when the duration is known (`clamp_seek_us`): mirrors `get_playback_time` clamping the reported position to `[0, length]` (`playloop.c:555-569`) and `cmd_seek`'s `v = MPMAX(0, len + v)` (`command.c:5960`). When duration is unknown, clamp below 0 only; the demuxer clamps within its own range.
- **Rapid seeks coalesce to the last target.** `handle_seek_command` drains the ctrl channel and keeps only the newest `target_us`, performing one decoder seek — mpv `queue_seek` overwrites `mpctx->seek` rather than enqueueing (`playloop.c:454`). A trailing seek always wins; the source sees exactly one seek.
- **EOF is a render-thread event (`Ended` + `EndOfFile` + clock pause), deferred behind the final frame.** The decode thread pushes a FIFO `EndOfStream` marker (blocking send, which is also provably unblocked by shutdown since the render thread drains its channel on exit). Only after every frame has been paced/presented does the render thread end playback — mpv `STATUS_DRAINING` → `STATUS_EOF`, with the last frame's duration counted out first (`video.c:1092-1121`). `Ended` keeps `can_seek`/`can_play` true so a post-EOF seek resumes decoding (decode parks in `wait_for_seek_or_shutdown`).
- **Audio backends follow the video "expose real backends" rule** via a single `AudioBackend` trait modeled on mpv's `struct ao_driver` (`audio/out/internal.h:130-199`), push/pull split, PTS-tagged frames, delay-exposing state. See `docs/08-audio-design.md`.
- **Frame-pool reuse (Step 2C) is hardware-gated.** Texture handle reuse is only observable through the runnable libplacebo path (`RenderOutput::create_output_tex` + `engine_placebo_shim.c`), which this VM cannot run; a headless test could only assert handle equality on the synthetic path, which exercises nothing real. The earlier "(VM-doable)" label was wrong; deferred until Step 3's lavapipe runtime exists.

## 2026-08 — Property/state queries + event-queue overflow + seek clock-freeze (Step 2F)

- **Pollable state surfaced over the C ABI (`engine_position` / `engine_duration` / `engine_state` + `ENGINE_STATE_*`).** Consumers previously had no way to query position except waiting for events. `engine_position` mirrors mpv's `time-pos` property: while a seek is in flight it reports the seek target (mpv `last_seek_pts`, `playloop.c:550-552`), and the value clamps to `[0, duration]` (`get_playback_time`, `playloop.c:555-569`); -1.0 when no file is loaded. `engine_state` returns the stable `PlaybackState` code so a UI can poll instead of only consuming events. Additive → API version `0.2 → 0.3`.
- **The clock is frozen at the seek target for the duration of a seek; the first post-seek frame unpauses and re-anchors it.** Previously the clock kept running during the decode+flush window, so by the time `SEEK_DONE` fired `engine_position` reported ~0.25s past the target (observed `0.760` for a seek to `0.5`). Fix: `engine_seek` re-bases then `pause()`s the clock; the render thread's `anchor_pending` path now always re-anchors to the first post-seek frame's PTS and `resume()`s (no-op when already running). This is exactly mpv: position = `last_seek_pts` while seeking, `playback_pts = video_pts` once the frame is displayed (`playloop.c:1135`). Regression-tested by `props_test.c` (`pos_after_seek=0.500`; ephemeral `/tmp` harness, wiped on reset).
- **A fresh `load_file` resets the clock.** `MediaClock::reset()` returns the clock to its initial stopped state; without it a newly loaded file reported the previous file's position (mpv resets `playback_pts = MP_NOPTS_VALUE` before starting a file, `playloop.c:266`).
- **A full event bus is no longer a silent drop.** `push` records overflow when `try_send` fails; the consumer surfaces a single `ENGINE_EVENT_QUEUE_OVERFLOW` once the queue drains — mpv's `choked` flag and `MPV_EVENT_QUEUE_OVERFLOW` recovery in `send_event` (`client.c:720-735`) and `mpv_wait_event` (`client.c:913-925`).
- **`play`/`pause`/`seek`/`load_file` are accepted while `Seeking`.** A seek is asynchronous; mpv's command dispatcher accepts these in any core state and coalesces consecutive seeks (`queue_seek` overwrites `mpctx->seek`). The seek's completion lands in whatever play/pause state the user left the engine in (`resumed` flag). Unit-tested in `state.rs`.



- **HDR metadata follows libplacebo v5+ semantics (migrated 2026-08, v3→7.349).** `pl_color_space.hdr` (`struct pl_hdr_metadata`) holds **absolute cd/m²**: `max_luma`/`min_luma` from mastering-display metadata, `max_cll`/`max_fall` from content light levels (informational — libplacebo ignores CLL for tone-mapping). The v3 model (relative `sig_peak`/`sig_avg`, mastering "overriding" MaxCLL) is gone; this supersedes the earlier v3 priority decision. Sanity check mirrors `pl_map_hdr_metadata` exactly (`max_luma < 5.0 || min_luma >= max_luma` → 0).
- **`pl_frame_from_avframe()` direct-call was REJECTED.** mpv itself does not use it — it has no live `AVFrame` at render time, keeping an `mp_image_params` abstraction like our `ColorMetadata`, and it populates colour fields via the `pl_*_from_av` helpers (`mp_image.c:1122-1130`). Additionally it would map NV12 as 2 planes while our render path wraps NV12 as a single multi-plane VkImage. Field-by-field construction is the mpv-matching approach.
- **`hdr_min_luma` is now live** (v5+ `pl_hdr_metadata.min_luma`); it was reserved/unused under v3. Wired end-to-end from `ColorMetadata` → `engine_pl_render_image`.
- **Non-HDR frames leave `pl_color_space.hdr` zeroed** (memset of the frame struct), so libplacebo's tone-mapping is never triggered for SDR content. (Supersedes the v3 explicit `sig_peak = sig_avg = 0`.)
- **libplacebo v6+ context is a `pl_log`.** `pl_context_create(api_ver, &params)` no longer exists; create a `pl_log` via `pl_log_create(api_ver, &params)` (compat alias `pl_context`). Types `pl_vulkan`/`pl_tex`/`pl_fmt`/`pl_renderer` are now typedefs (`pl_vulkan_t` etc.) — anonymous `struct pl_vulkan` etc. are gone. See `03-environment.md` for pinned versions.

## 2026-08 — Render pipeline design

- **Write a small C shim for the libplacebo FFI** (`engine_placebo_shim.c`) instead of hand-rolling raw Rust bindgen bindings — avoids replicating fragile struct layouts (`pl_vulkan`, `pl_renderer`, `pl_tex`, `pl_frame` construction happens in C). This was the plan when the shim was created.
- **Drop-order safety:** `RenderPipelineHandle` declares `pipeline` before `device`, so libplacebo wrappers release before the `VkInstance`/`VkDevice` they reference is destroyed (use-after-free prevention).
- **`engine-render` `cc` is a non-optional build-dependency.** The build.rs referenced it unconditionally; making it optional broke default `cargo check --workspace`.

## Earlier sessions — Build / environment

- **pkg-config on Replit/NixOS:** `PKG_CONFIG_PATH_FOR_TARGET` is authoritative over `PKG_CONFIG_PATH`; override it in `.cargo/config.toml` `[env]` with `force = true` (see `03-environment.md`). `~/.bashrc` is read-only.
- **ash 0.38 API change:** extension-loader methods (`destroy_swapchain`, `destroy_surface`, `acquire_next_image`, `create_swapchain`, `get_swapchain_images`) no longer take the device/instance handle as the first argument. "Wrong number of arguments" on ash extension calls ⇒ same class of issue; check `Cargo.lock` ash version against the call signature.
- **`OwnedFd::from_raw_fd`** needs `use std::os::fd::FromRawFd as _;` in scope (missing-trait-import failure mode in `hw_accel.rs`).
- **Invalid escape sequences** in generated Rust string literals (`\ ` backslash-space meant to be `\t`), plus stray curly quotes / em-dashes — a recurring copy-paste failure mode.
- **`AVMasteringDisplayMetadata`/`AVContentLightMetadata` are manual `repr(C)` structs** (stable FFmpeg ABI), not bound by `ffmpeg-sys-next`.

## Process / policy

- **Headless-VM policy:** compile/link verification only. Do not attempt real presentation or VAAPI decode here; reframe "run on hardware" as "verify logical/structural correctness as far as the environment allows". (`vainfo`/`vulkaninfo`/`$DISPLAY` may all be dead in this VM — verified live.)
- **mpv source is the authoritative reference** for correctness-critical interop/colour work (`../mpv/`). Headers tell you what is *legal* to call; mpv's usage (`vo_gpu_next.c`, `mp_image.c`) tells you what is *correct*. Do not re-derive struct-filling logic from headers alone.
- **`engine.h` is hand-maintained after cbindgen** (custom preamble, `_pad` field, `ENGINE_EVENT_*` macros). Edits are by hand in that style; reconciling with cbindgen is open debt (see `05-next-steps.md` step 1).
- **Session-quota pattern:** every session so far has been cut off by usage limits, usually right before a batch of new files. When running low: finish and `cargo check` whatever is mid-edit before starting anything new, and update the handoff docs with precise state. Half-written uncompiled files with no note are the most expensive thing to inherit.
- **Verify before stopping:** always end with `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` (zero errors) and update `docs/02-current-state.md` / `docs/09-master-plan-status.md`.
