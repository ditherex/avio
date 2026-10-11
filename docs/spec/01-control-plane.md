# Spec 01 — Control plane (ABI, threads, events, properties)

## What it is

`engine.h` is the product: opaque `engine_ctx` / `engine_frame`, explicit
backend selection (`ENGINE_BACKEND_VULKAN/D3D11/D3D12/METAL`), transport
(`load_file/play/pause/seek`), pull-model frame handoff (`acquire` → native
handle → `release`), hybrid notify/pull events (wakeup callback signals,
`engine_wait_event` dequeues), property poll/observe/commands, playlist queue
with EOF auto-advance, NODE FFI, async replies, hooks, log tap, custom
read-only protocols. Error convention everywhere: negative return codes +
`engine_last_error` (no out-params).

## Threading model (one orchestrator — `ffi/src/playback.rs` owns all threads)

- Decode thread owns FFmpeg demux/decode. Render thread owns **every** GPU
  object with teardown on the owning thread. GPU-touching threads are exactly
  two (render + FFmpeg decode) sharing one device under its own lock on D3D11
  (`docs/19` §1a) — the "one model" rule governs orchestration ownership, and
  any third GPU-touching thread is a design violation, not an addition.
- Bounded channels between decode and render; output queue evicts oldest
  (freshest wins) — evicted/flushed frames must release hardware references
  (fixed-pool starvation class; seek-storm pool test rides with the D3D11
  branch); `SeekFlush` is a blocking send (marker must stay FIFO-ahead).
- Clock: `MediaClock` paced on the render thread (`pace_frame`), frozen at
  seek target during seeks, re-anchored by the first post-seek frame; audio-
  master delay→clock correction at 40 ms tolerance (`core/src/sync.rs`) —
  labelled video-only until sound plays on real hardware.
- Callbacks signal only: S7 wakeup fires on every push/wake, never calls back
  into the ABI (mpv restriction adopted verbatim). Playlist advance executes
  on the `wait_event` caller's thread (documented divergence from mpv's core
  thread — price of no-new-threads).

## What is proven

All of the above executes headless: 472 C asserts drive load→play→seek→
frames→EOF→playlist-advance through real threads with generated media. Rated:
control plane DONE, proof headless-only.

## Known debt (queued, not hidden — `TODO.md` NEXT 1)

- `ffi/` has **zero** `catch_unwind` while `lib.rs:13` documents panic-catching
  (since Rust 1.81 escape aborts the host — a bad input kills the consumer
  today; profiles keep default unwind so `catch_unwind` works once added);
  `engine_seek`/`engine_wait_event` need finite-and-range validation
  (`Duration::from_secs_f64` panics on NaN/negative/INF); zero-initialize the
  event union (cheap, no uninit bytes across the ABI);
  `handle_seek_flush` drain may swallow `EndOfStream`;
  `OutputFrame` Send comment false on the error path; event-union bytes
  uninitialized; `engine_create` ignores backend/device args (stale Phase-0
  TODO); several externs `.expect()` on null ctx. Order: panic contract first.
- Deliberate divergences from mpv (documented, not gaps): pull-texture vs
  render-into-FBO, no `report_swap`/display-resample (waits S11 evidence),
  `acquire` = "current frame, selection policy unspecified".

## Review ask

Pacing split (production-sleep vs pull-presentation), queue sizing, overflow
semantics, any soundness hole beyond the listed debt. Cite `file:line`.
