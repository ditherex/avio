# docs/30 — Hardware decode on Windows: mpv vs FFmpeg vs Avio

Windows-only companion to `docs/30-hw-decode-linux.md` (sibling file from
the Linux agent's wave — framework-core FFmpeg concepts such as
`get_format`, `hw_device_ctx` / `hw_frames_ctx`, and pool sizing live
there and the present file does not repeat them). This file covers only
what takes a Windows shape: D3D11VA, DXVA2 legacy, D3D12 video decode,
CUDA on Windows, and the plane-mapper plus `GetDesc` plus staging/`Map`
readback chain. For each API it gives the mpv half, the FFmpeg half, and
the Avio half at the same stage.

This wave made no code edits. Every path and symbol below passed grep
verification against the stated pins.

## 0. Pins and re-verifications

- Avio: `main @ 0a55177` (clean). Work branch: `agent/hwdec-windows`.
- mpv reference: `/home/runner/workspace/mpv @ c3ac7f3`. All mpv
  `file:line` cites below point at that pin. They do not point at
  `f05190b`, the pin `docs/20` cites. Line numbers drifted between the
  two pins, so re-grep any old cite before trusting it.
- FFmpeg headers: installed `ffmpeg-full-7.1.1` (lib) with `7.1` and
  `7.1.1` `-dev` header trees under `/nix/store`. Header cites below use
  the 7.1 tree
  (`m74gqvgxg25wlnkzyafnp0jvr181hbp9-ffmpeg-full-7.1-dev`). The 7.1.1
  tree ships the same three Windows headers.
- `ffmpeg-sys-next`: `8.1.0` per `Cargo.lock` (`decode/Cargo.toml:25`).

### 0.1 Fabricated-`video/decode/d3d11va.c` precedent — re-verified

`docs/20` §5.1 records that `interop/src/windows_d3d11va_d3d.rs` once
cited `video/decode/d3d11va.c`, a file that never existed. A fresh
listing at `c3ac7f3` shows `video/decode/` still holds exactly one file,
`vd_lavc.c`. No D3D11VA (or DXVA2, or CUDA) decoder file lives in
`video/decode/`. On the decode-selection side `vd_lavc.c` negotiates all
Windows HW acceleration (`get_format_hwdec`, autoprobe table). The
per-API surface handling lives in `video/d3d.c` (device wrap and refine)
and in the `video/out/d3d11/hwdec_*.c` mappers. Treat any future cite of
a `video/decode/<api>.c` path as wrong on its face.

### 0.2 Lib-vs-player rulings used below

Per `docs/25`: Avio ports `video/decode/vd_lavc.c` (get_format,
frames-ctx, pool) as recipes. Avio ports `video/d3d.c` and
`video/out/d3d11/hwdec_*.c` as sequences (wrap, refine, mapper) and never
compiles them. `video/hwdec.c`, `video/filter/vf_d3d11vpp.c`,
`video/out/d3d11/ra_d3d11.c`, and `video/out/d3d11/context.c` serve as
PORT/REF oracles for the converter and the present path. Nothing below
pulls OUT-list player code back in through a side door.

---

## 1. D3D11VA — the live path

D3D11VA serves as mpv's default Windows HW-decode path and as Avio's
only Windows decode path. Labour splits as follows. FFmpeg owns
device-context derivation, pool allocation (single array texture), and
the decode itself. mpv and Avio own device provisioning (wrap, never
create), frames-context refinement, format negotiation (`get_format`),
and surface import (mapper).

### 1a. mpv side

**Decode selection — `video/decode/vd_lavc.c` (PORT).**

- Autoprobe table (`vd_lavc.c:271-290`): `"d3d11va"` at `:273` carries
  `HWDEC_FLAG_AUTO | HWDEC_FLAG_WHITELIST`. It ranks first, ahead of
  `"dxva2"` (`:275`, `AUTO` only, no whitelist) and `"nvdec"` (`:276`).
  `"d3d11va-copy"` (`:282`) selects the same decoder with the copy-back
  (staging/`Map`) output variant.
- `get_format_hwdec` (`:1052-1088`): linear scan of the offered formats
  for the single wanted pixfmt (`:1075-1082`). No match sets
  `hwdec_failed` (`:1083`). No silent fallthrough exists. Each entry
  resets `hwdec_failed` (`:1069-1070`).
