# docs/22 — D3D11 full path: mpv-oracle plan (decode → import → convert → present)

Standing rule: **every D3D11 step cites the mpv oracle first, then states the
avio delta.** Headers say what is legal; `../mpv/` says what is correct. If a
fact needed here is not in `docs/20`, measure it with a throwaway probe on
the Windows box — never infer it. Research basis (2026-10-11): mpv decode
oracle (`d3d.c`, `vd_lavc.c`, `hwdec_d3d11va.c`, `vf_d3d11vpp.c`,
`hwcontext_d3d11va.h` 8.0), mpv present oracle (`d3d11_helpers.c`,
`d3d11/context.c`, `ra_d3d11.c`, `gpu_next/context.c`), windows-crates API
surface (windows 0.62.2, rwh 0.6.2, winit 0.30.x, cpal 0.18.2, rubato 5.0.1).

## 1. Decode bring-up (oracle: `mpv/video/d3d.c:158-203`, `vd_lavc.c:975-1088`)

1. **Wrap, don't create, for decode.** `d3d11_wrap_device_ref` (`d3d.c:160-174`):
   `av_hwdevice_ctx_alloc(D3D11VA)` → `AddRef(device)` → set
   `hwctx->device` (only mandatory field) → `av_hwdevice_ctx_init`
   (FFmpeg derives `device_context`/`video_device`/`video_context`).
   Freeing the ctx Releases all regardless of allocator. Lock contract:
   `lock/unlock` must be **recursive**, guard `device_context` +
   `video_context` + staging texture only.
2. **Shared-device flags.** mpv standalone decode uses
   `D3D11_CREATE_DEVICE_VIDEO_SUPPORT` (`d3d.c:189`); avio `device.rs:193`
   uses BGRA-only. **The shared device needs `VIDEO_SUPPORT|BGRA_SUPPORT`
   (+ multithread protection) — fix before Track B**, else decode init
   fails on the present-capable device.
3. **Capability gate at wrap:** `CheckFormatSupport(NV12) & BIND_DECODER`
   (`d3d.c:74-82`); 11.1 required for the render-side init
   (`hwdec_d3d11va.c:120-126`, QI `ID3D11Device1` fail-closed).
4. **`get_format`** (`vd_lavc.c:1052-1088`): linear scan for the offered
   `AV_PIX_FMT_D3D11`; none → `hwdec_failed` (no silent fallthrough).
   Frames-ctx setup (`:975-1050`): `avcodec_get_hw_frames_parameters` →
   optional `sw_format` override → `initial_pool_size += extra-1` with
   `extra = max(6, vo_refs(2) + 3)` native / small fallback copying
   (`:953-1004`) → cached-pool reuse → `refine_hwframes`
   (`d3d.c:144-156`: **`BindFlags |= SHADER_RESOURCE` when
   `sw_format != YUV420P`**; yuv420p = `420_OPAQUE`, no shader support,
   `av_hwframe_transfer_data` unsupported).
5. **Surface semantics** (`hwcontext_d3d11va.h` + `pixfmt.h`, stable 7→8):
   `AV_PIX_FMT_D3D11`: `data[0]` = `ID3D11Texture2D*`, `data[1]` = array
   index as `intptr_t`. Pool fixed-size ⇒ single array texture. mpv
   surfacing (`mp_image.c:1084-1108`): verbatim `planes[i]=data[i]`;
   native mapper reads dims/format from **`GetDesc`, never AVFrame w/h**
   (`hwdec_d3d11va.c:247-252`). `AVFrame` owns the ref — holding a frame
   pins a pool slot (hence the pool formula).
6. **Zero-copy vs 1-copy** (`hwdec_d3d11va.c:174-295`): default builds a
   `SHADER_RESOURCE` staging copy (`CopySubresourceRegion1` + unref src);
   `d3d11va-zero-copy` wraps per-plane `ra_d3d11_wrap_tex_video` and frees
   in `unmap`. **Pixel-2 = zero-copy path** (AddRef-only evidence).
   NV12 → `{"r8","rg8"}`, P010/P016 → `{"r16","rg16"}` (`:34-52`); SRV
   needs explicit plane format + `TEXTURE2DARRAY{FirstSlice=slice,Size=1}`
   (`ra_d3d11.c:300-342`); video resource **must** carry
   `BIND_SHADER_RESOURCE` or wrap fails (`:646-649`).

