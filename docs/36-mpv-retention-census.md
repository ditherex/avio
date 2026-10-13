# mpv surface-retention census (D3D11VA native path, `gpu-next`)

Reference: `/home/runner/workspace/mpv` @ `c3ac7f3`. Avio main @ `8e1be09`.
Scope: worst-case count of live references pinning fixed-pool decoder
surfaces (`IMGFMT_D3D11`, native `d3d11va`, VO `gpu-next`, default options,
single video track, forward playback, display-synced, no interpolation).
Every number cites a `file:line` in the mpv tree. Unverifiable bounds are
marked as findings, never zero.

## 0. Pool-sizing formula (the top-level accounting)

`video/decode/vd_lavc.c:956-975` (`hwdec_get_extra_frames`):

```c
#define HWDEC_EXTRA_FRAMES 6            // vd_lavc.c:73
#define HWDEC_EXTRA_INFLIGHT_FRAMES 3   // vd_lavc.c:76
...
int extra = HWDEC_EXTRA_FRAMES;                                     // :966
if (!ctx->hwdec.copying && ctx->vo)                                 // :970
    extra = MPMAX(extra, vo_get_num_frame_refs(ctx->vo)             // :971
                        + HWDEC_EXTRA_INFLIGHT_FRAMES);
```

Pool allocation, `vd_lavc.c:1003-1004`:

```c
if (new_fctx->initial_pool_size)
    new_fctx->initial_pool_size += hwdec_get_extra_frames(ctx) - 1;
```

with the comment at `:1001-1002`: "1 surface is already included by
libavcodec. The field is 0 if the hwaccel supports dynamic surface
allocation." `ctx->vo` is wired from the filter graph's stream info at
`vd_lavc.c:1528-1532` (`info->dr_vo`); if `ctx->vo` is NULL (decoder up
before VO exists) the formula silently falls back to 6 (`:970` guard).

`vo_get_num_frame_refs` reads the VO-declared `frame_refs`
(`video/out/vo.c:1355-1361`), set by gpu-next at
`video/out/vo_gpu_next.c:2890`:

```c
vo_set_queue_params(vo, 0, req_frames, 2 * req_frames - 1);
```

with `req_frames = 2` when there is no frame mixer (`:2885-2889`), i.e.
**vo_refs = 3** by default. Clamp bounds at `video/out/vo.c:1341-1342`
(`req` to `[1, VO_MAX_REQ_FRAMES]`, `frame_refs` to `[req, 2*VO_MAX]`),
defaults `req_frames=1, frame_refs=2` ("current_frame + frame_queued",
`vo.c:296-297`). `VO_MAX_REQ_FRAMES 10` is `video/out/vo.h:215`.

So for the reference configuration:

> extra = MAX(6, 3 + 3) = **6**; pool = FFmpeg_baseline + 6 − 1.
> Observed pool 22 ⇒ FFmpeg baseline 17 for that file class (arithmetic,
> not a measured FFmpeg constant — see §7).

The header comment at `vd_lavc.c:953-955` states the accounting intent:
"Number of extra surfaces to allocate on top of what libavcodec computed
for the codec itself, i.e. how many frames the rest of the player may
hold on to at any given time."

## 1. Per-stage census