- `init_generic_hwaccel` (`:975-1050`): calls
  `avcodec_get_hw_frames_parameters`, applies an optional `sw_format`
  override, grows `initial_pool_size` by `hwdec_get_extra_frames() - 1`
  for fixed pools, invokes the `refine_hwframes` hook, reuses a cached
  pool, then calls `av_hwframe_ctx_init`. Avio ports the pool formula
  and the refine hook (see §1c).

**Device wrap / refine / gate — `video/d3d.c` (PORT).**

- `d3d11_wrap_device_ref` (`d3d.c:158-174`): calls
  `av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA)` (`:160`), calls
  `AddRef(device)` (`:167`), stores `hwctx->device` as the only
  mandatory field, then calls `av_hwdevice_ctx_init` (`:170`). Init
  derives `device_context`, `video_device`, and `video_context`. Freeing
  the ctx releases everything no matter who allocated the device.
- `d3d11_refine_hwframes` (`d3d.c:144-156`): ORs
  `D3D11_BIND_SHADER_RESOURCE` into `BindFlags` whenever `sw_format`
  differs from YUV420P (`:154`). yuv420p maps to
  `DXGI_FORMAT_420_OPAQUE`, which offers no shader support (and rejects
  `av_hwframe_transfer_data`).
- Capability gate `d3d11_check_decoding` (`d3d.c:74-82`): requires
  `CheckFormatSupport(NV12) & BIND_DECODER` (`:80-81`).
- Standalone creation (`d3d.c:189`) requests
  `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`. Avio's shared device needs
  `VIDEO_SUPPORT | BGRA_SUPPORT` so one device presents and decodes.
- Lock contract (FFmpeg header, mpv honours it): the `lock`/`unlock`
  callbacks must recurse. They guard `device_context`,
  `video_context`, and the staging texture only.

**Zero-copy / 1-copy mapper — `video/out/d3d11/hwdec_d3d11va.c` (PORT).**

The file spans 311 lines. Driver struct `ra_hwdec_d3d11va` sits at
`:297-311` (`.name = "d3d11va"`, `.device_type =
AV_HWDEVICE_TYPE_D3D11VA`).

- Format table (`:34-52`): NV12 maps to `{"r8","rg8"}`. P010, P012, and
  P016 map to `{"r16","rg16"}`. Packed formats (AYUV, Y410, Y416, BGRA,
  and more) follow. An `#ifdef` guards `AV_PIX_FMT_XV48` to FFmpeg 8.0
  and later (`:46-48`).
- `init` (`:106-163`): requires the D3D11 RA (`:110-113`). It QIs
  `ID3D11Device1` and fails closed on failure (`:120-126`, since
  D3D11VA requires Direct3D 11.1). It enables multithread protection
  (`:128-139`). It probes `CheckFormatSupport & TEXTURE2D` per format
  (`:141-149`). It builds the `mp_hwdec_ctx` through
  `d3d11_wrap_device_ref` (`:151-158`).
- `mapper_init` (`:174-244`): resolves the per-plane RA formats. On the
  default (1-copy) path it creates a `BIND_SHADER_RESOURCE` copy texture
  (`:216-227`) and wraps per-plane views (`:230-239`). On the
  `d3d11va-zero-copy` opt-in path (`:63-75`, option at `:70`) it returns
  early with only the plane formats stored. The immediate context comes
  from `ID3D11Device1_GetImmediateContext1` (`:241`).
- `mapper_map` (`:246-286`) states the `data[0]`/`data[1]` plus
  `GetDesc` contract verbatim. It reads `tex` from
  `mapper->src->planes[0]` and `subresource` from `planes[1]`
  (`:249-250`), then calls `ID3D11Texture2D_GetDesc(tex, &desc2d)`
  (`:252`). Dims and format come from the desc, never from the
  `AVFrame`. The 1-copy path runs `CopySubresourceRegion1` over the
  `dst_params` box and then unrefs the source (`:255-268`). The
  zero-copy path wraps per-plane `ra_d3d11_wrap_tex_video` views with
  chroma halving against the desc (`:270-285`). `mapper_unmap`
  (`:288-295`) frees the plane wraps on the zero-copy path only.
- Ruling: port the sequence (wrap, refine, mapper with `GetDesc` dims).
  Never compile the file. Upstream keeps the zero-copy shape opt-in
  while Avio makes it the default. That divergence is deliberate
  (`docs/22` §1 step 1d).

