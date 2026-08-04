# Next Steps — Recommended Work Order

Analysis of what to do next, in order, using `attached_assets/mpv/` as the authoritative reference. Each step lists *what*, *why it's next*, *mpv reference*, and *verification*.

**Constraints that shape this order:**
- This VM is headless: no VAAPI GPU, no live display server, no software-Vulkan ICDs (verified). Work is compile/link-verified here; runtime validation must happen on real hardware later.
- Every session so far has been cut off by quota mid-task — finish and verify before stopping (see `04-decisions.md` process entries).
- Ordering rationale: cheap confidence first (steps 1–3 need no hardware), then the actual Phase-2 deliverable, then hardware-dependent validation, then the later phases.

---

## Step 0 — Confirm the baseline (5 min, every session)

```sh
cd engine && cargo check --workspace --features linux-vaapi-vulkan,libplacebo
```
Must be zero errors, warnings only. If not, the environment differs or something regressed — diagnose before writing new code (see `03-environment.md`).

---

## Step 1 — Reconcile `engine.h` with cbindgen — DONE (2026-08)

**Status: complete.** Rust source is the source of truth; `engine.h` is generated. `cargo xtask check-header` green, `gen-header` zero diff, C/C++ smoke tests pass. Full log: `docs/06-cbindgen-reconciliation.md` §9.

**What (original):** `cargo xtask check-header` is currently red on the committed baseline. The checked-in header is hand-maintained after cbindgen: custom preamble, `_pad` field, `ENGINE_EVENT_*` macros. Move those hand-written parts into the Rust `ffi` sources so cbindgen can reproduce them (e.g. `#[cbindgen::preamble]` for the comment block, `include!` or a source-level `struct` for `_pad`, `#[cbindgen::enum_prefix]`/constants for the event macros), then make `check-header` green.

**Why it's next:** every remaining ABI change (step 2) touches `engine.h`. A header that can be cleanly regenerated removes the highest-frequency source of hand-edit drift and makes the C contract and the Rust implementation provably synchronized. Pure code work, no GPU needed.

**Verification:** `cargo xtask check-header` green; `cargo xtask gen-header` produces no diff; full `cargo check --workspace --features linux-vaapi-vulkan,libplacebo`.

---

## Step 2 — Wire `engine_acquire_frame` to a real decode→render→output queue — DONE (2026-08)