| # | Stage | Max surfaces held (worst case) | Evidence line | Notes |
|---|-------|-------------------------------|---------------|-------|
| 1a | libavcodec internals (DPB, thread refs) | **FFmpeg-computed, unbounded from this tree** | `vd_lavc.c:986-1004` (`avcodec_get_hw_frames_parameters` → `initial_pool_size`; mpv only adds) | Absence finding: no line in mpv bounds the codec-internal demand. It is the `B` in pool = B+5. |
| 1b | `delay_queue` (native hwdec) | **0** | `vd_lavc.c:803-804`: `if (ctx->hwdec.copying) ctx->max_delay_queue = HWDEC_DELAY_QUEUE_COUNT;` (=2, `:68`); native d3d11va is non-copying (copying = `-copy` variants only, `:404-440`), so `max=0` and `receive_frame` pops immediately (`:1377-1384`) | Copying (`-copy`) path holds up to 3 (2 queued + 1 emitted) — N/A to native. Struct fields `:233-235`. |
| 1c | `sent_packets` / `requeue_packets` | **0 surfaces** (compressed packets only) | Freed to pool after probing, `vd_lavc.c:~1412-1418` (`demux_packet_pool_push` loop, `hw_probing=false`) | Packets never pin pool surfaces. |
| 2 | Decoder-wrapper async queue (`vd-queue`) | **0 by default** (feature exists, off) | Gate `filters/f_decoder_wrapper.c:1408` (`if (p->queue_opts && p->queue_opts->use_queue)`); `enable` defaults false (`:66`); caps if enabled: 50 frames / 512 MiB / 2 s (`:73-81`); queue config `:1178-1185` | **Decoding is synchronous pull by default**: no decode thread, no decoded-frame buffer. `f_decoder_wrapper.c:1458` wires `out_pin` straight to the decoder pin when no queue. |
| 3 | Filter pins in flight | **≤1 transient** | `filters/filter.h:178`: "mp_pins buffer at most 1 frame" (+ design goal "reduce the amount of data buffered", `:170-183`) | Pull-driven: a filter only reads input when output is needed. No accumulation. |
| 4 | `f_hwtransfer` (upload/download) | **0 (not inserted on native path); pass-through where present** | `hwupload_process` reads one frame, writes one (`filters/f_hwtransfer.c:186-272`, write at `:266`); `hwdownload_process` (`:630-657`) same shape | Native D3D11VA→gpu-next negotiates the hw format directly, so no transfer filter. No holding either way. |
| 5 | Enhancement-layer pairing | **0 single-track** (+8 surfaces of pool headroom only with a sibling stream) | Hint set `player/video.c:197` (`MP_ENHANCEMENT_PAIR_QUEUE_MAX`); `#define MP_ENHANCEMENT_PAIR_QUEUE_MAX 8` (`filters/f_enhancement_pair.h:25`); queue cap `QUEUE_MAX` (`f_enhancement_pair.c:32,63,168`); delivered via `VDCTRL_SET_EXTRA_HW_FRAMES` (`f_decoder_wrapper.c:512`, `vd_lavc.c:1431`, added at `:960-963`) | Normal file: `extra_hw_frames_hint = 0`. DV dual-layer: +8 on top via `hint`. |
| 6 | Playloop `next_frames[]` | **≤2** (array cap 11) | Array `MPContext.next_frames[VO_MAX_REQ_FRAMES + 1]` (`player/core.h:340`); `get_req_frames` = clamp(vo req=2, min 2, max 10) (`player/video.c:431-448`); `needs_new_frame`/`add_new_frame` (`:451-463`); drain/EOF path requires only 1 (`:434-435`) | Lookahead exists to compute frame durations (`calculate_frame_duration`, `:965+`). No decode is issued while full — backpressure, not buffering. |
| 7 | Playloop `saved_frame` (hrseek) | **≤1, seek-transient only** | Set `player/video.c:540`, consumed/freed `:543-566` | Zero in steady state. |
| 8 | Playloop `past_frames[]` | **0 surfaces** | `struct frame_info { pts, duration, approx_duration, num_vsyncs }` — no image pointer (`player/core.h:97-102`); cap `MAX_NUM_VO_PTS = 100` (`:64`) | Timestamps only. |
| 9 | VO core `current_frame` + `frame_queued` | **≤3 distinct surfaces** (declared; mechanism holds ≤2+≤2 transiently) | `current_frame` / `frame_queued` fields (`video/out/vo.c:166-171`); `vo_queue_frame` takes ownership (`:877-893`); render promotes queued→current (`:928-931`); per-draw `vo_frame_ref` (`:939`, refs images at `:1504-1514`, freed at `:1063-1065` unless `FRAMEOWNER`); `NORETAIN` teardown (`:1040-1043`) | gpu-next sets neither `NORETAIN` nor `FRAMEOWNER` (`vo_gpu_next.c:2996-2999`; caps `vo.h:195-205`), so `current_frame` persists across redraws. |
| 10 | VO pace wait | **1 (the rendering frame), counted inside §9** | `wait_until` sleeps to flip target (`video/out/vo.c:905-915`) while `rendering=true`; `vo_wait_frame` blocks while `frame_queued \|\| rendering` (`:894-900`); `vo_is_ready_for_frame` false while `frame_queued` set or current frame busy (`:841-842`) | **Who sleeps holding what**: VO thread sleeps holding the 1 rendering frame; playloop sleeps holding ≤2 `next_frames` (returns early at `player/video.c:1248` when VO not ready); the decoder holds nothing (it is only ever pulled). Decode can never run ahead of the VO. |
| 11 | gpu-next `pl_queue` entries | **≈2 in steady state (non-interpolated); hard bound not derivable from this tree** | Push per incoming frame with `.map/.unmap/.discard` (`vo_gpu_next.c:1424-1430`); state update + cull (`:1678`); render mix (`:1752`); entry teardown frees the image ref (`unmap_frame`, `:1113-1131`: `slot_release_owner` + `talloc_free(mpi)`) | libplacebo-internal culling (radius for non-interp ≈ 0/1). Partial absence finding: entry count `(push − cull)` is governed by libplacebo, but each entry is 1 `mp_image_new_ref` (`:1417`) and eviction provably releases it. Interpolation raises `req_frames` (up to 10, `:2885-2889`) and the mix window — more held, still inside `2*req−1` VO declaration. |
| 12 | gpu-next `hwdec_slot` (mapper) | **0 in the default 1-copy path; 1 in zero-copy** | Single slot per role, evict-on-new-owner (`vo_gpu_next.c:797-811`, "one frame per role acquired at a time"); acquire/release wraps each render (`slot_acquire` `:815-836`, `slot_release` `:838-845`, callbacks `hwdec_acquire/hwdec_release` `:847-853` set as `frame->acquire/release` at `:1025-1026`); d3d11va 1-copy `mapper_map` copies to `copy_tex` then `mp_image_unrefp(&mapper->src)` (`video/out/d3d11/hwdec_d3d11va.c:269`, "We no longer need the original texture after copying it."); common code allows mappers to drop `src` (`video/out/gpu/hwdec.h:87-95`); `ra_hwdec_mapper_map/unmap` ref handling (`video/out/gpu/hwdec.c:159-177`); `d3d11va-zero-copy` opt `:64-72`, 1-copy setup `:204-244` | The mapper is a view, not a retainer, in the default path. The surface's lifetime is set by the `pl_queue` entry (§11), not the mapping. |
| 13 | Legacy `dxva2dxgi` mapper queue | **≤16, but its own textures — 0 pool surfaces** | `surf_acquire` grows to max 16 (`video/out/d3d11/hwdec_dxva2dxgi.c:382-400`); `mapper_map` copies via `StretchRect` (`:417-437`); `mapper_unmap` rotates (`:439-447`) | Copy-based legacy path; pool surfaces touched only during the copy. Not the D3D11VA path. |
| 14 | Demux packet cache | **0 surfaces** | `demuxer-max-bytes` 150 MiB default (`demux/demux.c:107,141-142`); readahead secs (`:103`) | Compressed bytes, no surface pins. Listed to close the "queue depths feeding the decoder" question. |
| 15 | Draining / EOF / still / pause | **VO retains 1 (the displayed frame); decode stops** | EOF: `STATUS_DRAINING`, waits for VO EOF (`player/video.c:1089-1125`); pause: `write_video` returns before pulling (`:1062-1064`); still-image/sparse: `req=1` (`:439-447`), `is_sparse` (`:275,1153-1166`); reconfig waits for still-displaying (`:1199-1202`) | No transient pile-up on drain; the tail frame is the only pin. |
| 16 | Ref semantics at every handoff | **refs, never copies** | `mp_image_new_ref` ref-counts bufs/hwctx (`video/mp_image.c:360-380`); `vo_frame_ref` re-refs each image (`video/out/vo.c:1504-1514`); queue entry re-refs (`vo_gpu_next.c:1417`); mapper takes/releases `src` (`video/out/gpu/hwdec.c:168-177`) | Surface-freedom = last-ref-drop. Counting refs ≡ counting pins; no hidden copies except the 1-copy mapper's `copy_tex` (1 per mapper, VO-owned, not pool). |