### 1b. FFmpeg side (installed 7.1 headers)

- `libavutil/hwcontext_d3d11va.h` (present in both the 7.1 and the 7.1.1
  `-dev` trees): when the caller passes a nonzero `initial_pool_size`, the pool takes a
  fixed size from a single **array texture** (`:26-28` — decode requires
  one array texture). `sw_format == AV_PIX_FMT_YUV420P` carries special
  `420_OPAQUE` semantics with no transfer support (header comment above
  `:45`). `AVD3D11VADeviceContext` starts at `:45` (`device` is the only
  mandatory field, `:51-56`, while init derives `device_context`,
  `video_device`, and `video_context`). The recursive-lock contract
  lives at `:83-96` (`lock`, `unlock`, `lock_ctx`).
  `AVD3D11FrameDescriptor` pairs `texture` with the array `index`
  (normally `data[0]` and `data[1]`). `AVD3D11VAFramesContext` holds
  `texture`, `BindFlags`, and `MiscFlags` — the struct Avio's refine
  step patches.
- `libavutil/pixfmt.h:329-336`: `AV_PIX_FMT_D3D11` — "`data[0]`
  contains a `ID3D11Texture2D` pointer, and `data[1]` contains the
  texture array index of the frame as `intptr_t`". The legacy
  `AV_PIX_FMT_D3D11VA_VLD` (`:254`, `data[3]` holds an output-view
  pointer) lost to the new API. Never select the legacy format
  (`docs/22` §5).
- **Binding gap — verified and recorded.** The `ffmpeg-sys-next 8.1.0`
  crate source contains zero occurrences of
  `AVD3D11VADeviceContext`, `AVDXVA2DeviceContext`,
  `AVD3D12VADeviceContext`, and `AVCUDADeviceContext` (grep over
  `registry/src/*/ffmpeg-sys-next-8.1.0/` found no hits). The crate
  does bind the `AVHWDeviceType` enum and the `AV_PIX_FMT_*` values
  (Avio code uses both), so only the four API-specific hwctx structs
  are missing. Avio's workaround — local prefix declarations with
  `*mut c_void` COM pointers, never a `-sys` patch — is the intended
  one (`decode/src/hw_accel.rs:30-35`). This matches `docs/20` §5.3 and
  re-verifies its claim against `-sys 8.1.0` rather than the 7.1 tree
  that section used.

### 1c. Avio side

**`decode` D3D11VA arms — code-complete, box-gated at runtime.**

- `HwAccelKind::D3d11va` (`decode/src/lib.rs:115`, `"d3d11va"` at
  `:126`). The kind itself is platform-independent. Only the surface
  variant is platform-gated.
- Wrap path / Blocker B (`decode/src/hw_accel.rs:218-228`,
  `create_wrapped_d3d11va`): calls
  `av_hwdevice_ctx_alloc(D3D11VA)`, stores the caller device, installs
  shared recursive lock callbacks (`d3d11va_lock_fn` and
  `d3d11va_unlock_fn` on the process-global `D3D11VA_LOCK` reentrant
  mutex), then calls `av_hwdevice_ctx_init`. Local declarations
  `AvD3D11VADeviceContext` (`:49-70`) and `AvD3D11VAFramesContext`
  (`:77-90`) mirror the header field order. Safety contract: the caller
  passes an already-`AddRef`'d pointer (`hw_accel.rs:228-240`).
- `get_format_d3d11` (`decode/src/decoder.rs:296-351`): scans for
  `AV_PIX_FMT_D3D11` (`:325`), runs `setup_d3d11_frames` (`:361-435`
  — `avcodec_get_hw_frames_parameters` plus the `d3d11_pool_size`
  formula plus the `BindFlags |= SHADER_RESOURCE` refine plus
  `av_hwframe_ctx_init`), then returns `D3D11`. Any failure records
  `hwdec_failed` and falls back to `avcodec_default_get_format`
  (`:349-351`). Dispatch happens at `:657-658`. Pool helpers:
  `d3d11_extra_frames` (`:119`), `d3d11_pool_size` (`:127`),
  `d3d11_needs_shader_resource` (`:134`).