## 2. Render + present (oracle: `d3d11_helpers.c`, `d3d11/context.c`, `ra_d3d11.c`)

1. **Factory derives from the device** (`d3d11_helpers.c:903-921`):
   `ID3D11Device → IDXGIDevice1 → IDXGIAdapter1 → IDXGIFactory1 → QI
   IDXGIFactory2` — **not** `CreateDXGIFactory2` directly. DESC1
   (`:638-700`): initial `R8G8B8A8_UNORM`, flip `FLIP_DISCARD` (Win10+) /
   `FLIP_SEQUENTIAL`, `BufferCount = depth+1`, HWND →
   `CreateSwapChainForHwnd`, flip-failure retries bitBlt once, then
   `MakeWindowAssociation(NO_WINDOW_CHANGES|NO_ALT_ENTER|NO_PRINT_SCREEN)`
   (`:952-954`). Format fixup via `ResizeBuffers` after output probe
   (10-bit when `BitsPerColor>8`); resize = `ResizeBuffers(0,W,H,UNKNOWN,0)`
   guarded on no-inflight-backbuffer (`context.c:152-180`).
2. **Present path = shaders, always.** `ra_d3d11.c` compiles GLSL→SPIR-V→HLSL
   and draws; `blit()` is `CopySubresourceRegion` only when format+size
   match (`:1283-1302`). Per-frame: `GetBuffer(0)` + wrap → render →
   **`Flush` then free backbuffer** → `Present(sync_interval, 0)`
   (`context.c:233-293`); `sync_interval` default 1, estimator valid only
   for interval-1 + flip (`:295-384`). Ordering = single immediate context
   + multithread lock; **no fences**. Unbind-after-draw or the
   conflict-checker trips (`ra_d3d11.c:1862-1876`).
3. **`VideoProcessorBlt` is NOT in mpv's VO path** — sole caller is filter
   `vf_d3d11vpp.c:621-622` (deint/scale/CSP pre-VO), with
   `SetStreamAutoProcessingMode(FALSE)` (`:390-393`), input views carrying
   `ArraySlice = planes[1]` (`:512-523`), QI'd `ID3D11VideoDevice` /
   `ID3D11VideoContext` (`:771-782`). **avio §1f "converter =
   VideoProcessorBlt" is a deliberate ban-compliant Tier-0 divergence**
   (OS API instead of a hand-rolled NV12 shader), not mpv's present path.
   Recorded here so nobody "fixes" it toward shaders in Phase 4.
4. **vo_gpu_next binding** (`gpu_next/context.c:54-106`): borrow device +
   swapchain (AddRef out), `pl_d3d11_create` → `pl_d3d11_create_swapchain`.
   avio Phase 4 skips libplacebo-on-Windows (docs/19 non-goal); the
   converter output targets the backbuffer RTV directly.
5. **OSD/subtitle hook (Phase 5):** mpv composites OSD as raster passes
   after video, before present (`video.c:3126-3280,3650-3665`). avio hook =
   same point: after converter resolves NV12→backbuffer, before `Present`.
   Keep the backbuffer RTV accessible so Phase 5 inserts the blend pass
   without re-plumbing; build nothing for it in Phase 4.

## 3. Rust API surface (windows 0.62.2, rwh 0.6.2, winit 0.30.x)

- New flags needed on top of workspace set: `Win32_Foundation` (`HWND`,
  `BOOL`, …); `HWND` = tuple struct, `HWND(nz.get() as isize)`.
- `CreateSwapChainForHwnd(&self, pdevice: Param<IUnknown>, hwnd, *const
  DXGI_SWAP_CHAIN_DESC1, Option<*fullscreen>, Param<IDXGIOutput>) ->
  Result<IDXGISwapChain1` — pass `ID3D11Device` directly; `None::<&IDXGIOutput>`.
- `Present(u32, DXGI_PRESENT) -> HRESULT` (**bare**, `is_err()`/`ok()`,
  never `?`-as-Result); `ResizeBuffers(..) -> Result<()>`; `GetBuffer::<T>(0)`.
- Video: `device.cast::<ID3D11VideoDevice>()` +
  `imm_ctx.cast::<ID3D11VideoContext>()` (safe `cast`; `from_raw_borrowed`
  stays `unsafe`; `as_raw` needs scoped `use windows::core::Interface`).
  `VideoProcessorBlt(proc, view, frame_no, &[stream])` — slice, count implicit.
