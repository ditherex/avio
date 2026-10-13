# Ours-retention census — D3D11VA Tier-0 live-surface holders

Scope: every holder of a live D3D11VA decoder-pool surface in the Tier-0
(zero-copy native import) path, with capacities and drop conditions.
Read-only audit; no code changed. Worktree `agent/ours-census` @ `8e1be09`.

A "live surface" = one busy slot in the fixed D3D11VA pool, i.e. one
outstanding reference on the `AVBufferRef` chain behind a decoded frame.
Two Rust owners of the *same* frame (`av_frame` + its `av_frame_clone`,
or `HwFrame` guard + `D3dFrame.source_guard`) pin **one** slot, not two.
Each table row counts slots, and says so explicitly where co-refs exist.

mpv cross-checks (SECONDARY — cited only where our code claims an mpv
line; all verified against `../mpv` @ this worktree):
- `decoder.rs:64` "`HWDEC_EXTRA_FRAMES` (6)" — verified:
  `../mpv/video/decode/vd_lavc.c` `#define HWDEC_EXTRA_FRAMES 6`.
- `decoder.rs:132-135` "`initial_pool_size += extra - 1`, 0 means dynamic" —
  verified: `init_generic_hwaccel` does
  `if (new_fctx->initial_pool_size) new_fctx->initial_pool_size += hwdec_get_extra_frames(ctx) - 1;`.
- `decoder.rs:102-109` "raised to `vo_refs + 3` for native backends" —
  verified: `hwdec_get_extra_frames` returns
  `MPMAX(extra, vo_get_num_frame_refs(ctx->vo) + HWDEC_EXTRA_INFLIGHT_FRAMES)`
  with `#define HWDEC_EXTRA_INFLIGHT_FRAMES 3`.
- `decoder.rs:78-79` "`vo_get_num_frame_refs` default of 2" — verified:
  `../mpv/video/out/vo.c:297` `.frame_refs = 2, // current_frame + frame_queued`.