- Extraction arm (`decoder.rs:1242-1262`, `#[cfg(target_os =
  "windows")]`): takes `texture_ptr` from `data[0]` (null fails
  closed), takes `subresource` from `data[1]` (bounds-verified), and
  returns `HwSurfaceHandle::D3d11va`. It never falls through to the
  software arm. Status: Windows CI compiles it. Live-decode behaviour
  still needs the Windows box (this VM provides no D3D runtime).

**`gpu-d3d` device / frame / swapchain / converter — code-complete,
box-gated.**

- Device (`gpu-d3d/src/device.rs`, 785 lines): `create_d3d11` (`:107`)
  and `create_d3d11_on` (`:122`) pass `VIDEO_SUPPORT | BGRA_SUPPORT`
  (`:132`, `:228`). The wrap path adopts with `AddRef` (`:137-161`)
  and rejects `SINGLETHREADED` devices (`:145` with `docs/20` §1.4). An
  FL 11.0 floor applies (`:199`). Format gates run in
  `check_required_formats` (`:383`). The device lock accessor is
  `enter_device_lock` (`:398`). This file handles all five `docs/20` §1
  traps.
- Frame (`gpu-d3d/src/frame.rs`, 1138 lines): `D3dFrame` (`:36`) owns
  the `AddRef`'d texture plus slice, dims, pts, and the source-frame
  guard. `wrap_d3d11va` (`:166`) AddRefs exactly once (`:183-197`),
  reads dims and format from `GetDesc` (`:208`), fails closed without
  `BIND_SHADER_RESOURCE`, and builds per-plane SRVs at import.
  CPU-upload helpers (`upload_cpu_frame` at `:350`, row-pitch math at
  `:871-917`) back the Tier-1 path. Off-feature stubs return `NotBuilt`
  (`:317`, `:513`).
- Swapchain (`gpu-d3d/src/swapchain.rs`, 515 lines): `create_or_resize`
  (`:75`), `present` (`:145`), `present_frame` (`:169` real build and
  `:204` `NotBuilt` stub), `clear` (`:225`).
- Converter (`gpu-d3d/src/converter.rs`, 580 lines):
  `probe_video_support` (`:92` real build and `:132` stub),
  `VideoConverter` (`:147`) built from the video-processor enumerator
  with `AutoProcessingMode(FALSE)` (`:281`), `VideoProcessorBlt`
  (`:511`) guarded by the `ID3D11Multithread` lock probe (`:362`). The
  OS video processor replaces a hand-rolled NV12 shader here. That
  choice diverges from mpv on purpose: mpv's only `VideoProcessorBlt`
  caller is the `vf_d3d11vpp` filter, never the VO path
  (`vf_d3d11vpp.c:621-622`, see `docs/22` §2 item 3).

**`interop` rows — code-complete, box-gated.**

- `windows_d3d11va_d3d.rs` (1201 lines): `import_d3d11va_to_d3d` (`:79`)
  performs the AddRef-only zero-copy import and returns `NotBuilt`
  without the feature (`:109-112`). `readback_d3d11va_to_cpu` (`:491`
  real build, `:500` `NotBuilt` stub) delegates to the pure and
  headless-testable `readback_d3d11va_with_source` (`:423-489`, trait
  seam at `:400`). The `should_stage_after_import_error` classifier
  sits at `:387`. Staging diverges from mpv's 16×16 probe on purpose:
  Avio stages full-frame because a readback must hold the whole copy
  (module docs `:17-38`).
- `windows_d3d11va_vulkan.rs` (420 lines): NT-shared-handle import
  (`CreateSharedHandle` plus `VK_KHR_external_memory_win32`). An msvc
  verification build compiles it. Handle-type and ownership questions
  stay open as box probes (module docs `:30-40`).

**Playback dispatch (`ffi/src/playback.rs`) — wired.**

- `render_frame` routes `D3d11va` (Windows-only, `:416-419`) to
  `render_d3d11va` (`:688-736` real build: import, then on stageable
  error readback, then `upload_cpu_frame`, with the `:738-744` `NotBuilt`
  stub without the `d3d11` feature). The per-frame Tier-0 to Tier-1 to error
  fallback matches `docs/14` §7 rule 2.

---

## 2. DXVA2 legacy — alive in mpv, dead for Avio

### 2a. mpv side — alive but legacy-routed

DXVA2 is not dead in mpv at `c3ac7f3`, but it is not a D3D11 decode path
either:

- `vd_lavc.c:275` autoprobes `"dxva2"` (`AUTO`, no whitelist — tried
  after `d3d11va` and `vulkan`). `:284` adds `"dxva2-copy"`.
- `video/d3d.c` keeps the full D3D9/DXVA2 wrap behind
  `#if HAVE_D3D9_HWACCEL`: `d3d9_wrap_device_ref` builds an
  `AV_HWDEVICE_TYPE_DXVA2` ctx around a `Direct3DDeviceManager9`
  (`ResetDevice`, `d3d.c:226-265`). `d3d9_create_standalone` fails
  closed without `d3d9.dll`, without `dxva2.dll`, or without
  `Direct3DCreate9Ex`.
- The render-side consumer is `video/out/d3d11/hwdec_dxva2dxgi.c` (479
  lines, driver `ra_hwdec_dxva2dxgi` at `:465-478`: `.name =
  "dxva2-dxgi"`, `.imgfmts = {IMGFMT_DXVA2}`, `.device_type =
  AV_HWDEVICE_TYPE_DXVA2`). It bridges DXVA2 (`IDirect3DSurface9`,
  `IMGFMT_DXVA2 = IDirect3DSurface9`, `video/img_format.h:276`) frames
  into the D3D11 pipeline through a shared-texture queue. Its
  `surf_wait_idle11` (`:316-343`) is the staging plus `Map` pattern
  Avio ports for Tier 1 (see §5).
- Legacy GL (`video/out/opengl/hwdec_dxva2egl.c:372`) and `dxva2gldx`
  (`video/out/gpu/hwdec.c:64`) variants still register. Ruling: REF —
  read for the staging pattern and the D3D9-bridge shape. Never build.

### 2b. FFmpeg side — present, frozen

`libavutil/hwcontext_dxva2.h` ships in 7.1 (`AVDXVA2DeviceContext` at
`:39-40` with its `devmgr` field). `AV_HWDEVICE_TYPE_DXVA2` remains
enumerated (`hwcontext.h:32`). `AV_PIX_FMT_DXVA2_VLD` (`pixfmt.h:134`)
is the legacy `data[3]` API. FFmpeg maintains the API. Nobody builds
anything new on it.

### 2c. Avio side — intentionally absent

No `HwAccelKind::Dxva2` exists. No `HwSurfaceHandle::Dxva2` exists. No
DXVA2 code lives in `decode/`, `interop/`, or `gpu-d3d/` (grep-verified
— the only DXVA2 mentions anywhere are comments and docs citing mpv).
Rationale, recorded here so nobody re-litigates it in code: D3D11VA
supersedes DXVA2 for every codec the Tier tables cover (`docs/14` §7
Windows row lists D3D11VA arms only). The one mpv DXVA2 file with
lasting value (`hwdec_dxva2dxgi.c`) contributes its staging pattern,
and Avio already ports that pattern under the D3D11VA name
(`readback_d3d11va_to_cpu`). A D3D9-era box that offers DXVA2 without
D3D11VA falls to Tier 2 (software) with the existing warning — a
documented and reported fallback, not a silent gap.

---

## 3. D3D12 video decode — neither mpv nor Avio uses it

### 3a. mpv side — unused

Zero hits for `d3d12va`, `D3D12VA`, or `ID3D12Video*` anywhere under
`mpv/video/` or `mpv/osdep/` at `c3ac7f3`. `video/out/` holds a `d3d11/`
directory and no `d3d12/` directory. No `ra_hwdec` driver carries a
D3D12 device type and no autoprobe entry names one. Ruling: OUT —
nothing to port. The absence itself is the finding.

### 3b. FFmpeg side — present, unconsumed by mpv

FFmpeg 7.1 ships the full API: `libavutil/hwcontext_d3d12va.h`
(`AVD3D12VADeviceContext` at `:43`, sync context at `:84`, frame at
`:106`, frames at `:126`), `AV_HWDEVICE_TYPE_D3D12VA`
(`hwcontext.h:40`), `AV_PIX_FMT_D3D12` (`pixfmt.h:440`). The API is
real. mpv simply never wired it.

### 3c. Avio side — scaffolding only, no decode