## 2. Worst-case total (reference configuration)

Player-side held surfaces, steady state, native path:

- Decoder (`vd_lavc`): delay 0 (§1b) + packets 0 (§1c) + async queue 0 (§2) = **0**
- Filter chain: pin transient 1 (§3) + hwtransfer 0 (§4) + EL pair 0 (§5) = **≤1 transient**
- Playloop: `next_frames` 2 (§6) + saved 0 (§7) + past 0 (§8) = **2**
- VO: declared `frame_refs` **3** (§9: current + queued + queue-past), of which pace-wait holds 1 (§10, inside the 3)
- Mapper slot: **0** in default 1-copy path (§12)

mpv's own formula says exactly this: `vo_refs(3) + INFLIGHT(3) = 6`
(`vd_lavc.c:971`), where the 3 inflight cover §1b/§2-in-progress (1
decoding) + §3 (1 pin transient) + §6-lookahead margin (1). Worst-case
player-held total: **6 surfaces** over the FFmpeg baseline; pool =
baseline + 5 (`:1003-1004`).

Seek-transient maximum adds `saved_frame` 1 (§7): **7**. Still/pause/EOF
minimum: **1** (§15).

## 3. Ours-vs-mpv diff table

Avio numbers quoted from `docs/02-current-state.md:47` (no new claims):
channel(8) + pace-held(1) + output queue(3) + embedder(2) = **14**
player-held; pool 27→31 for the same codec baseline. mpv: **6**
player-held (`vo_refs 3 + INFLIGHT 3`); pool 22 for the same file class.

