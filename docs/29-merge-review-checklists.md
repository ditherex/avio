# docs/29 — Merge-review checklists (mpv-oracle facts for open workstreams)

Review ammo for the coordinator. Each item states what to grep for in a
merge, the oracle cite, and the mistake it catches. Research date:
2026-10-12. Negative results sit at the end.

## Vulkan staging upload (Vulcan workstream)

mpv has no raw-Vulkan staging code. All CPU→Vulkan upload delegates to
libplacebo. Review the call sequence into libplacebo, never barrier code.

1. Per-plane dims from `mp_image_plane_w/h`, not frame w/h
   (`vo_gpu_next.c:943-944`, `gpu/video.c:1022-1023`). Catches chroma
   uploaded at luma size.
2. Negative-stride flip before upload (`video.c:3917-3922`). Catches
   upside-down frames.
3. Upload struct `{tex, src, stride, invalidate=true}` per plane, one
   `tex_upload` call each (`video.c:3910-3940`). Catches stale tiles.
4. No-src path uses a host-visible upload buffer (`utils.c:150-181`,
   `ra_tex_upload_pbo`). Catches CPU pointers where staged buffers belong.
5. Vulkan translation is `pl_tex_transfer_params` → `pl_tex_upload`
   (`placebo/ra_pl.c:223-250`). `row_pitch` is stride in bytes. `rc`
   applies to 2D textures with sub-rects only.
6. Destination tex needs `sampleable` plus `host_writable`
   (`vo_gpu_next.c:331-337`, `ra_pl.c:185-198`).
7. Without a PBO pool, take the `ra_tex_upload_pbo` path. Never assume
   direct upload works (`RA_CAP_DIRECT_UPLOAD`, `gpu/ra.h:74`).

Top mistake: hand-rolled `vkCmdCopyBufferToImage` with manual barriers.
libplacebo owns staging, transitions, and barrier order. Hand barriers
fight its own transitions.

## NT-handle import (D3D11VA→Vulkan row)

mpv has no D3D11→Vulkan import. `context_win.c` builds surfaces only.
Review against the CUDA↔Vulkan Win32 branch plus libplacebo headers.

1. Handle type is `PL_HANDLE_WIN32` on desktop, `PL_HANDLE_FD` elsewhere
   (`hwdec_cuda_vk.c:30-35`). Catches fd-shape code on Windows.
2. Texture needs `.export_handle` plus `.sampleable`, per-plane w/h.
   Both tex-export and semaphore-export caps must hold (`:283-299`).
   Catches missing semaphore interop.
3. Win32 uses `OPAQUE_WIN32` descriptors. Memory ownership transfers.
   Semaphore handle stays caller-owned on Win32. Errors close with
   `CloseHandle`, not `close(fd)` (`:97-112`, `:159-174`, `:178-189`).
   Catches double-close and leaks.
4. Sync is timeline-semaphore (`value += 1`), layout GENERAL, queue
   family EXTERNAL (`:220-278`). Catches binary-semaphore imports.
5. Demand the agent cite the libplacebo header for `pl_handle` union
   field names, never guess them. Wrapping needs matching usage flags
   (`hwdec_vulkan.c:373-380`).

Top mistake: copying the fd branch (`dup()` at `:92`) onto Windows.
The Win32 branch never dups and passes the raw `HANDLE`.

## NVDEC import fast path

`hwdec_cuda_vk.c` (359 lines) is the whole checklist.

1. Gate on `cuImportExternalMemory` presence (driver 410.48+),
   else fail at probe verbosity (`:308-311`).
2. Match CUDA device to Vulkan display device by UUID, one shared
   display ctx (`:318-346`). Catches cross-GPU silent corruption.
3. Per-plane init: export-handle tex, format by bytes-per-component
   (`:114-125`), mapped array with `.offset` and `.numLevels = 1`
   (`:127-142`), timeline semaphore import (`:148-174`).
4. Per-frame map: push ctx, per plane `ext_wait`, `cuMemcpy2DAsync`
   DEVICE→ARRAY with `WidthInBytes = plane_w * pixel_size`
   (`hwdec_cuda.c:248-258`), `ext_signal`, unref src, pop ctx.
5. Teardown order: array, memory, semaphore, `pl_vulkan_sem_destroy`,
   close handle (`:192-218`).

Top mistake: `WidthInBytes` as `plane_w` without `* pixel_size`.

## PipeWire delay math

`ao_pipewire.c` has no delay callback. It is pull, so delay follows the
pull branch. Any `engine_audio_delay` must mirror this, never invent a
`get_state`.

1. Delay is `max(0, end_time_ns - now)` in seconds plus pending over
   samplerate (`audio/out/buffer.c:295-318`). Catches missing queue term
   and negative delay on underrun.
2. `end_time_ns` stamps now plus frames plus `time.delay`,
   `time.queued`, `time.buffered`, minus graph clock skew
   (`ao_pipewire.c:189-200`). Every term is a real latency source.
   The `queued/sstride` division fixes bytes to frames.
3. End-time stamps only when samples were actually read
   (`buffer.c:186-187`). Catches frozen or jumping delay.

Top mistake: reporting the callback quantum (`nframes/samplerate`)
instead of end-to-speaker latency.

## libass signatures (hand FFI must match byte-for-byte)

Sources: libass master `ass.h` + `ass_types.h`
(`LIBASS_VERSION 0x01705000`). mpv call sites in `sub/sd_ass.c`.

1. Lifecycle order: library init, extract-fonts, style overrides, new
   track, codec-private, renderer init, fonts, per-frame size, margins,
   shaper and overrides, pixel aspect, storage size, render frame,
   teardown track, renderer, library (`sd_ass.c:254-290,523-616,767-781`).
2. `ass_process_chunk` takes ms timecodes (`floor(pts*1000)`,
   `sd_ass.c:387-389`). Catches 1000x timing errors.
3. `ass_render_frame` takes ms `now` plus `int *detect_change`
   (1 positions, 2 content). Catches seconds units and `bool*`.
4. `ass_set_margins` order is top, bottom, left, right (`sd_ass.c:532`).
5. `ASS_Image` order: w, h, stride, bitmap, color (`uint32_t` RGBA),
   dst_x, dst_y, next, type (i32 enum). Bitmap is 1-byte alpha.
   Only `(stride*(h-1))+w` bytes exist.
6. Version gates: `ass_track_set_feature` needs 0x01600010;
   `ass_configure_prune` needs 0x01703010 (`sd_ass.c:605`,
   `osd_libass.c:133-136`).
7. After manual struct edits, call only `ass_track_set_feature` or
   `ass_flush_events`. After first render, append only with
   `ass_alloc_event/style`. String fields must stay libass-`free()`-able.

## Lavapipe CI

ICD filename varies by Mesa version (`lvp_icd.x86_64.json` older,
`lvp_icd.json` newer). Glob for `lvp|lavapipe`, never hardcode one
name. Minimal honest job: install Mesa Vulkan, gate ICD-present, run
no-panic contract checks, set validation layers with absence tolerated
as warning. Prove compile, link, and headless init only. Pixel
equality under lavapipe is fake-green visual proof.

## Negative results (save coordinator time)

- `video/out/vulkan/` holds context and swapchain code only. No upload
  and no external-memory import live there.
- Only one `OPAQUE_WIN32` hit outside noise: `hwdec_cuda_vk.c:99`.
- mpv vendors no `ass/ass.h`. System libass is the only source.
- `ao_pipewire.c` has no delay callback. Mirror `buffer.c` instead.