`gpu-d3d` carries `D3d12Device` as a wrap-only embedder-owned handle
(`device.rs:430-545`, marked v1 wrap-only) and `D3dFrame` exposes a
d3d12-gated resource accessor (`frame.rs:143-148`) plus a `NotBuilt`
`upload_cpu_frame_d3d12` stub (`:570-790`). That is present-path
scaffolding for a future D3D12 consumer, not a decode path. D3D12
readback in v1 goes through the D3D11 staging texture by design
(`docs/14` §4b with `windows_d3d11va_d3d.rs:34-38`). No
`HwAccelKind::D3d12` exists, no `get_format` arm exists, and no D3D12
frames-context code exists. Box note: the baseline Windows box
(i5-3470 / HD 2500) offers no D3D12 at all (`docs/20` §5.4), so even
the scaffolding stays compile-level until the D3D12 box exists.

---

## 4. CUDA on Windows — mpv wires it, Avio does not (yet)

### 4a. mpv side — wired, platform-agnostic, never D3D11-bound

- `vd_lavc.c:386` renames FFmpeg's `"cuda"` hwconfig to `"nvdec"`.
  `:276` autoprobes it (whitelisted). Rename and probe are
  platform-independent — on a Windows NVIDIA box with the CUDA driver,
  mpv selects the same `AV_PIX_FMT_CUDA` path as on Linux (FFmpeg's
  `cuda` hwaccel runs on Windows, and `cuInit` in `hwdec_cuda.c:97`
  wakes the dGPU on either OS).
- `video/out/hwdec/hwdec_cuda.c` (ctx type `AV_HWDEVICE_TYPE_CUDA`,
  alloc at `:114`) maps decoded frames with `cuMemcpy2DAsync` from
  device to array (`:250-260`) behind an external-sync hook. Its
  interop backends number exactly two (`:60-66`): `cuda_gl_fn` and
  `cuda_vk_fn`, gated on `HAVE_GL` and `HAVE_VULKAN`. No CUDA-to-D3D11
  mapper exists in mpv. Consequence for Windows: mpv's NVIDIA path
  presents through GL or Vulkan interop, or not at all. Ruling: REF for
  the download primitive (`cuMemcpy2D`, already the `docs/14` §4d
  design input). The CUDA hwdec itself is PORT-shape only if Avio ever
  needs it.

### 4b. FFmpeg side — present

`libavutil/hwcontext_cuda.h` ships in 7.1. `AV_HWDEVICE_TYPE_CUDA`
appears in `hwcontext.h:30`. `AV_PIX_FMT_CUDA` appears in
`pixfmt.h:260` (`data[i]` holds `CUdeviceptr` plane pointers). Same
cross-platform contract as Linux.

### 4c. Avio side — nominally cross-platform, actually Linux-gated

Gap, stated plainly: `HwAccelKind::Nvdec` claims "Linux + Windows,
Nvidia" (`decode/src/lib.rs:111-112`), and the decode-side negotiation
is platform-independent (`get_format_cuda` at
`decoder.rs:573-600`, `setup_generic_hw_frames` at `:505-558`,
unconditional dispatch at `:659`). But the surface side is Linux-only:
`HwSurfaceHandle::Nvdec` is `#[cfg(target_os = "linux")]`
(`hw_frame.rs:39-40`), the `AV_PIX_FMT_CUDA` extraction arm is
`#[cfg(target_os = "linux")]` (`decoder.rs:1224-1227`), the interop row
is `linux_nvdec_vulkan.rs` (Linux-gated import at `:43-44`, `NotBuilt`
stub otherwise), and `render_nvdec` is Linux-gated
(`playback.rs:431-439`). A Windows NVIDIA decode would negotiate CUDA
successfully and then fail closed at surface extraction (the
`hwaccel_format_flagged` arm at `decoder.rs:1294-1300`) — loud, not
silent, but a real hole in the "Linux + Windows" doc claim. Options,
not a verdict: gate the doc comment to Linux until someone schedules a
Windows CUDA row, or schedule `windows_nvdec_d3d.rs` (CUDA-to-D3D11 has
no mpv precedent — new interop that needs D3D12-box-class hardware to
verify). Either way a `docs/04` entry comes before code, per the
ask-before-acting rule.

---

## 5. The plane-mapper plus `GetDesc` plus staging/`Map` readback chain

This is the one chain the task names explicitly. It has three links,
and each link has a different home.

### Link 1 — plane mapper (mpv `hwdec_d3d11va.c:246-295`, Avio `interop`)