- `decoder.rs:336-337` refine gate (mpv `video/d3d.c:144-156`) — verified:
  `d3d11_refine_hwframes` sets `BindFlags |= D3D11_BIND_SHADER_RESOURCE`
  unless `sw_format == AV_PIX_FMT_YUV420P` (comment: "`420_OPAQUE` ...
  has no shader support").
- `playback.rs:117-119,1477-1479` EOF-after-last-frame (`STATUS_DRAINING` →
  `STATUS_EOF`, `player/video.c:1092-1121`) — verified: `video.c:1107`
  sets `STATUS_DRAINING`, `:1133` promotes to `STATUS_EOF` after drain.
  (Line range `:1092-1121` is approximate; the state names are exact.)

---

## 1. Holder table

| # | Holder | Capacity | Released-when | Evidence |
|---|--------|----------|---------------|----------|
| H1 | Decoder internal refs (DPB / reordering / threading) | `codec_initial − 1` **assumed** (FFmpeg-computed `initial_pool_size`; the pool formula treats the included 1 as the working slot) | When libavcodec unrefs internally; `avcodec_flush_buffers` on seek; `avcodec_free_context` on `VideoDecoder::drop` | `decoder.rs:445-453` pool sizing; `decoder.rs:1011-1024` drop frees ctx + `av_frame` |
| H2 | Reusable `av_frame` (decode-side scratch) | **1, transient** — empty between `decode_one_frame` calls | `av_frame_unref` inside `extract_frame` immediately after cloning (same slot continues under the clone) | `decoder.rs:1494-1501`: `let clone = unsafe { av_frame_clone(self.av_frame) }; … unsafe { av_frame_unref(self.av_frame) };` |
| H3 | `pending_packet` (decoder-input retry) | **1 packet; 0 surfaces** (compressed bytes, never a surface) | `take()`n at loop top; stashed on `EAGAIN`; consumed/dropped after successful `send_packet`; cleared on seek | `decoder.rs:1357-1360`, `1381-1383` (`self.pending_packet = Some(pkt);`), `1435` (`self.pending_packet = None;`) |
| H4 | Demux stage | **0 queued packets, 0 surfaces** — no queue exists in the Tier-0 path | Each `EncodedPacket` drops at the end of its loop iteration (non-video `continue` included) | `decoder.rs:1373-1375` skip; `demux.rs:1067-1080`: `impl Drop for EncodedPacket { … av_packet_free(&mut p); … }`. `decode/src/packet_queue.rs` exists but has **zero importers** repo-wide (grep: only `pub mod` + `AGENTS.md`) — dead code, not a holder |
| H5 | `AvFrameGuard` per emitted frame (1 guard = 1 slot) | **1 per in-flight `HwFrame`** (see H6–H10 for where they park) | `decoder.rs:227-237`: `impl Drop for AvFrameGuard { fn drop(&mut self) { unsafe { av_frame_unref(self.frame); av_frame_free(&mut self.frame); } } }` — "returning the surface to the pool" (`hw_frame.rs:276-278`) | Created exactly once per emission, `decoder.rs:1514`: `Ok(hw.with_drop_guard(Arc::new(AvFrameGuard { frame: clone })))` |
| H6 | decode→render channel (`frame_tx`/`frame_rx`) | **8 `HwFrame`s** | Render-thread `recv`; seek-flush drain drop; shutdown drain drop; decode-side ctrl-preempt drop | `playback.rs:85` `FRAME_CHANNEL_DEPTH = 8`; `2058` `bounded(FRAME_CHANNEL_DEPTH)`. Drops: `1460-1473` ("the decoded frame is then simply dropped"), `1949-1954` seek drain, `1773` shutdown drain |
| H7 | Pace-held frame (render thread) | **Exactly 1 `HwFrame`** | After `pace_frame` returns, `render_frame(frame)` consumes it | `playback.rs:1810-1812`: `self.pace_frame(frame.pts_us); match self.renderer.render_frame(frame) {`. The owned `frame` sits on the `on_frame_msg` stack across the whole sleep loop (`1888-1928`) |
| H8 | Output queue (`OutputQueue`) | **3 `OutputFrame`s**, each pinning 1 slot via `d3d_frame.source_guard` | `pop()` (ownership to caller); evict-oldest on `push` when full; `clear_and_drop` (seek flush, shutdown) | `playback.rs:88` `OUTPUT_QUEUE_DEPTH = 3`; `2091` constructor. Evict `195-205`: `if q.len() >= self.capacity { if let Some(evicted) = q.pop_front() { if let Some(drop_fn) = evicted.recycle_drop { drop_fn(); } } }` — for D3D11VA `recycle_drop` is `None` (`879-892`, line `890`: `recycle_drop: None,` with comment "the `d3d_frame` field drops (COM release, thread-safe) with the `OutputFrame`"), so the `evicted` binding's scope-end drop releases guard + `AddRef`. `clear_and_drop` `220-227`: `while let Some(frame) = q.pop_front() { if let Some(drop_fn) = frame.recycle_drop { drop_fn(); } }` — same scope-end drop for the `None` case |
| H9 | Embedder-held `EngineFrame`s | **2 budgeted** (`D3D11_MAX_EMBEDDER_HELD`) | `engine_release_frame` → `EngineFrame::drop` → recycle channel → render-thread `recycle()` | `decoder.rs:80`; `lib.rs:3771-3798` acquire wraps `Some(out)` in `RecycleHandle`; `lib.rs:1128-1137`: `impl Drop for EngineFrame { fn drop(&mut self) { if let Some(frame) = self.recycle.frame.take() { … let _ = self.recycle.tx.send(frame); } } }`; `playback.rs:1993-1999`: `fn recycle(&mut self, frame: OutputFrame) { if let Some(drop_fn) = frame.recycle_drop { drop_fn(); } … }` (D3D11VA: binding drop releases) |
| H10 | **Recycle channel (`recycle_tx`/`recycle_rx`) — UNBUDGETED** | **16 `OutputFrame`s** (bounded, but no pool-formula term) | Render-thread `recv` in `select!` (playing + paused branches) and shutdown drain | `playback.rs:2061`: `let (recycle_tx, recycle_rx) = bounded(16);`. Serviced at `1726-1730`, `1761-1765`, drained at `1774-1776`. `EngineFrame::drop` uses **blocking** `send` (`lib.rs:1134`) — a caller-thread block when 16 deep. See §3-U1 |
| H11 | `D3dFrame` (`owned_texture` AddRef + `source_guard`) | **1 slot per live `D3dFrame`** (guard), 0 extra for the `AddRef` ("`AddRef` pins the *texture*, not the *pool slot*" — `frame.rs:23-27`) | Wherever the owning `OutputFrame` drops (H8/H9 paths) | `frame.rs:183-199`: borrow-via-`from_raw_borrowed` then `clone()` = "the only reference ever released"; stored at `frame.rs:295` (`source_guard,`). `source_guard` is **store-only, proven by grep**: writes exist only in constructors (`frame.rs:107` `None`, `:295` store, `:496`/`:771` `None` for uploads); the only reader is the getter `frame.rs:118-120`, which has **zero callers** repo-wide (grep `\.source_guard\(`: no hits) |
| H12 | `DxgiSwapchain` + `VideoConverter` + `D3dDevice` caches | **0 surfaces** (COM plumbing only, no per-frame textures) | N/A (long-lived; never frame-retaining) | Swapchain `swapchain.rs:21-39`: fields are `swapchain + width + height` — "backbuffer_texture handles are never stored" (`:140-147`); `present_frame` (`:208-238`) takes `frame: &D3dFrame` (borrow), `GetBuffer(0)` local `drop(backbuffer)` before `present`. Converter `converter.rs:147-158`: fields are `video_dev/video_ctx/processor/proc_enum + geometry + frame_seq` — input/output views are per-`blt` locals dropping at scope end (`:509-520`, `ManuallyDrop` note). Ctx slots `lib.rs:222-243` hold device/swapchain/converter only |
| H13 | Tier-1 staging/upload transients | **0 pool slots** (own textures; source guard `None`) | Staging texture drops at download-fn end after row-copy; uploaded `D3dFrame` follows H11-without-guard | `frame.rs:496`, `:771`: `source_guard: None`; `frame.rs:342-348`: "In-flight upload textures are bounded by the same evict-oldest output queue … plus embedder-held frames". Source `HwFrame` guard drops at `render_d3d11va` end (`playback.rs:871-875` comment). Interop readback copies mapped rows to an owned `Vec` then `Unmap`s (`windows_d3d11va_d3d.rs:697-730`) |
| H14 | `EngineCtx` attach/replace | **0 surfaces** | `engine_d3d11_attach_window` replaces swapchain (`take()` drops old) and clears converter | `lib.rs:4095-4123`: `let previous = ctx.d3d11_swapchain.lock().take(); … *ctx.d3d11_converter.lock() = None;` |
| H15 | Reference player (`d3d11_player`) | **≤ 1 + transient** | Release runs on every path, including present-failure | `main.rs:235-257`: acquire → null-return → present → release → *then* rc check (`243-246`). Resize path (`327-361`) never touches a frame. Single `frame` local, sequential loop, no storage ⇒ max 1 simultaneously held |

Per-emission / flush behaviour (`decoder.rs:1319-1392`): **one `decode_one_frame`
call emits at most one frame** — `1331-1335` returns after the first
`receive_frame == 0`. The flush path (`1363-1370`: null-packet send once,
`flushing = true`) still returns one frame per call; the `1348-1352`
`continue` only spins *inside* one call. No drain-burst exists. Seek
(`1424-1438`) flushes codec buffers, resets `flushing`, drops
`pending_packet` — but does **not** touch a stranded `av_frame` (see §3-U3).

Audio pump + subtitles (video-only file retention):
- Audio: **zero surface retention** — `AudioDecoder` owns a separate PCM-only
  `av_frame` (`audio.rs:151,300`); `extract_frame` copies samples to an owned
  `AudioFrame` then unrefs (`audio.rs:373-376`, `:401-414`); the pump stages
  `PtsQueue<AudioFrame>` PCM only (`audio/src/pump.rs:51-56` fields,
  `:176` `self.queue.push(frame)`).
- Subtitles: **zero surface retention** — `decode/src/subtitle.rs` contains
  no `HwFrame`/`AvFrame`/surface/guard reference (grep: single unrelated hit
  at line 55); the path is CPU bitmaps only.

`expect`/`unwrap` stranding review (`playback.rs`, hot paths only):
`2227` `source.take().expect` (pre-spawn, no frame alive), `2267/2273`
thread-spawn expects (no frames), `1701` converter `expect("converter just
built")` (post-rebuild `Option`, borrows — no owned surface; a panic here is
caught by `ffi_guard`, `lib.rs:1544-1561`, and the caller still owns its
`EngineFrame`). `lib.rs:616/640` expects follow null/session guards (no
frames). **No expect/unwrap sits between surface acquisition and release.**

Present-fail chain: `engine_d3d11_present_frame` borrows
(`lib.rs:1658-1659`: `frame.recycle.frame.as_ref()`), returns `-1` with
`engine_last_error` set — ownership untouched, release still due; the player
releases before checking rc, so a present failure cannot strand a frame.

---

## 2. Worst-case total vs 31

Pool as built: `hw_frames_pool_size(codec_initial, 8, 3, 2)`
= `codec_initial + max(6, 8+1+3+2+1) − 1` = **codec_initial + 14**
(`decoder.rs:114-148`). For the observed 31-surface pool ⇒ `codec_initial ≈ 17`.

| Contributor | Slots | Status |
|---|---|---|
| Decoder internal refs (H1) | ≤ `codec_initial − 1` ≈ 16 (assumed, FFmpeg-computed) | budgeted |
| Channel (H6) | 8 | budgeted |
| Pace-held (H7) | 1 | budgeted |
| Output queue (H8) | 3 | budgeted |
| Embedder (H9) | 2 | budgeted |
| **Budgeted subtotal beyond codec working slot** | **14** | **pool − codec_initial = 14: exact fit, zero slack** |
| Reusable `av_frame` (H2) | 0 extra (co-ref of the emitted frame's own slot while cloning) | neutral |
| Recycle channel (H10) | **0–16, unbudgeted** | **hole** |
| Converter/swapchain/caches/player/audio/subtitle | 0 | clear |

The 8+1 maxima are simultaneously achievable (render pops 1 into pace while
decode refills the channel to 8), so there is no hidden overlap slack: the
model is exactly tight. Any single unbudgeted surface — one frame parked in
the recycle channel at the wrong moment — exceeds the pool.

---

## 3. UNACCOUNTED shortlist (ranked — no proven bound)

- **U1 — Recycle channel (H10), capacity 16, zero pool term. MOST SUSPICIOUS.**
  Every released surface waits here until the render thread's `select!`
  services `recycle_rx`. The render thread does **not** service it during
  `pace_frame` sleeps (`1888-1928`: pure sleep loop, no channel polling), so
  each paced frame parks its predecessor's released surface unbudgeted for
  the remainder of the sleep. With the model at zero slack, `14 budgeted + 1
  parked` is already over pool. `EngineFrame::drop`'s blocking `send`
  (`lib.rs:1134`) additionally means a 16-deep channel stalls the *caller*
  thread inside a destructor. Nothing in the pool formula names this channel.
- **U2 — Decoder-internal refs beyond `initial_pool_size`.** The formula
  trusts `avcodec_get_hw_frames_parameters` to bound libavcodec's own
  retention (`codec_initial − 1`). DPB ramp (refs accumulate over the first
  GOPs — consistent with "healthy for ~80 frames, then exhausts"), B-frame
  reordering depth, and internal threading queues are FFmpeg-internal and
  unverifiable headlessly here. If the true decoder need exceeds the computed
  value by even 1, the zero-slack model breaks with no holder to blame.
- **U3 — `extract_frame` early-`?` + seek strand (1 slot, needs a trigger).**
  `let handle = self.extract_surface_handle(frame, fmt)?;`
  (`decoder.rs:1451`) returns **before** the `av_frame_unref`
  (`:1500`) — a `SurfaceExtract` error (or `av_frame_clone` OOM at `:1494`)
  leaves the received frame referenced in the reusable `av_frame` until the
  next successful extract overwrites it, and `seek()` (`:1424-1438`) never
  unrefs it either. Session goes `Error` on decode failure so this cannot
  accumulate, but the 1 stranded slot persists until drop.
- **U4 — `engine_destroy` with unreleased `EngineFrame`s (contract
  violation).** Documented requirement (`lib.rs:1714-1716`: "must have been
  returned via `engine_release_frame` beforehand"); violators get
  best-effort `send`, disconnected-channel free on the caller thread (safe
  for D3D11 — COM release is thread-safe per `frame.rs:29-35 — but the
  `recycle_drop` closure of a non-D3D11 frame would run off-thread). Process
  teardown, not a steady-state leak. Lowest rank.

Reviewed-and-clear (not unaccounted): H2 transient co-ref (same slot), H3/H4
(packet holds no surface; no demux queue), H11 `AddRef` (pins texture, not
slot; guard store-only proven), H12/H13/H14 (no per-frame retention, quoted
fields), H15 player (≤1), audio/subtitle (zero), evict/clear drains (binding
drop verified), present-fail (borrow-only), expect/unwrap (none on hot path).

---

## 4. Verdict

- **Bounded-model total: decoder refs (≈16) + 14 pipeline = 30–31 against a
  31-surface pool — the model closes exactly, with zero slack.**
- **Single most suspicious holder: the recycle channel (H10/U1)** — the only
  live-surface holder with real capacity (16) and no pool-formula term,
  amplified by the pace-sleep service gap: a surface released while the
  render thread sleeps in `pace_frame` is unbudgeted retention at the exact
  moment the model is fullest.
- Runner-up hypothesis for the ~80-frame delay: U2, decoder DPB ramp — the
  pool only binds once libavcodec's internal retention reaches its maximum,
  which takes the first GOPs to accumulate; headless-verifiable only by
  logging `initial_pool_size` vs high-water internal refs on the Windows box.
- Suggested consolidation measurements (findings only, no fix prescribed):
  log `frame_rx.len() + output.len() + recycled-delta + recycle_rx.len()` at
  each pool failure (half the telemetry exists at `playback.rs:1821-1829`;
  `recycle_rx.len()` is the missing term), plus `initial_pool_size` at
  `setup_d3d11_frames` time.