| Retention stage | mpv | Avio (per docs/02:47) | Delta (Avio−mpv) |
|---|---|---|---|
| Decoded frames queued between decoder and renderer | 0 — synchronous pull, `vd-queue` off by default (§2); backpressure via `vo_is_ready_for_frame` (§10) | channel **8** | **+8** |
| Post-present / client-held frame | 0 — no client hold exists; queue entry freed on pl_queue cull ~1 frame after present (§11, `unmap_frame`); mapper holds 0 (§12) | embedder **2** | **+2** |
| Renderer output staging (VO current + queued + mix past) | 3 declared (`2*req−1`, §9; pace-wait 1 inside it, §10) | output 3 + pace-held 1 = **4** | **+1** |
| In-flight headroom (decoding + pin transient + lookahead) | 3 (`HWDEC_EXTRA_INFLIGHT_FRAMES`, §0) | (no separately documented headroom; demand already 14) | — (see verdict 4) |
| **Player-held total** | **6** (7 seek-transient) | **14** | **+8** |
| Pool (same codec baseline B) | B+5 = **22** ⇒ B=17 | B+9+… = **31** | +9 |

## 4. Verdict: structural delta candidates, ranked by surface count

1. **Async decoded-frame channel (+8 — the dominant delta).** mpv has no
   buffer between decoder and VO in the default configuration: decode runs
   synchronously inside the playloop's pull (`f_decoder_wrapper.c:1408`,
   `:1458`; `player/video.c:513`, `:1248-1300`). Every queued decoded
   frame pins a pool surface for its whole queue lifetime, so an 8-deep
   channel is 8 surfaces mpv never holds. If any stage downstream stalls
   (pace wait, embedder hold), the channel fills and stays filled — this
   is also the mechanism by which exhaustion lands ~80 frames in rather
   than at fill time: pressure, not a leak.
2. **Embedder/client retention (+2).** mpv's handoff ends at the VO:
   after present, the next `pl_queue_update` culls the entry and
   `unmap_frame` (`vo_gpu_next.c:1113-1131`) drops the last VO-side ref.
   There is no API by which a client can extend a surface lifetime, and
   the default mapper path holds no ref at all
   (`hwdec_d3d11va.c:269`). Any frame parked in embedder hands past
   present is a pin class with no mpv counterpart.
3. **Output + pace staging (+1).** mpv's 3 covers current, queued, and
   one queue-past/mixing frame including the 1 pace-wait hold
   (`vo.c:905-915` inside `frame_refs=3`). 4 vs 3 is one surface — worth
   one line in the formula, not a redesign.
4. **Missing INFLIGHT-style headroom (unpriced risk, not a saving).**
   mpv budgets a flat +3 over VO-declared refs for decode-in-progress,
   pin transient, and lookahead/seek margin (`vd_lavc.c:76`). Avio's 14
   counts steady-state pins; the seek transient (`saved_frame` analogue)
   and decode-in-progress surface, if uncounted, would make 31 tight even
   after the §1–3 deltas are addressed. Recommend an explicit +2–3
   constant in the formula with this census as the citation.

## 5. What would still need a live run (could not be bounded here)

- **FFmpeg baseline B** (codec DPB + thread refs inside
  `initial_pool_size`): computed inside `avcodec_get_hw_frames_parameters`
  (FFmpeg tree, not mpv). mpv only adds. Confirm by logging
  `initial_pool_size` before/after `vd_lavc.c:1004` on the Windows box.
- **`pl_queue` steady-state entry count** for the exact file/options
  (interpolation off vs on): libplacebo-internal culling. Instrument
  `map_frame`/`unmap_frame` (`vo_gpu_next.c:979/1113`) push-vs-cull
  counts, or raise `req_frames` and watch pool demand.
- **Zero-copy vs 1-copy selection on the failing box**: `d3d11va-zero-copy`
  is off by default (`hwdec_d3d11va.c:70-72`), but verify which mapper
  actually binds — zero-copy adds 1 slot-held surface (§12).
- **Whether the 8-deep channel is ever full of *live* surfaces vs recycled
  promptly**: needs the pushed-minus-recycled telemetry already added per
  docs/02:47, correlated against pool-exhaustion frame number.