mpv's `mapper_map` reads `planes[0]` (texture) plus `planes[1]`
(subresource), takes dims and format from `GetDesc` (`:249-252`), and
either copies into a `SHADER_RESOURCE` staging texture or wraps
per-plane video views. Avio's `import_d3d11va_to_d3d`
(`windows_d3d11va_d3d.rs:79-148`) is the same link with the 1-copy path
deleted: AddRef plus `GetDesc` dims plus per-plane SRVs at import, or a
fail-closed `InteropError`. Ruling PORT (sequence) with a recorded
divergence (zero-copy default, `docs/22` §1 step 1d).

### Link 2 — `GetDesc` dims (mpv `:252`, Avio `frame.rs:208`)

Both sides refuse to trust `AVFrame` width and height for the texture.
mpv aligns `dst_params` up for the copy texture (`:202-204`) but sizes
the zero-copy views from the desc with chroma halving (`:274-277`).
Avio reads the desc once at `wrap_d3d11va` and stores width, height, and
dxgi format on the `D3dFrame` (`frame.rs:48-58`). The crop getters handle
the 1088-row H.264 crop downstream, not this link (`docs/22` §4
step 7).

### Link 3 — staging plus `Map` readback (mpv `hwdec_dxva2dxgi.c`, Avio Tier 1)