**Status: complete.** `engine_acquire_frame` pops from a bounded evict-oldest output queue fed by a decode thread (`engine-ffi`'s `DecodeSource`) and a render thread that owns the pipeline, the queue, and the recycle channel. Seek works end-to-end over the C ABI (`engine_seek` → ctrl channel → mpv-faithful `AVSEEK_FLAG_BACKWARD` demux seek → blocking `SeekFlush` FIFO marker → render clears pre-seek output → one `SeekComplete`). C smoke test passes (`seek_done pos=0.500` then a post-seek frame `pts=0.480`); Rust unit tests green; `cargo xtask check-header` green; symbols exported from `libengine_ffi.so`. Full detail and rationale: `docs/02-current-state.md` §9, `docs/04-decisions.md` (2026-08 Phase-1 playback queue + seek).

**Remaining (VM-doable, split out below):** Steps 2B (clock pacing), 2D (seek hardening + EOF state/event completeness), 2E (audio backend design), 2F (property/state queries, event-queue overflow, seek clock-freeze), and 2G (property observe, dead-code removal) are DONE; 2C (render-output frame pool) was re-scoped to HARDWARE-GATED (needs the runnable libplacebo path). Shutdown is no longer a concern: it is interruptible via an `AVIOInterruptCB` cancellation flag (blocking FFmpeg I/O aborts with `AVERROR_EXIT` → `DecodeError::Interrupted`), regression-tested by `session_shutdown_interrupts_blocked_source`. C smoke tests live in `/tmp/opencode/` (not committed). Remaining VM-doable: format-coverage decode tests, subtitle design doc, CI workflow — all **DONE (2026-08, Step 2G-4/5/6)**.

**What (original):** `engine_acquire_frame` is currently a stub returning `NULL` (`engine/ffi/src/lib.rs:316`). Make `EngineCtx` own the full chain and pop from a render-output queue:

1. A decode thread using `engine-decode` (FFmpeg demux/decode → `HwFrame`), the `Software` `HwFrame` variant as a fallback.
2. Import each frame via `interop/linux_vaapi_vulkan` → VkImage.
3. Feed the VkImage into the existing `RenderPipeline` (libplacebo shim) to produce the processed frame.
4. A bounded render-output queue of `EngineFrame`s; `engine_acquire_frame` pops non-blocking, `engine_release_frame` returns the frame to the pool (it currently `Box::drop`s instead of recycling).

**Why it's next:** this is the master plan's Phase 2 milestone — the actual differentiator (video as a first-class texture handed to a compositor through the C ABI). It builds directly on everything done so far (`engine_init_renderer`/`engine_renderer_ready` already live on the ctx), and it is fully compile/link-verifiable here. It also unblocks the only runtime smoke test possible in this VM (step 3).

**mpv reference:** mpv's frame lifecycle and the decode→render plumbing live in:
- `attached_assets/mpv/video/mp_image.c` — `mp_image` lifecycle, colour-field mapping (`:1122-1130`), reference-counted frame recycling (the model for our `EngineFrame` pool).
- `attached_assets/mpv/video/out/vo_gpu_next.c` — how a real player drives the libplacebo pipeline per frame:
  - `map_frame` (`:855`) and `unmap_frame` (`:991`) — the `pl_frame` ↔ `mp_image` bridge; note the chroma-location update at `:929-930`.
  - `draw_frame` (`:1218`), `pl_renderer_create` (`:2427`), swapchain start/submit (`:1441`, `:1668`).
- `attached_assets/mpv/filters/` — the demux→decode→vo chain model for our decode thread and queue.

**Verification:** full workspace check with both feature sets; confirm `engine_acquire_frame`/`engine_release_frame` are exported from `libengine_ffi.so`; a unit test that calls acquire→native_handle→release against a `Software`-decoded frame exercising the queue logic.

---

## Step 2B — Clock pacing (make playback real, VM-doable) — DONE (2026-08)

**Status: complete.** `core::MediaClock` is now wired into the render thread: it
paces presentation so each frame waits until the clock reaches its PTS (the
decode thread still races ahead into the bounded frame channel). The first frame
of a segment (spawn or post-seek) re-anchors the clock to its own PTS, so a seek
resumes immediately at the keyframe instead of stalling. C smoke test now shows
paced frames (`pts=0.000/0.040/0.080`; previously all ~1.88) and a post-seek
frame at the target; Rust unit test `session_paces_frames_against_clock` green.

**mpv reference:**
- `video/out/vo.c` — the VO thread is the pacing point: `vo_queue_frame` sets `wakeup_pts = frame->pts + MPMAX(frame->duration, 0)` (`:877-890`) and `wait_until` sleeps the VO thread until realtime reaches it (`:905-916`). Our render thread is the VO analog.
- `player/video.c` `calculate_frame_duration` (`:956-967`) — frame duration = next PTS − current PTS; EOF handling adds the last frame's duration (`:1098-1100`).
- `player/playloop.c` `get_playback_time` (`:555-569`) — playback position clamps to `[0, length]`.

**Verification:** `session_paces_frames_against_clock` (frame NOT pushed before
its PTS, pushed after); C smoke test PASS with paced PTS + post-seek frame at
the target.

---

## Step 2C — Render-output frame pool — HARDWARE-GATED (re-scoped 2026-08)

**Status: queued (hardware-gated, moved off the VM-doable path).** `engine_release_frame` returns frames over the recycle channel, but the render thread only frees the resources (`recycle_drop`); each new frame still allocates a fresh import/`pl_tex`. Make the render thread keep released output slots and reuse the texture allocation for subsequent frames so steady-state play stops allocating.

**Why hardware-gated (re-scope):** real texture reuse is only observable through
the runnable libplacebo path (`RenderOutput::create_output_tex` + the C shim
`engine_placebo_shim.c`), which this VM cannot run (no software-Vulkan ICDs) —
a headless test can only assert handle equality on the synthetic software path,
which does not exercise the allocation being reused. Deferred until Step 3's
lavapipe runtime validation exists. (The earlier "(VM-doable)" label was wrong.)

**mpv reference:** `video/mp_image_pool.c` — LRU reuse of decoded frame buffers (`mp_image_pool_get_no_alloc` at `:122-187`, `order`/`lru_counter` at `:71`).

**Verification (when unblocked):** a unit test asserting repeated acquire/release reuses the same underlying handle (deterministic via synthetic outputs); zero allocation after warm-up.

---

## Step 2D — Seek hardening + event/state completeness (VM-doable) — DONE (2026-08)

**Status: complete.** Seeks now clamp to `[0, duration]` when the duration is
known (`clamp_seek_us`, mpv `get_playback_time` + `cmd_seek` semantics) and
rapid back-to-back seeks coalesce into the last target (`handle_seek_command`,
drains the ctrl channel — mpv `queue_seek` overwrites `mpctx->seek`), so a
trailing seek always wins. EOF is deferred to the *render* thread: the decode
thread pushes a FIFO `EndOfStream` marker behind the final frame, and only once
that marker is processed (all frames presented, clock paused) does the engine
emit `EndOfFile` and enter `Ended` (mpv `STATUS_DRAINING` → `STATUS_EOF`).
`Ended` keeps `can_seek`/`can_play` true so a post-EOF seek resumes decoding.

**Verification:** unit tests `clamp_seek_us_clamps_to_playable_range`,
`session_coalesces_rapid_seeks`, `session_emits_eof_after_last_frame_presented`
(all green, 8/8); C smoke test still PASS; C EOF test (`/tmp/opencode/eof_test.c`):
seek to 99.0s on a 2.0s file reports `seek_done pos=2.000` (clamped) and
`end_of_file duration=2.000` after the last frame.

**mpv reference:** `player/command.c` `cmd_seek` (`:5921-5966`; negative target
= seek-from-end, `v = MPMAX(0, len + v)` at `:5960`), `player/playloop.c`
`get_playback_time` (`:555-569`) clamps position to `[0, length]`, `queue_seek`
(`:454`) coalesces, and `player/video.c:1092-1121` drains the last frame before
`STATUS_EOF`.

---

## Step 2E — Audio backend decision tree (design only, VM-doable) — DONE (2026-08)

**Status: complete.** Design doc written: `docs/08-audio-design.md`. A single
`AudioBackend` trait modeled on mpv's `struct ao_driver`
(`audio/out/internal.h:130-199`), a push/pull split (PTS-tagged frames),
delay-exposing state for A/V sync, and native-per-platform backends (WASAPI /
CoreAudio AUHAL / PipeWire-PulseAudio) with a null fallback — mirroring the
video "expose real backends" principle. ABI additions sketched (device list,
configure/negotiate, play/pause/seek, delay, hotplug event). Implementation is
Phase 5 and hardware-gated.

---

## Step 2F — Property/state queries + event-queue overflow + seek clock-freeze (VM-doable) — DONE (2026-08)

**Status: complete.** Three additive, mpv-referenced ABI/behavior refinements:

1. **Property/state queries** — consumers can now poll instead of only waiting on
   events: `engine_position(ctx)` (clamped to `[0, duration]`, -1 when no file),
   `engine_duration(ctx)` (-1 when unknown), `engine_state(ctx)` (returns an
   `ENGINE_STATE_*` code matching `PlaybackState`). Mirrors mpv's `time-pos` /
   `duration` / `pause`-family properties (`get_playback_time`,
   `playloop.c:555-569`; `get_time_length`).
2. **Event-queue overflow** — a full event bus no longer drops events silently:
   overflow is recorded and surfaced as one `ENGINE_EVENT_QUEUE_OVERFLOW` event
   once the queue drains (mpv's `choked` flag in `send_event`, `client.c:720-735`,
   and the recovery path in `mpv_wait_event`, `client.c:913-925`).
3. **Seek clock-freeze** — the clock is frozen at the seek target for the
   duration of a seek (mpv reports `last_seek_pts` while seeking), and the first
   post-seek frame unpauses + re-anchors it (`playback_pts = video_pts`,
   `playloop.c:1135`). Before this, the clock ran during the decode+flush window
   and `engine_position` reported a position ~0.25s past the target by the time
   `SEEK_DONE` fired. Also fixes position leaking across files: a fresh load
   resets the clock (`playback_pts = MP_NOPTS_VALUE` on file load,
   `playloop.c:266`).

   Plus: the state machine now accepts `play`/`pause`/`seek`/`load_file` while a
   seek is in flight (mpv's commands are always accepted; seeks coalesce into the
   last target). API version bumped `0.2 → 0.3` (purely additive).

**Verification:** `cargo test --workspace` 16 passed / 0 failed under **both**
feature sets; `cargo xtask check-header` green; new C test `props_test.c` (21
checks: pre-load sentinels, load→paused→position 0, position advances while
playing, target reported during seek, `SEEK_DONE` at target, seek/play accepted
while seeking, position reset on reload — all PASS); `eof_test.c` still PASS
(seek to 99s clamps to `duration=2.0`, `EndOfFile` fires, state `ENDED`,
position clamped).

**mpv reference:** `player/playloop.c` `get_playback_time` (`:555-569`) and
`playback_pts` reset (`:266`) / set (`:1135`); `player/client.c` `send_event`
(`:720-735`) + `mpv_wait_event` overflow recovery (`:913-925`); `player/command.c`
`cmd_seek`/`queue_seek` (async, coalescing).

---

## Step 2G — Master-plan leftovers that are VM-doable (2026-08)

> **Status: DONE (2G-1, 2G-2, 2G-3-re-scoped, 2G-4/5/6).** Product shape ratified
> (`04-decisions.md`): we are libmpv-only; the app-side surface (`input/`,
> scripting, config-frontend) is dropped from the matrix permanently.

The complete master-plan traceability matrix is `docs/09-master-plan-status.md`;
below are the concrete steps that can land headlessly. The remaining §8 open
decisions are already ratified (`04-decisions.md`).

1. **Property observe/subscribe (mpv `mpv_observe_property` analog).** Today
   consumers poll `engine_position`/`engine_duration`/`engine_state`. Add
   `engine_observe_property(ctx, property, id)` + `ENGINE_EVENT_PROPERTY_CHANGED`
   events (position tick, state, duration), driven by the existing clock/state
   and delivered over the event bus (which already handles overflow). Additive
   ABI, headless-testable. **mpv reference:** `libmpv/client.h`
   `mpv_observe_property`, `MPV_EVENT_PROPERTY_CHANGE`.

   **Design (mpv-faithful):**
   - mpv semantics: `mpv_observe_property(ctx, reply_userdata, name, format)` registers a
     per-client observer; the core *flushes* changed properties every playloop iteration
     (`mp_client_send_property_changes`, `playloop.c` `mp_wait_events`) and emits
     `MPV_EVENT_PROPERTY_CHANGE` carrying the observer's `reply_userdata` as the event id.
     `mpv_unobserve_property(ctx, reply_userdata)` removes one; id `0` removes all.
   - Our analog: a registry `HashMap<property_id, PropertyKind>` on the ctx. Properties
     available: `position` (double), `duration` (double), `state` (int). A change-detection
     pass runs on each tick (clock position advance, state transitions, load/seek) and pushes
     `EngineEvent::PropertyChanged { id, kind, value }` onto the existing bounded event bus.
     Registry stores the last value so an event is only emitted on actual change.
   - ABI additions (additive, `0.3 → 0.4`): `engine_observe_property(ctx, id, property_name)`,
     `engine_unobserve_property(ctx, id)`; `ENGINE_EVENT_PROPERTY_CHANGED` event variant with
     `property_id` + `property_kind` + `value` union fields appended to `engine_event_data_t`.
   - Verification: Rust unit tests (observe fires on change, no duplicate events, unobserve
     stops delivery, unknown property rejected); C test extends `props_test.c`.

   **Status: DONE** — `engine/core/src/property.rs` (registry + `value_for` + 7 unit tests),
   `engine/ffi/src/lib.rs` (`engine_observe_property`/`engine_unobserve_property`, ABI 0.4,
   `ENGINE_EVENT_PROPERTY_CHANGED` via a single packed `PropertyChangedData` union member —
   separate union members corrupt each other at offset 0), `engine/ffi/src/playback.rs`
   (per-tick pump in both render branches + transition flushes). `props_test.c` **32/32 PASS**.
   Along the way found + fixed a pre-existing **seek/pacing deadlock**: a pre-seek frame
   with PTS beyond the frozen seek target paced forever, stalling the `SeekFlush` (fixed via
   a shared `seek_in_flight` gate cleared by `handle_seek_flush`; regression test
   `session_seek_past_prefetch_does_not_deadlock`).
2. **Dead `core/thread_model.rs` (`ThreadSet`/`ShutdownToken`).** Unused —
   `playback.rs` spawns threads directly. Either migrate `playback.rs` onto it
   or remove it; one threading model only (decision recorded).
   **Status: DONE** — deleted `engine/core/src/thread_model.rs` and its `pub mod` (2026-08).
3. **Frame-pool plumbing tests (2C, partial).** The keyed-LRU pool logic can be
   unit-tested on the synthetic software path (handle-equality + bounded-alloc
   assertions) even though runtime texture reuse stays hardware-gated. **mpv
   reference:** `video/mp_image_pool.c` (`:122-187`).
   **Status: RE-SCOPED (N/A until 2C).** Step 2C is NOT STARTED /
   hardware-gated, so no pool code exists to test; writing a speculative LRU
   pool with no consumer would recreate the dead code 2G-2 removes. Pool
   tests land with 2C on real hardware (Step 3+).
4. **Format-coverage decode tests.** Software-decode matrix (h264, mpeg4, vp8/9,
   av1) asserting demux/decode/seek per codec — pure `engine-decode` work, no GPU.
   **Status: DONE (2026-08)** — `decode/tests/format_coverage.rs`, 3 tests / 6
   codecs, all PASS headless. Fixture containers: VP8/VP9 in `.webm`, h264/mpeg4/
   av1 in `.mp4` (MP4 rejects VP8/VP9); encoder probing filters audio-only
   encoders (`all_encoders()` includes 'A'-flagged codecs).
5. **Subtitle design doc (`docs/10-subtitle-design.md`).** libass lifecycle,
   render-thread ownership, BGRA overlay compositing, `engine_set_subtitles`
   ABI sketch. Decision already made (`04-decisions.md`).
   **Status: DONE (2026-08)** — doc written; implementation Phase 5.
6. **CI workflow.** A `.github/workflows` running the `cargo xtask ci-matrix`
   configs + `check-header`; note Nix store paths are environment-specific, so
   the runner must install the native deps (see `03-environment.md`).
   **Status: DONE (2026-08)** — `.github/workflows/ci.yml`: fmt; headless tests
   on ubuntu/macOS/windows; ffmpeg-gated decode + A/V-sync tests on ubuntu
   (apt `ffmpeg` + `libclang-dev`, deletes the VM-only `.cargo/config.toml`
   env pins and locates libclang dynamically); `check-header`; and a
   `matrix-plan` job that feeds `cargo xtask ci-matrix` JSON into the
   `feature-matrix` job via `fromJson` (best-effort: native-feature configs are
   runner-dependent).

---

## Step 3 — Runtime smoke test via software decode + software Vulkan (if the target machine has lavapipe)

**What:** run the decode→import→render→acquire→release round trip *logically* end to end using a `Software` decode frame and a software Vulkan implementation (lavapipe), no screen involved. This exercises the real code paths (queue, `pl_renderer`, frame pool) that compile but have never executed.

**Why it's next (and why it's conditional):** it is the only runtime validation ever feasible in this VM — but this VM has no lavapipe ICDs (verified), so it must run on a machine where `vulkaninfo` reports a software device. The "present a pixel on screen" goal is not achievable headless and should be reframed as this structural runtime test (per the guidance in the handoff docs).