- rwh 0.6: `Win32WindowHandle::new(NonZeroIsize)` (non_exhaustive, no
  literals); match `RawWindowHandle::Win32(w) → w.hwnd`; fail closed on other.
  FFI surface stays `*mut c_void` — only example + `gpu-d3d` name `HWND`.
- winit `0.30.x` as **dev-dep of `engine-ffi` only** (library takes rwh);
  example `ffi/examples/d3d11_window.rs`, `#[cfg(windows)]`, off-Windows
  prints diagnostic + exit 1 like `phase1_import.rs:28-31`.
- Track D: cpal 0.18.2 + rubato 5.0.1 via existing `cpal-output` (default
  off); no new versions needed.
- Generational traps (copying old snippets): `Param<T>` annotations,
  Result-vs-HRESULT per-method split, `SHADER_SAMPLE` (not
  `SHADER_RESOURCE`) for `CheckFormatSupport`, `CheckFormatSupport → u32`,
  `D3D_FEATURE_LEVEL` compare on `.0` — all in `docs/20`.

## 4. Build order (refines `docs/21` tracks; Windows-box execution only)

1. **Shared-device flags** (`device.rs:193`): add `VIDEO_SUPPORT`; keep
   BGRA, FL11.0 floor, gates. Unblocks decode on the present device.
2. **Track A / 1b** (`swapchain.rs`): factory-from-device chain →
   `CreateSwapChainForHwnd` → association → format/resize entries →
   `Present` tail; `d3d11_window.rs` example + probes (enumerator, Blt,
   vsync) recorded in `docs/20`. → **Pixel 0**. Open question: BGRA
   (avio standard) vs RGBA (mpv initial) — confirm against
   `d3d11/context.c` before writing the DESC.
3. **Blocker B** (`hw_accel.rs`): `av_hwdevice_ctx_alloc` wrap path +
   recursive lock callbacks (`ID3D11Multithread` guard exists at
   `device.rs:363-371`); local `AVD3D11VA*` decls (`*mut c_void`, never
   patch `-sys`); `VIDEO_SUPPORT` create-path; FL + `BIND_DECODER` gate.
4. **Blocker A** (`decoder.rs`): `get_format_d3d11` (scan → frames-ctx →
   refine `BindFlags` → pool formula `codec_refs + queue + max_held` →
   `hwdec_failed` semantics, no silent fallthrough) + `#[cfg(windows)]`
   `data[0]/data[1]` extraction arm.
5. **Track B** (`frame.rs` + `windows_d3d11va_d3d.rs`): `D3dFrame` (owned
   texture + slice + dims/pts + source-frame ref; `Drop` anywhere) →
   import (AddRef, `SHADER_RESOURCE` fail-closed, per-plane SRVs at import,
   dims from `GetDesc`); pool-formula unit test; fix the
   `video/decode/d3d11va.c` cite → `video/out/d3d11/hwdec_d3d11va.c`.
6. **Track C converter** (new module): enumerator per in/out size,
   `AutoProcessingMode(FALSE)`, slice input view + backbuffer output view,
   `VideoProcessorBlt`; progressive H.264 needs no past/future refs.
7. **Track C 1e wiring** (`ffi/src/lib.rs`, sequenced): `engine_create(D3D11)`
   → device + SINGLETHREADED reject + gates + Win8+ probe; additive
   per-frame getters; present tail reusing the pacing queue, single-device
   no-fence. → **Pixel 1** (`UpdateSubresource` SW upload), then
   **Pixel 2** (zero-copy + converter; AddRef-only evidence, debug-layer
   clean, PNG artifact + transcript per `docs/19` §2.6).
8. **Track D**: link `cpal-output` on the Windows box, A/V sync ≤40 ms.

## 5. FFmpeg 7-vs-8 notes for this path

`hwcontext_d3d11va.h` never bound by `-sys` (all versions) — local decls,
layout stable 7→8. `data[0]/data[1]` contract unchanged. Guard
`AV_PIX_FMT_XV48` (8.0+) like mpv (`hwdec_d3d11va.c:46-48`); extend the
`CpuFrame` pixfmt-drift test pattern to D3D11 `sw_format` compares; check
`AVFrame.crop_*` presence on 7.x for the 1088-row crop acceptance; never
select legacy `D3D11VA_VLD`.
