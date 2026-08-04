# Session Summary — 2026-08: End-to-end seek over the C ABI (Phase-1 vertical slice)

This document records what this session actually did, why, and what state it left the codebase in. Companion docs: `02-current-state.md` (status), `04-decisions.md` (decisions log), `05-next-steps.md` (what's next).

## Goal

Finish Step 2 of `05-next-steps.md`: wire `engine_acquire_frame`/`engine_release_frame` to a real decode → render → output queue, and make `engine_seek` work end-to-end over the C ABI — verified by a C smoke test in this headless VM (software decode only).

## Work done

### 1. Confirmed the engine was already close; the blocker was the C harness

Debug markers added to the engine showed the whole pipeline working at the engine level (seek → flush marker → render clears stale frames → `SeekComplete` with the right PTS). The smoke test hung because the harness drain loop was inverted: `while (engine_wait_event(...) == 0)` runs its body only when *no* event is available, so `seek_done` was never set and the loop spun forever. Fixed to `== 1`.

### 2. Engine-side seek fixes (do not revert)

- **`demux.rs` — mpv-faithful seek.** `avformat_seek_file` now always passes `AVSEEK_FLAG_BACKWARD` (mirrors `demux_lavf.c:1827-1828`), with a retry-without-flag on failure (`demux_lavf.c:1877-1883`). Previously it passed `0` (forward/any), which could seek past the target keyframe. Verified with a probe: `seek(500_000)` snaps to pts=0.480, matching mpv keyframe-snap semantics.
- **`playback.rs — blocking `SeekFlush` send.** `do_seek` now uses blocking `self.frame_tx.send(FrameMsg::SeekFlush)` instead of `try_send`, so the marker is never dropped on a full channel (guaranteed FIFO before post-seek frames; mirrors mpv `mp_filter_reset`).
- **`playback.rs — render-side flush handler.** New `handle_seek_flush`: drains `frame_rx`, calls `output.clear_and_drop()`, sets `awaiting_seek = true` — all drops on the render thread (mirrors mpv `reset_playback_state`/`reset_video_state`).
- **`playback.rs — paused/EOF gates.** Paused-gate `select!` now processes `SeekFlush` by arming `awaiting_seek` while paused (scrubbing is legal while paused); the EOF gate resumes decoding after a successful seek.

### 3. C smoke-test fixes

- Fixed the inverted `engine_wait_event` drain loops in both the FILE_LOADED and seek phases.
- Relaxed the post-seek frame PTS check. With evict-oldest + un-paced decode, the freshest frames by pop time are near EOF, not the seek target. Because the flush clears the output queue, **any** frame popped after `seek_done` is a genuine post-seek frame; the test asserts only a lower bound (`pts >= 0.4`), documented in the test source.

### 4. Test + cleanup

- New Rust unit test `session_seek_clears_output_and_emits_complete` (plus `TestSource` seek tracking): pre-seek frames land on the queue, the seek clears them, exactly one `SeekComplete` fires with the requested position, the queue afterwards holds only post-seek frames, the source sees exactly one seek, and pre-seek frames are recycled on the render thread.
- Found a real wart: `PlaybackSession::shutdown()` joins both threads, but the decode thread can be blocked in `next_frame` and never sees the shutdown command until the source returns. The initial test worked around it by dropping the source channel (→ EOF) before shutdown.
- Removed all `DBG` markers; deleted the temporary `decode/examples/seek_probe.rs`; updated module docs.

### 5. Interruptible shutdown (planner-driven, do not revert)

The reviewer of the v2 workspace archive flagged the shutdown wart as the one real robustness concern and recommended the mpv-faithful fix. Implemented:

- `Demuxer` now takes a shared `Arc<AtomicBool>` interrupt flag and installs an `AVIOInterruptCB` on `fmt_ctx` (opaque pointer = `Arc::as_ptr` to the flag), so blocking FFmpeg I/O (`av_read_frame`, `avformat_seek_file`) aborts when the flag is set.
- `PlaybackSession::shutdown()` stores `true` into the flag **first**, before any ctrl/shutdown signal, so a decode thread stuck in demux I/O wakes immediately.
- FFmpeg's abort surfaces as `AVERROR_EXIT`; `read_packet`/`seek` map it to a new `DecodeError::Interrupted`, and the decode loop returns cleanly on it (no `EngineEvent::Error`, no wait-for-shutdown) — mpv treats `AVERROR_EXIT` as a stop, not an error.
- The flag is kept alive past `avformat_close_input`: the demuxer's `Drop` closes `fmt_ctx` before the `Arc` field drops.
- Regression test `session_shutdown_interrupts_blocked_source`: a source that blocks in `recv_timeout(10ms)` until the flag is set and then returns `DecodeError::Interrupted`; asserts `shutdown()` returns in < 5s. Teardown via `engine_destroy` → `session.shutdown()` is thereby guaranteed non-blocking for real sources too.

### 6. Clock pacing, seek hardening, EOF deferral, audio design (Steps 2B/2D/2E, all mpv-referenced)

The user directed that every change take `attached_assets/mpv/` as the authoritative reference.

- **2B — Clock pacing (render thread = VO).** `core::MediaClock` (already on `EngineCtx`, driven by `engine_play/pause/seek`) is now wired into the render thread: `pace_frame` sleeps (≤10 ms slices) until the clock reaches each frame's PTS before presenting, so decode can race ahead but the output queue never holds frames whose time has not come. Mirrors mpv's VO thread (`vo.c` `vo_queue_frame` sets `wakeup_pts = frame->pts + duration` at `:877-890`; `wait_until` sleeps at `:905-916`). The first frame of a segment (spawn or post-seek) re-anchors the clock to its own PTS (`anchor_pending`), so a seek resumes immediately at the keyframe — verified: smoke test now prints `pts=0.000/0.040/0.080` and a post-seek frame at `pts=0.480`.
- **2D — Seek hardening.** New `clamp_seek_us` clamps absolute seeks to `[0, duration]` when the duration is known (`get_playback_time`, `playloop.c:555-569`; `cmd_seek` `v = MPMAX(0, len + v)` at `command.c:5960`). New `handle_seek_command` coalesces rapid seeks by draining the ctrl channel and keeping only the last target (mpv `queue_seek` overwrites `mpctx->seek`, `playloop.c:454`), so a trailing seek always wins and the source sees exactly one seek.
- **2D — EOF deferral to the render thread.** EOF is no longer emitted by the decode thread. The decode thread pushes a FIFO `EndOfStream` marker behind the final decoded frame (`send_eof_marker`, a blocking send that also unblocks provably on shutdown because the render thread drains its channel on exit). The render thread, only after every frame has been paced/presented, enters `Ended`, emits `EndOfFile`, and pauses the clock (mpv `STATUS_DRAINING` → `STATUS_EOF`, `video.c:1092-1121`; last-frame duration counted out at `:1098-1100`). `Ended` keeps `can_seek`/`can_play` true, and the decode thread parks in `wait_for_seek_or_shutdown`, so a post-EOF seek resumes decoding.
- **2E — Audio backend design (design only).** New `docs/08-audio-design.md`: a single `AudioBackend` trait modeled on mpv's `struct ao_driver` (`audio/out/internal.h:130-199`), push/pull split, PTS-tagged frames, delay-exposing state for A/V sync, per-platform native backends (WASAPI / CoreAudio AUHAL / PipeWire-PulseAudio) + null fallback, and sketched ABI additions. Implementation is Phase 5 / hardware-gated.
- **2C — frame pool re-scoped to hardware-gated.** Texture reuse is only observable through the runnable libplacebo path (the C shim), which this VM cannot run; `docs/05-next-steps.md` Step 2C re-labeled accordingly.
- **Pre-existing doc-test fix:** `decode/src/lib.rs` Quick Start called `VideoDecoder::open` with 3 args; the interrupt-fix commit added a 4th (`interrupt`). Updated the doc example.

### 7. Property/state queries + event-queue overflow + seek clock-freeze (Step 2F, all mpv-referenced)

Full detail in `02-current-state.md` §11, `04-decisions.md`, `05-next-steps.md` Step 2F.

- **2F — Pollable properties over the C ABI.** `engine_position` (clamped to `[0, duration]`, -1 when no file; mpv `time-pos`/`get_playback_time`, `playloop.c:555-569`), `engine_duration` (-1 when unknown), `engine_state` (+`ENGINE_STATE_*` constants). ABI 0.2 → 0.3 (additive), `engine.h` regenerated.
- **2F — Seek clock-freeze (bug fix).** The clock ran during the decode+flush window, so `engine_position` overshot the seek target (~0.25s; observed `0.760` for a seek to `0.5`). `engine_seek` now freezes the clock at the target (mpv reports `last_seek_pts` while seeking, `playloop.c:550-552`); the first post-seek frame unpauses and re-anchors it (`playback_pts = video_pts`, `playloop.c:1135`). Verified: `pos_after_seek=0.500`.
- **2F — Clock reset on file load.** `MediaClock::reset()` — a freshly loaded file reports position 0, not the previous file's position (mpv resets `playback_pts = MP_NOPTS_VALUE` on file load, `playloop.c:266`).
- **2F — Event-queue overflow.** A full event bus surfaces one `ENGINE_EVENT_QUEUE_OVERFLOW` once drained instead of silently dropping (mpv `choked` → `MPV_EVENT_QUEUE_OVERFLOW`, `client.c:720-735`/`:913-925`).
- **2F — Commands accepted while `Seeking`.** `can_play`/`can_pause`/`can_seek`/`can_load` all include `Seeking`; consecutive seeks coalesce to the last target.

## Final verification (all green)

| Check | Result |
|---|---|
| C smoke test (`/tmp/opencode/smoke_test`, 2s 25fps mpeg4) | `PASS` — now-paced `pts=0.000/0.040/0.080`, `seek_done pos=0.500`, post-seek frame `pts=0.480` |
| C EOF/seek-clamp test (`/tmp/opencode/eof_test`, new) | `PASS` — seek to 99.0s on a 2.0s file clamps to `pos=2.000`; `end_of_file duration=2.000` fires after the last frame |
| C props/state test (`/tmp/opencode/props_test`, new) | `PASS` — 21 checks: pre-load sentinels, position advance, target reported during seek, `pos_after_seek=0.500`, seek/play-while-seeking, position reset on reload |
| `cargo test --workspace --features linux-vaapi-vulkan` | 16 passed, 0 failed (7 core: 3 event-queue + 4 state; 8 ffi playback; 1 doctest) |
| `cargo test --workspace` (default) | 16 passed, 0 failed |
| `cargo check --workspace --all-targets --features linux-vaapi-vulkan` | 0 errors |
| `cargo check --workspace --all-targets` (default) | 0 errors |
| `cargo xtask check-header` | green — `engine.h` regenerated (`ENGINE_STATE_*`, `ENGINE_EVENT_QUEUE_OVERFLOW`, `engine_position`/`engine_duration`/`engine_state`) |

## Environment notes

- No GPU (`/dev/dri/renderD128` missing) → software decode + swiftshader-compatible output is the only runtime path; binaries run with the nix glibc 2.40 / gcc 15.2.0 `LD_LIBRARY_PATH` plus `target/debug`.
- Use `timeout … stdbuf -oL …` when the test may be killed, so block-buffered stdout doesn't hide progress.
- The smoke-test harness lives in `/tmp/opencode/` and was regenerated this session (the VM's `/tmp` was wiped mid-project). Recreate `smoke.mp4` with `ffmpeg -f lavfi -i "testsrc2=size=64x48:rate=25:duration=2" -c:v mpeg4 -g 12 -sc_threshold 0`.

## Known limitations (next slices)

- **Frame-pool reuse not yet implemented** (Step 2C) — hardware-gated: needs the runnable libplacebo path (`RenderOutput::create_output_tex` + C shim) to observe reuse; the recycle channel plumbing is in place.
- Runtime validation is compile/link + software-decode only in this VM; real hardware validation (VAAPI, on-screen, audio backends) remains future work.
- **The full master-plan gap list** (what is left out, VM-doable vs hardware-gated, in dependency order) is `docs/09-master-plan-status.md`; the VM-doable leftovers are scheduled as Step 2G (`docs/05-next-steps.md`).

## Follow-up session (docs): master-plan gap analysis — DONE (2026-08)

No code changed. Analysis + doc updates only:
- **`docs/09-master-plan-status.md` (new)** — traceability matrix of every `01-master-plan.md` deliverable (DONE / COMPILE / DESIGNED / PARTIAL / NOT STARTED) with file pointers, plus the consolidated "what is left out" plan.
- **`04-decisions.md`** — ratified the last three §8 open decisions (subtitle rendering = libass via FFI; `engine_wait_event` = blocking-wait + poll over a bounded channel; error convention = return codes + `engine_last_error`); noted dead `core/thread_model.rs`.
- **`02-current-state.md` §12 / `05-next-steps.md` Step 2G** — six VM-doable leftovers (property observe, dead-code cleanup, frame-pool plumbing tests, format-coverage tests, subtitle design doc, CI workflow) + the hardware-gated order.
- **`01-master-plan.md` / `replit.md`** — status pointers to the new matrix.

## Follow-up session (docs + Step 2G-1): product shape + property observe — DONE (2026-08)

User asked for a full "what is actually built" review and then a product-shape decision:

- **mpv/libmpv separation established (analysis).** Full-source survey of `attached_assets/mpv/` confirmed: `mpv` and `libmpv` share one identical core; the split is only the surrounding layer (frontend vs public C API). `engine/` maps to the core + libmpv API layer.
- **Product decision recorded (`04-decisions.md`):** we are **libmpv-only** — `engine.h` is the client API; mpv-like frontends/UI (terminal, keybindings, config files, scripting, IPC) are permanently out of scope and are products *others* build on top of the library. Docs updated: `02-current-state.md` §13, `replit.md` Product section.
- **v3 archive:** `media-engine-workspacev3.zip` generated from `aa79b1a` via `git archive`.
- **Step 2G-1 (property observe) DONE.** `engine/core/src/property.rs` (`PropertyKind`/`PropertyRegistry`/`value_for`, 7 unit tests) shared by getters and observers so polled/observed values never disagree; `ffi` gains `engine_observe_property`/`engine_unobserve_property`, ABI 0.3 → 0.4, `ENGINE_EVENT_PROPERTY_CHANGED`. **Union bug found + fixed:** separate `property_id`/`property_kind`/`property_value` union members corrupt each other (they share offset 0) — the payload is one packed `PropertyChangedData` struct. Flushes wired into load/play/pause/seek and the render thread's per-tick pump (both branches).
- **Seek/pacing deadlock found + fixed (during 2G-1 C verification).** `props_test`'s `saw seek_done` check failed deterministically when a seek was issued ≥ ~250 ms into playback: `engine_seek` freezes the clock at the target, but the decode thread races up to `CAP` frames ahead, so a pre-seek frame can carry a PTS beyond the target and `pace_frame` paced it against the frozen clock **forever** — the render thread never reached the blocking `SeekFlush` send, so the seek never completed. Fix: shared `seek_in_flight` gate (`engine_seek` arms, `pace_frame` skip-paces while armed, `handle_seek_flush` clears, `do_seek` error path releases). Regression test `session_seek_past_prefetch_does_not_deadlock` (pre-fix build hangs); C repros `seek_min_late`/`seek_min2` now emit `SEEK_DONE pos=0.500`.
- **Steps 2G-2 / 2G-3 DONE / RE-SCOPED.** `core/thread_model.rs` deleted (dead, superseded by `playback.rs`). Frame-pool plumbing tests re-scoped: no pool code exists (Step 2C is NOT STARTED / hardware-gated), so there is nothing to test without creating new dead code.
- **Final verification:** `cargo test --workspace --no-default-features` → 14 core + 10 ffi green; `cargo check --workspace --all-targets` clean under both feature sets; `cargo xtask check-header` green; **`props_test.c` 32/32 PASS** (incl. `saw seek_done` and the `unobserve` check, the latter fixed in the harness: mpv does not withdraw events queued before unobserve, so the test drains in-flight events first), `eof_test.c` 11/11 PASS.
- **v4 archive:** `media-engine-workspacev4.zip` generated from the new commit via `git archive`.

---

> **ARCHIVED (2026-08).** Superseded. See `../README.md` for the current doc map. Kept verbatim for provenance/session history.