**mpv reference:** same files as step 2 (`vo_gpu_next.c` map/draw path). For the software path, mpv's equivalent is running without an hwdec (`video/hwdec/`, or a `software` frame variant).

**Verification:** the example binary exits 0 and acquires/releases N frames; `vulkaninfo` on that machine shows `lavapipe`.

---

## Step 4 — Validate Phase 1/2 on real hardware (first opportunity)

**What:** on a machine with an Intel/AMD GPU (VAAPI) and a display server, run `ffi/examples/phase1_import.rs` to a bare window: decode → VAAPI surface → DMA-BUF → VkImage → libplacebo render → swapchain present. This completes the Phase 1 vertical slice and proves the Phase 2 C-ABI frame handoff to a compositor.

**Why it's next:** it is the plan's explicit Phase 1 milestone, and it is the first point at which the colour work (step 6 of `02-current-state.md`) and interop code get validated against real pixels. Do not attempt this in the current headless VM.

**Verification:** visible correct image in the window; `vainfo`/`vulkaninfo` both functional; zero-copy confirmed via profiling if desired.

---

## Step 5 — Phase 3: macOS/Metal

Repeat Phase 1+2 with `gpu-metal/` + `interop/macos_videotoolbox_metal.rs` (currently a skeleton). Cleanest interop story (IOSurface) and validates that the C ABI shape is genuinely platform-agnostic. Requires a macOS machine.

---

## Step 6 — Phase 4: Windows/D3D

`gpu-d3d/` + `windows_d3d11va_d3d.rs` (native) and `windows_d3d11va_vulkan.rs`. Messiest of the three, done last on purpose per the master plan.

---

## Step 7 — Phases 5–6: Hardening and API stabilization

Audio pipeline (WASAPI/CoreAudio/PipeWire-PulseAudio decision tree), subtitle rendering (libass via FFI), NVDEC fast path, HDR pass-through correctness, seeking edge cases, format coverage — then freeze `ENGINE_API_VERSION` 1.0.

---

## Do NOT do in this VM

- Attempt on-screen presentation or VAAPI hardware decode (impossible here; dead end that burns quota).
- Re-install or re-verify native libraries (`03-environment.md`).
- Re-derive colour struct-filling logic from libplacebo headers alone — always diff against mpv first.

---

> **ARCHIVED (2026-08).** Superseded. See `../README.md` for the current doc map. Kept verbatim for provenance/session history.