The canonical implementation is mpv's `surf_wait_idle11`
(`hwdec_dxva2dxgi.c:316-343`): `CopySubresourceRegion` of a 16×16 box
(`:324-331`), then `Map(..., D3D11_MAP_READ, ...)` (`:334-336`), then
read, then `Unmap` (`:342`). The comment at `:354-356` ("should block
until the surface becomes idle") is the entire sync story — no fence.
The 16×16 probe exists to dodge driver bugs (`:212-214`). The
shared-texture creation plus `IDXGIResource` share-handle row sits at
`:200-243`.

Avio ports this as `readback_d3d11va_to_cpu`
(`windows_d3d11va_d3d.rs:491-506`) through the pure and testable
`readback_d3d11va_with_source` (`:423-489`): full-frame staging (not
16×16 — a readback must hold the whole copy), subresource-aware copy,
`Map`-blocks-so-no-fence (`docs/14` §8 row), `RowPitch`-strided copy
into the owned `CpuFrame`, `Unmap`, release of staging on the render
thread before upload. Upload into the native path is `UpdateSubresource`
(`frame.rs:350-509`). The D3D12 consumer shares this same D3D11 staging
texture (no D3D12 readback heap in v1). Per-frame fallback wiring lives
in `render_d3d11va` (`playback.rs:698-717`). Status: code-complete and
headless-tested through the trait seam. Live-download assertions are
box-gated (they need the Windows D3D11 device).

---

## 6. Avio-gap table

| # | Gap | Evidence | Closes on |
|---|---|---|---|
| 1 | No live Windows decode run: all D3D11VA arms compile (Windows CI and msvc verification builds) but none ran here | This VM provides no D3D runtime (root AGENTS.md). `docs/22` Pixel 0 to 2 transcripts are still outstanding | Intel baseline box (`docs/archive/11-windows-workstation.md`) |
| 2 | CUDA-on-Windows fails closed at extraction despite the "Linux + Windows" doc claim | `hw_frame.rs:39-40` and `decoder.rs:1224-1227` are Linux-gated. Negotiation is unconditional (`:573-660`) | `docs/04` entry first, then either a doc fix or a `windows_nvdec_*` row |
| 3 | No DXVA2 support (deliberate) | No DXVA2 symbols in `decode/`, `interop/`, or `gpu-d3d/` | Nothing — Tier 2 covers pre-D3D11VA boxes by design (§2c) |
| 4 | No D3D12 video decode (deliberate) | No D3D12 symbols in `decode/`. `D3d12Device` is wrap-only scaffolding | D3D12 box plus `docs/04` entry. Not Phase 4 |
| 5 | NT-handle `D3D11VA→Vulkan` row lists open probe questions | `windows_d3d11va_vulkan.rs:30-40` (`D3D11_TEXTURE` vs `_KMT`, dedicated-alloc, ownership) | Windows box with Vulkan ICD (the Intel box has no Vulkan ICD, `docs/20` §5.4) |
| 6 | `XV48` (FFmpeg 8.0 and later) pixfmt is missing from Avio tables | mpv guards it (`hwdec_d3d11va.c:46-48`). Avio format gates accept NV12 and P010 only | FFmpeg 8 bump. Extend the drift test (`docs/22` §5) |
| 7 | `420_OPAQUE` (yuv420p `sw_format`) has no Avio import path | mpv skips `SHADER_RESOURCE` for it (`d3d.c:144-156`). Avio refine mirrors the skip, then import fails closed | Staging readback covers it (staging never samples). Verify on box |

---

## 7. Differs-from-Linux notes (for the `docs/30-hw-decode-linux.md` reader)

1. **Same `get_format` contract, different refine.** Linux VAAPI arms
   match in `get_format_vaapi` (`decode/src/decoder.rs:209-277`).
   Windows matches `AV_PIX_FMT_D3D11` in `get_format_d3d11`
   (`:296-351`). Both scan and set `hwdec_failed` identically. Only
   the pixfmt constant and the refine step differ (Linux has no
   `BindFlags` step. Windows ORs `SHADER_RESOURCE`).
2. **Device provisioning runs in opposite directions.** On Linux VAAPI, FFmpeg creates
   its device from a DRM path (`hw_accel.rs` opens the render node).
   On Windows, Avio wraps the engine's shared device (Blocker B)
   because decode and present share one DXGI device — a
   FFmpeg-created device would break the single-device rule (`docs/22`
   §1 step 1f).
3. **Locking is explicit on Windows, implicit on Linux.** D3D11VA needs
   process-global recursive lock callbacks installed by Avio
   (`hw_accel.rs:97-170`) plus render-thread guard acquisition. VAAPI
   offers no equivalent callback surface in Avio's path.
4. **Import target differs.** Linux Tier 0 exports DMA-BUF and imports
   into Vulkan (`linux_vaapi_vulkan.rs`). Windows Tier 0 AddRefs the
   texture in place (no cross-API hop) or mints an NT handle for the
   Vulkan row. Windows has no equivalent of `vaExportSurfaceHandle`
   plus modifier negotiation.
5. **Readback sync differs.** VAAPI Tier 1 calls synchronous
   `av_hwframe_transfer_data` (FFmpeg inserts the driver fence).
   D3D11VA Tier 1 relies on `Map` blocking until the copy completes
   (`hwdec_dxva2dxgi.c:354`) — same "render thread waits by calling"
   rule (`docs/14` §8), different blocking call.
6. **The `D3d11va` handle variant is Windows-gated the way `Vaapi` is
   Linux-gated** (`hw_frame.rs:46-52` vs `:28-40`). `render_frame`
   dispatches each behind its platform gate (`playback.rs:404-463`).
7. **No Windows analog of the DRM-fd plumbing exists.**
   `HwDeviceCtx` carries `drm_render_fd` on Linux only
   (`hw_accel.rs:193-200`). The Windows ctx carries the wrapped COM
   device lifetime instead.

---

## 8. Box-gated unknowns (need real hardware)

1. **Pixel 0 to 2 transcripts** (`docs/22` §2): windowed H.264 through
   D3D11VA on the Intel i5-3470 / HD 2500 box — device flags, decoder
   profiles, NV12 view support, 2015-driver blocklist probe. Nothing in
   §1c counts as proven until these exist (test-against policy,
   `docs/04`).
2. **D3D12 box questions**: `D3D11_TEXTURE` vs `_KMT` handle type,
   dedicated-alloc necessity, handle-ownership transfer
   (`windows_d3d11va_vulkan.rs:30-40`), plus any D3D12 decode future.
   The Intel box cannot answer these (no D3D12, no Vulkan ICD).
3. **mpv and ffmpeg oracle runs** (`docs/22` §2 item 0): `mpv
   --hwdec=d3d11va` and `ffmpeg -hwaccel d3d11va` on the Pixel-2 fixture
   before anyone debugs Avio code — a one-hour box gate.
4. **`UpdateSubresource` vs staging for Tier-2 upload**: the design
   says `UpdateSubresource` on the shared device needs no staging
   (`docs/14` §6). Measure that claim on box. Never assume it.
5. **CUDA-on-Windows end to end**: needs an NVIDIA Windows box. None of
   the current boxes qualify (the VM has no GPU, the Intel box has an
   Ivy Bridge iGPU).
