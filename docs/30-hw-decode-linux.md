# docs/30 — Linux hardware decode: libmpv side vs FFmpeg side, and what Avio does

DOCS-ONLY wave output. No code changed. One new file.

Research date: 2026-10-13. Pins: Avio main `0a55177`, mpv reference `c3ac7f3`
(both checked with `git log --oneline -1` before reading). Scope: Linux only.
Windows D3D11VA and macOS VideoToolbox appear here only where the shared
framework section needs them. The Windows and Apple agents own their
per-API sections and point back to §0 here instead of repeating it.

Ruling convention comes from `docs/25`: MIRROR (port the contract),
PORT (read as oracle, rewrite in Rust), REF (read for facts, no code),
OUT (never build). A second axis matters for this file: link membership.
mpv builds one shared `sources` list into `library('mpv', ...)`
(`meson.build:1836`). The player binary reuses those same objects plus a
main function (`meson.build:1888`). So `video/decode/`, `video/hwdec.*`,
`video/out/gpu/`, `video/out/hwdec/`, and even the `vo_*` drivers all link
into libmpv. "Player-only" in mpv means `player/`, `options/`, `input/`,
`stream/`, and friends. Avio still treats VO presentation drivers as OUT
per `docs/25` even though they ship inside libmpv. Each section below
states both facts: where the code links, and what Avio does with it.

Every mpv path and header symbol below passed a grep check. A path
that does not exist is recorded as a finding, not an error.

## 0. FFmpeg hwaccel framework core (shared, all platforms)

The Windows and Apple agents reference this section. It describes the
FFmpeg 7.1 mechanism every per-API section below plugs into. Header paths
use the installed dev store:
`/nix/store/jihf202yxyav6hb03n45s725m9n5f0rp-ffmpeg-full-7.1.1-dev/include`.
libavutil is version 59 (`libavutil/version.h`). Header text states what
is legal. mpv usage states what is correct.

### 0.1 The five actors

1. `AVCodecHWConfig` (`libavcodec/codec.h:345-367`). Each decoder lists the
   hardware methods it supports. Fields: `pix_fmt` (`:354`), `methods`
   bitmask (`:356`), `device_type` (`:366`). Method bits
   (`codec.h:313-333`): `HW_DEVICE_CTX` (`0x01`), `HW_FRAMES_CTX` (`0x02`),
   `INTERNAL` (`0x04`), `AD_HOC` (`0x08`). Enumeration entry:
   `avcodec_get_hw_config` (`codec.h:376`).
2. `AVCodecContext.get_format` (`libavcodec/avcodec.h:793`). FFmpeg calls
   this callback with a `AV_PIX_FMT_NONE`-terminated offer list. The
   callback returns the chosen format. This is the single negotiation
   point. Everything else is preparation for it or cleanup after it.
3. `AVCodecContext.hw_device_ctx` (`avcodec.h:1450`). Long-lived device
   handle. Set before `avcodec_open2` for the `HW_DEVICE_CTX` method.
4. `AVCodecContext.hw_frames_ctx` (`avcodec.h:1457-1514`). Per-stream frame
   pool. Set inside the `get_format` callback for the `HW_FRAMES_CTX`
   method. The field docs require it to stay valid until the next
   `get_format` call, and note that it may be used again after a later
   call (`:1496-1498`).
5. `avcodec_get_hw_frames_parameters` (`avcodec.h:2699`). Called from
   inside `get_format` to size the pool. Its doc line says it is meant to
   be called from the `get_format` callback (`avcodec.h:2604`).

### 0.2 Negotiation flow

mpv implements this flow in `video/decode/vd_lavc.c`. Avio mirrors the
shape in `decode/src/decoder.rs`. The steps:

1. Enumerate. Walk every decoder with `avcodec_get_hw_config`
   (`vd_lavc.c:345-...`, `add_all_hwdec_methods`, config read at `:370`).
   Build a candidate list of (decoder, method, pix_fmt, device type).
   Rename `cuda` to `nvdec` for the hwaccel display name. Prefer
   `HW_FRAMES_CTX` over `HW_DEVICE_CTX` when offered.
2. Order. Sort with `hwdec_compare` (`vd_lavc.c:294-317`): autoprobe-list
   members first, direct (non-copying) before copying, autoprobe position,
   then device-backed before deviceless.
3. Select. `select_and_set_hwdec` (`vd_lavc.c:506-...`) matches the user
   option (`no`, `auto`, `auto-safe`, `auto-copy`, explicit names) against
   the sorted list, gated by a codec whitelist (`hwdec-codecs`,
   default `h264,vc1,hevc,vp8,vp9,av1,prores,prores_raw,ffv1,dpx,apv`
   at `:176`) and a software-fallback switch.
4. Create the device. `hwdec_create_dev` (`vd_lavc.c:458-...`). Copying
   methods call the per-type `create_dev` from `hwcontext_fns` or fall
   back to plain `av_hwdevice_ctx_create`. Direct methods reuse the VO
   device through `hwdec_devices_get_by_imgfmt_and_type`.
5. Open the codec with `hw_device_ctx` set (`av_buffer_ref` of the owned
   device at `vd_lavc.c:790-791`) and `get_format` installed (`:800`).
6. Inside `get_format` (`get_format_hwdec`, `vd_lavc.c:1052-1089`): scan
   the offer list for the selected pix_fmt, run `init_generic_hwaccel`
   (`:975-1050`), return the HW format or fail.
7. `init_generic_hwaccel`: skip pool setup for `use_hw_device`-only
   methods, else `avcodec_get_hw_frames_parameters` (`:~986`), apply the
   per-type `refine_hwframes`, grow `initial_pool_size` by
   `hwdec_get_extra_frames` (`:~1005`, base `HWDEC_EXTRA_FRAMES 6` plus
   `HWDEC_EXTRA_INFLIGHT_FRAMES 3` when a VO holds surfaces), reuse or
   init the cached frames context (`:1013-1039`, `av_hwframe_ctx_init`
   at `:1025`), hand `avctx->hw_frames_ctx` a new reference (`:1039`).
8. On later failure, `force_fallback` tears down and tries the next
   candidate. Copying methods get a small decode delay queue
   (`HWDEC_DELAY_QUEUE_COUNT 2`).

### 0.3 Lifecycle: device context vs frames context

The two contexts have different owners and lifetimes. Confusing them
causes the classic bugs (pool exhaustion, use-after-reinit).

- `AVHWDeviceContext` (`libavutil/hwcontext.h:60-103`). Created once per
  decoder open. Constructors: `av_hwdevice_ctx_alloc` (`:254`) plus
  hand-filled `hwctx` plus `av_hwdevice_ctx_init` (`:264`) for the wrap
  shape, or one-shot `av_hwdevice_ctx_create` (`:291`). Derived devices
  via `av_hwdevice_ctx_create_derived` (`:315`). Type lookup by name via
  `av_hwdevice_get_type_name` (`:235`). Valid for the whole decoder
  lifetime. mpv keeps it in `vd_ffmpeg_ctx.hwdec_dev` and unrefs it in
  `uninit_avctx`.
- `AVHWFramesContext` (`hwcontext.h:115-218`). Created per stream
  inside `get_format`. Constructor `av_hwframe_ctx_alloc` (`:349`),
  sized with width, height, format, sw_format, and `initial_pool_size`,
  then `av_hwframe_ctx_init` (`:359`). Owned by `avctx` after the
  callback returns. mpv caches it across reinits (`cached_hw_frames_ctx`,
  `vd_lavc.c:1013-1039`) and drops the cache when format, sw_format,
  dims, or pool size change.
- NVDEC pressure valve: `AV_HWACCEL_FLAG_UNSAFE_OUTPUT` exists because
  NVDEC has a small output pool that stalls when consumers hold frames
  (`vd_lavc.c:~778-787` comment). Pool sizing is therefore load-bearing
  on the NVDEC row, cosmetic elsewhere.

### 0.4 Transfer semantics

`av_hwframe_transfer_data(dst, src, flags)` (`hwcontext.h:401`) moves
pixels between a HW frame and a SW frame in either direction. The
destination format must come from `av_hwframe_transfer_get_formats`
(`hwcontext.h:417`). Direction `TO` downloads, `FROM` uploads. Each
backend implements the copy in `libavutil/hwcontext_*.c`
(`vaapi_transfer_data_from`, `cuda_transfer_data_from`). mpv's VAAPI
download path and its format probe (`hwdec_vaapi.c:524`) go through this
same backend. Avio's VAAPI Tier-1 arm deliberately skips the wrapper
and calls libva directly (same driver entry points, same derive-vs-get
choice). The reason sits in §1c.

### 0.5 Frame layout facts

- `AVFrame.data[]` and `linesize[]` carry planes for SW frames. For HW
  frames they carry backend handles. CUDA documents this in the header:
  data entries hold `CUdeviceptr` values exactly as for system memory
  frames (`pixfmt.h:256-260`). VDPAU documents `data[3]` as the
  `VdpVideoSurface` (`pixfmt.h:194`). VAAPI and D3D11VA surface-id
  positions are mpv-usage facts (see §1a and the Windows agent file),
  not header text.
- `AVDRMFrameDescriptor` (`hwcontext_drm.h:133-150`) doubles as the
  `AV_PIX_FMT_DRM_PRIME` (`pixfmt.h:351`) frame payload and as the
  user-pool object type. mpv copies it field by field in the drmprime
  mapper (`hwdec_drmprime.c:233-...`).
- Vulkan frames expose lock discipline in the header:
  `AVVulkanFramesContext.lock_frame` (`hwcontext_vulkan.h:288`) runs
  just before command submission, `unlock_frame` (`:293`) right after,
  without waiting. Unset callbacks fall back to lavu-internal mutexes.

## 1. VAAPI

### 1a. mpv side

Decode selection is fully generic. `vd_lavc.c` holds no VAAPI-specific
negotiation code. VAAPI enters through three narrow doors:

- Autoprobe names `vaapi` (whitelisted for `auto-safe`) and
  `vaapi-copy` (whitelisted) at `vd_lavc.c:277` and `:285`. Ordering and
  fallback follow the shared flow in §0.2.
- Device creation `hwcontext_fns_vaapi` in `video/vaapi.c:333-337`:
  `create_dev = va_create_standalone`, `is_emulated = is_emulated`.
  The emulation check (`video/vaapi.c:173-180`) reads the vendor string
  and rejects the `VDPAU backend` and `NVDEC driver` impostors. mpv
  refuses emulated APIs under `auto` (`vd_lavc.c` select path). No
  `refine_hwframes` is registered for VAAPI.
- VO device sharing through `video/hwdec.c` plus `video/hwdec.h`
  (`mp_hwdec_ctx`, `hwdec_devices_*`). Direct (non-copying) VAAPI reuses
  the VO-owned `AVHWDeviceContext` matched by image format and device
  type (`vd_lavc.c:hwdec_create_dev` direct branch).

Zero-copy mapping lives in `video/out/hwdec/hwdec_vaapi.c` (635 lines):

- `mapper_init` (`:262-...`): re-describes the frame (`dst_params.imgfmt
  = src_params.hw_subfmt`), resolves the render description, inits the
  shared `dmabuf_interop` helper, and rejects unsupported VA image
  formats.
- `mapper_map` (`:300-...`): `vaExportSurfaceHandle` with
  `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2` plus read-only and
  separate-layers flags (`:310`), then `vaSyncSurface`, then copies the
  result into an `AVDRMFrameDescriptor` for the dmabuf interop layer.
- Download helpers at `:472` (`vaExportSurfaceHandle` for the copy
  path) and `:524` (`av_hwframe_transfer_get_formats` probe).
- Driver registration at `:621-635`: name `vaapi`, `IMGFMT_VAAPI`,
  `AV_HWDEVICE_TYPE_VAAPI`.

The legacy presentation driver `video/out/vo_vaapi.c` owns the
derive-vs-get download pattern Avio copies: `va_surface_image_alloc`
(`:255-289`) tries `vaDeriveImage` first (`:265-280`), checks fourcc
and dims, destroys on mismatch, and falls back to `vaCreateImage` plus
`vaGetImage` (`:281-289`).

Link membership: all of the above compiles into libmpv through the
shared sources list. Avio stance per `docs/25`: PORT the `vd_lavc.c`
recipes and the export sequence, never the VO file. `vo_vaapi.c` is a
player-side presentation driver (OUT as a driver, oracle as a
sequence). The dmabuf interop helpers (`dmabuf_interop_pl.c`,
`dmabuf_interop.h`, both present) are REF for the import shape.

### 1b. FFmpeg side

- Type: `AV_HWDEVICE_TYPE_VAAPI` (`hwcontext.h:31`).
- Device context: `AVVAAPIDeviceContext` (`hwcontext_vaapi.h:68-81`).
  The caller fills `display`. `av_hwdevice_ctx_init` fills
  `driver_quirks` from its known-driver table. The wrap shape (caller
  display plus init) mirrors what mpv's `va_create_standalone` feeds it.
- Pixel format: `AV_PIX_FMT_VAAPI` (`pixfmt.h:126`).
- Surface identity: the decoded `VASurfaceID` travels in the frame's
  `data[3]`. This is an mpv-usage plus Avio-code fact
  (`hwdec_vaapi.c` reads it through `va_surface_id()`, Avio reads
  `frame.data[3]` in `decoder.rs`). The installed headers state the
  device and pool structs, not the `data[3]` slot. Do not cite headers
  for the slot.
- Download backend: `vaapi_transfer_data_from` in
  `libavutil/hwcontext_vaapi.c` (source not installed here, only
  headers, so cite it as the mpv-referenced behavior, not as quoted
  source). It picks derive vs get per driver, which is why Avio replays
  the same choice in §1c.

### 1c. Avio side

Real end to end, Tier-0 plus Tier-1:

- Kind: `HwAccelKind::Vaapi` (`decode/src/lib.rs:107-109`).
- Device: `HwDeviceCtx::create` (`decode/src/hw_accel.rs:233-375`).
  VAAPI passes `/dev/dri/renderD128` by default (`:280-283`) into
  `av_hwdevice_ctx_create` (`:342-350`). It also opens its own DRM
  render-node fd (`:300-335`) and lends it read-only to interop through
  `drm_fd()` (`:485-488`) for `vaGetDisplayDRM` plus export.
- Negotiation: `get_format_vaapi`
  (`decode/src/decoder.rs:209-278`). Scans the offer list for
  `AV_PIX_FMT_VAAPI`, sizes the pool with
  `avcodec_get_hw_frames_parameters`, grows `initial_pool_size` by 5,
  inits with `av_hwframe_ctx_init`, and hands ownership to `avctx`.
  Installed per kind by `get_format_callback_for` (`decoder.rs:657-660`)
  at codec open (`:940`).
- Extraction: `extract_surface_handle` reads `frame.data[3]` as the
  surface id and pairs it with the owned DRM fd
  (`decoder.rs:~1196-1212`). Handle: `HwSurfaceHandle::Vaapi`
  (`decode/src/hw_frame.rs:28-33`).
- Tier-0: `import_vaapi_to_vulkan` (`interop/src/linux_vaapi_vulkan.rs:251`).
  Five documented steps in the module header (`:1-33`): export via
  `vaExportSurfaceHandle`, `vkCreateImage` with dma-buf plus explicit
  modifier info, memory requirements, `vkAllocateMemory` with fd import,
  `vkBindImageMemory2` with per-plane binds. NV12/P010-only format gate
  (`drm_fourcc_to_vk_format`, `:222-...`). Feature stub at `:542-551`
  fails closed without the feature.
- Tier-1: `readback_vaapi_to_cpu` (`:799-810`, body
  `readback_vaapi_with_source` at `:760-...`). Replays the
  `vo_vaapi.c:258-335` shape: `vaSyncSurface`, `vaDeriveImage` with
  fourcc plus dims check, `vaQueryImageFormats` plus `vaCreateImage`
  plus `vaGetImage` fallback, NV12/P010 gate, map plus strided copy
  plus unmap plus destroy. It calls libva directly instead of
  `av_hwframe_transfer_data` because the live `AVFrame` stays behind
  decode's private `AvFrameGuard` (`decoder.rs:155`) and decode is
  read-only for this arm. The module header (`:569-575`) records the
  swap condition: if decode ever exposes the source frame, the download
  body changes and the signature stays.
- Dispatch: `render_frame` routes `Vaapi` handles to `render_vaapi`
  (`ffi/src/playback.rs:425-426`). `render_vaapi` (`:466-...`) tries
  the import and falls back per frame to readback plus
  `render_software_upload` (`render/src/pipeline.rs:589-593`).

Still stub or absent on this row: the `is_emulated` vendor-string guard
(no VDPAU-backend rejection), the `hwdec_extra_frames` option and the
`vo_get_num_frame_refs` pool growth, cached frames-context reuse across
reconfigs, and HDR metadata beyond the tier-independent
`ColorMetadata` carrier.

## 2. VDPAU (life and death status)

Verdict: alive in the mpv tree, GL-gated and X11-bound, with no Vulkan
path. Absent in Avio.

### 2a. mpv side

mpv still carries the full stack. No deprecation marker was found in
the tree (grep for `deprecat` across `video/vdpau*`,
`video/out/vo_vdpau.c`, `video/out/opengl/hwdec_vdpau.c` returns
nothing). Build shape (`meson.build:1530-1546`): the `vdpau` option
pulls in `video/filter/vf_vdpaupp.c`, `video/out/vo_vdpau.c`,
`video/vdpau.c`, and `video/vdpau_mixer.c`. The GL mapper
`video/out/opengl/hwdec_vdpau.c` compiles only with `vdpau-gl-x11`.

- Decode: generic path only. VDPAU appears in `vd_lavc.c` solely as
  autoprobe names `vdpau` (non-whitelisted, `:278`) and `vdpau-copy`
  (whitelisted, `:287`). Enumeration comes from the decoder's own
  `AVCodecHWConfig`, same as every other API.
- Device: `hwcontext_fns_vdpau` in `video/vdpau.c:582-585` with
  `create_dev = vdpau_create_standalone` and `is_emulated`. Standalone
  creation opens an X11 display (`vdpau_create_standalone` at
  `video/vdpau.c:562-...`, `XInitThreads` first). The emulation check
  (`:553-560`) delegates to `mp_vdpau_guess_if_emulated`.
- Mapping: `video/out/opengl/hwdec_vdpau.c` only. `mapper_init`
  (`:134-...`), `mapper_map` (`:192-...`), driver struct at `:238-252`
  with name `vdpau-gl`, `IMGFMT_VDPAU`, `AV_HWDEVICE_TYPE_VDPAU`. There
  is no Vulkan or dmabuf mapper for VDPAU anywhere in the tree.
- Presentation: `video/out/vo_vdpau.c` (player VO driver) and the
  post-processing filter `video/filter/vf_vdpaupp.c`.

The `gpu/hwdec.h` comment "working around the vdpau vs. vaapi mess"
(`struct ra_hwdec.probing`) plus the VAAPI `is_emulated` string check
(§1a) are the two tree witnesses that VDPAU-shipped-as-VAAPI exists in
the wild. That mess is exactly what Avio avoids by not shipping VDPAU.

Link membership: links into libmpv when the option is on. Avio stance:
OUT in full. No port, no reference dependency, no option.

### 2b. FFmpeg side

- Type: `AV_HWDEVICE_TYPE_VDPAU` (`hwcontext.h:29`).
- Device context: `AVVDPAUDeviceContext`
  (`hwcontext_vdpau.h:35-38`).
- Pixel format: `AV_PIX_FMT_VDPAU` (`pixfmt.h:194`). The header documents
  the payload inline: `data[3]` holds the `VdpVideoSurface`. This is the
  one HW payload slot stated in header text rather than inferred from
  usage.

### 2c. Avio side

Nothing. No `HwAccelKind` variant (`decode/src/lib.rs:107-118` has five:
Vaapi, Nvdec, VideoToolbox, D3d11va, Software). No `HwSurfaceHandle`
variant (`decode/src/hw_frame.rs:20-60`). No `get_format` arm
(`decoder.rs:657-660`). No interop module, no dispatch arm
(`ffi/src/playback.rs:404-...`). A VDPAU frame reaching dispatch can
only land in the terminal `unsupported surface type` error. Gap-table
row §6 records this as deliberate absence, pending a user decision that
has not been asked for.

## 3. CUDA and NVDEC

Name discipline first. FFmpeg's device type is `CUDA`. mpv renames the
hwaccel display name to `nvdec` when the decoder is not a wrapper
(`vd_lavc.c` hwaccel enumeration). The full decoder family (`cuvid`)
is a separate path mpv also enumerates. Avio follows the hwaccel side:
`HwAccelKind::Nvdec` maps to `AV_HWDEVICE_TYPE_CUDA`
(`decode/src/hw_accel.rs:249-251`).

### 3a. mpv side

- Autoprobe names `nvdec` (whitelisted) and `nvdec-copy` (whitelisted)
  at `vd_lavc.c:276` and `:284`.
- Device: `hwcontext_fns_cuda` in `video/cuda.c:41-44` with only
  `create_dev = cuda_create_standalone`. Standalone creation passes the
  `cuda_device` index option (or nothing) into
  `av_hwdevice_ctx_create`. No `refine_hwframes`, no `is_emulated`.
- Copy discipline: `video/out/hwdec/hwdec_cuda.c`. `mapper_init`
  (`:168-...`) pushes the display CUDA context and runs the per-plane
  `ext_init`. `mapper_map` (`:230-284`) builds a `CUDA_MEMCPY2D` per
  plane from `mapper->src->planes[n]` plus `stride[n]` (`:250-251`)
  and runs `cuMemcpy2DAsync` device-to-array (`:260`), bracketed by
  optional `ext_wait` and `ext_signal`, with a full stream sync when
  `do_full_sync` is set. The source image is unreffed on every path
  because the copy owns the bytes afterward.
- Vulkan fast path: `video/out/hwdec/hwdec_cuda_vk.c`.
  `cuda_ext_vk_init` (`:49-...`) reverses the intuitive direction.
  Vulkan allocates an exportable image, CUDA imports the exported fd
  (`cuImportExternalMemory`, `:108`), maps per-plane arrays
  (`cuExternalMemoryGetMappedMipmappedArray`, `:140`), and copies
  device to array. Registered as `ext_init` at `:348`. A GL sibling
  (`video/out/hwdec/hwdec_cuda_gl.c`) exists for the GL renderer.
  One Avio module-header line points at `video/out/vulkan/utils.c`
  for these helpers. That file holds no CUDA references (checked with
  grep). The helpers live in `video/out/hwdec/hwdec_cuda_vk.c`.
  Recorded as doc drift, not engine behavior.
- Frame shape: `video/mp_image.c:1105-1108` copies `data[]` plus
  `linesize[]` verbatim into planes plus strides, which is why the
  CUDA mapper reads device pointers through the same fields.

Link membership: links into libmpv under `cuda-hwaccel`
(`meson.build:1394-1403`) and `cuda-interop` (`:1406-1415`, GL plus
Vulkan arms). Avio stance: PORT the copy discipline and the reversed
import direction, REF the loader contract (`hwdec_cuda.h` plus the
ffnvcodec dynamic loader: push, pop, async copy, stream sync, error
name and string).

### 3b. FFmpeg side

- Type: `AV_HWDEVICE_TYPE_CUDA` (`hwcontext.h:30`).
- Device context: `AVCUDADeviceContext` (`hwcontext_cuda.h:42-...`)
  with `cuda_ctx`, `stream`, and an internal pointer. Frames context
  `hwctx` is unused.
- Pixel format: `AV_PIX_FMT_CUDA` (`pixfmt.h:260`). Payload documented
  in header text: entries hold `CUdeviceptr` values exactly as for
  system memory frames (`pixfmt.h:256-259`).

### 3c. Avio side

Decode real, Tier-0 import partial, Tier-1 readback implemented:

- Device: `HwAccelKind::Nvdec` takes the generic
  `av_hwdevice_ctx_create` path with an empty device string
  (`decode/src/hw_accel.rs:249-251`, `:280-298`), so FFmpeg picks the
  device. This matches mpv's standalone shape minus the device-index
  option.
- Negotiation: `get_format_cuda` (`decode/src/decoder.rs:573-...`)
  uses the shared generic arm: offer scan (`offer_contains`), generic
  frames setup (`setup_generic_hw_frames`, no refine, shared pool
  formula), loud fallback through the `hwdec_failed` flag. Dispatch at
  `:657-660`, install at `:940`.
- Extraction: the CUDA arm of `extract_surface_handle`
  (`decoder.rs:~1214-1235`) reads luma `data[0]` through
  `nvdec_handle_from_frame`, fails closed on a null pointer, and
  refuses to fall through to software (device pointers must never be
  read as CPU planes). Handle: `HwSurfaceHandle::Nvdec`
  (`decode/src/hw_frame.rs:35`). Remaining copy inputs (chroma
  pointer, pitches, sw format, CUDA context) travel in
  `NvdecFrameLayout` (`hw_frame.rs:83-...`, built by
  `HwFrame::nvdec_layout`).
- Tier-0: two entries. `import_nvdec_to_vulkan` (`interop/src/linux_nvdec_vulkan.rs:44-70`)
  checks the handle and dims, then fails closed and names
  `import_nvdec_to_vulkan_with_layout`. The `with_layout` core
  (`:441-...`) replays the reversed mpv direction: exportable Vulkan
  image with linear modifier and explicit layouts, fd export plus dup
  (CUDA consumes the dup), `cuImportExternalMemory`, mapped-array
  level read, sync device-to-array copy, destroy external memory,
  pop on every path. Non-feature stub at `:673-...` returns
  `NotBuilt`.
- Tier-1: `readback_nvdec_to_cpu_with_layout` plus
  `readback_nvdec_to_cpu` (`:1049-1098`, core
  `readback_nvdec_with_source` at `:991-...`). Sync `cuMemcpy2D` per
  plane (mpv uses async plus stream sync, noted as a later
  optimisation in the module header). CUDA symbols resolve at runtime
  through `dlopen("libcuda.so.1")`, so the build never needs a driver.
  Pure gates first: even nonzero dims (`validate_nvdec_dims`),
  NV12/P010 only (`nvdec_pix_fmt_gate`), nonzero pointers, `Some`
  CUDA context or fail closed.
- Dispatch: `render_frame` routes `Nvdec` handles to `render_nvdec`
  (`ffi/src/playback.rs:435-440`). `render_nvdec` (`:551-616`)
  documents the Tier-1 middle slot and ends in the shared
  `render_software_upload` tail.

Still stub or absent: the single-arg Tier-0 import (fails closed by
design until decode extends the handle), the async copy variant,
pool-pressure handling for `UNSAFE_OUTPUT`, the `cuda_device` index
option, and any GL consumer.

## 4. DRM-PRIME export

DRM-PRIME plays two roles in mpv and one in Avio. Keep them apart.

### 4a. mpv side

Role one, decode method. Autoprobe names `drm` (whitelisted) and
`drm-copy` (whitelisted) at `vd_lavc.c:279` and `:288`.
`hwcontext_fns_drmprime` in `video/drmprime.c:40-43` creates the device
from the `drm_opts.device_path` option defaulting to
`/dev/dri/renderD128`. This is real decode (notably Raspberry Pi),
producing `AV_PIX_FMT_DRM_PRIME` frames.

Role two, zero-copy mapper. `video/out/hwdec/hwdec_drmprime.c`
(320 lines). `mapper_init` (`:191-...`) re-describes the frame from
`hw_subfmt` (with an `rpi4_8` and `rpi4_10` string match folded to
NV12) and inits the shared dmabuf interop. `mapper_map` (`:233-...`)
reads the `AVDRMFrameDescriptor` from `mapper->src->planes[0]`, dups
every fd so the frame cannot vanish mid-map, and copies layers plus
objects field by field. Driver struct at `:306-320`: name `drmprime`,
`IMGFMT_DRMPRIME`, `AV_HWDEVICE_TYPE_DRM`. An overlay variant
(`video/out/hwdec/hwdec_drmprime_overlay.c`, present in the tree)
serves the overlay path. DRM platform code (`video/out/drm_common.c`,
`drm_atomic.c`, `drm_prime.c`, `vo_drm.c`) is player-side presentation.

Link membership: links into libmpv under the `drm` feature
(`meson.build:997-1009`). Avio stance: PORT the descriptor-copy
discipline, OUT the overlay driver and the DRM presenter.

### 4b. FFmpeg side

- Type: `AV_HWDEVICE_TYPE_DRM` (`hwcontext.h:36`).
- Descriptor: `AVDRMFrameDescriptor` (`hwcontext_drm.h:133-150`) with
  `nb_objects`, `objects[]`, `nb_layers`, `layers[]`, sized for direct
  EGL dmabuf import with modifiers. Same struct is the
  `AV_PIX_FMT_DRM_PRIME` frame payload (`pixfmt.h:351`).

### 4c. Avio side

No DRM decode method and no DRM handle variant. The DRM-PRIME shapes
appear only as vendored FFI inside the VAAPI Tier-0 path:
`VADRMPRIMEObjectDescriptor`, `VADRMPRIMELayerDescriptor`, and
`VADRMPRIMESurfaceDescriptor`
(`interop/src/linux_vaapi_vulkan.rs:63-104`), populated from
`vaExportSurfaceHandle` (`:302-...`). Avio never opens an
`AV_HWDEVICE_TYPE_DRM` device and never emits
`AV_PIX_FMT_DRM_PRIME`. VAAPI covers the Intel and AMD role that
mpv's `drm` method covers on Pi. Gap-table row in §6.

## 5. Vulkan video decode (vk-video)

### 5a. mpv side

Vulkan decode exists but its device story runs opposite to every other
API. Autoprobe names `vulkan` (non-whitelisted) and `vulkan-copy`
(non-whitelisted) at `vd_lavc.c:273` and `:281`. Then the trail goes
cold in `video/`: the `hwcontext_fns[]` table in `video/hwdec.c` has
no Vulkan entry (entries: cuda, d3d11, dxva2, drmprime, vaapi, vdpau).
There is no `create_dev` for Vulkan because the device already exists.
`video/out/hwdec/hwdec_vulkan.c` `vulkan_init` (`:55-212`) requires a
libplacebo Vulkan render context (`ra_vk_ctx_get`), borrows its
instance, physical device, logical device, features, and extensions
into an `AVVulkanDeviceContext`, discovers the video-decode queue
family (`:77-...`), inits with `av_hwdevice_ctx_init` (`:189-191`),
and registers an `IMGFMT_VULKAN` device (`:197-205`). The decoder
runs on the renderer's device, not on a decoder-owned one.

Mapping discipline (`hwdec_vulkan.c:221-...`):

- `mapper_init` (`:221-...`): re-describe from `hw_subfmt`, resolve
  the render description.
- `mapper_begin_access` (`:245-...`): `lock_frame` on the frames
  context, then hand each plane to libplacebo with release parameters
  (layout, queue family, semaphore plus value). The FFmpeg frame lock
  stays held across command submission.
- `mapper_end_access`: `pl_vulkan_hold_ex` per plane to take the frame
  back and record layout plus semaphore state, bump sem values, then
  `unlock_frame`.
- `mapper_map` (`:319-...`): reads `AVHWFramesContext.hwctx` and the
  `AVVkFrame` from `planes[0]`, wraps through libplacebo.
- Driver struct at `:400-416`: name `vulkan`, `IMGFMT_VULKAN`,
  `AV_HWDEVICE_TYPE_VULKAN`, with the full begin and end access pair.
  It is the only mapper with access callbacks.

Threading footnote: `vd_lavc.c` forces single-threaded decode for
Vulkan before libavcodec 62.11.100 (threads assignment near `:810`).
A Vulkan decode consumer inherits that constraint on older FFmpeg.

Link membership: links into libmpv under the `vulkan` feature
(`meson.build:1339-1349`, needs libplacebo with Vulkan plus Vulkan
headers). Avio stance: REF. The lock and hold discipline is the fact
to keep. No port exists yet.

### 5b. FFmpeg side

- Type: `AV_HWDEVICE_TYPE_VULKAN` (`hwcontext.h:39`).
- Frames context: `AVVulkanFramesContext`
  (`hwcontext_vulkan.h:213-294`) with `lock_frame` (`:288`) and
  `unlock_frame` (`:293`). Frame handle: `AVVkFrame` (forward at
  `:31`, flags at `:208`).
- Pixel format: `AV_PIX_FMT_VULKAN` (`pixfmt.h:379`).

### 5c. Avio side

Absent. No Vulkan device creation for decode (the Vulkan crate owns
the render device only). No `get_format` arm for
`AV_PIX_FMT_VULKAN` (`decoder.rs:657-660` lists four arms plus the
Software-shared VAAPI arm). No `HwSurfaceHandle` variant
(`hw_frame.rs:20-60`). No dispatch arm. The vk-video row is the only
Linux row in the `docs/01` §5 matrix with zero Avio code behind it.
Gap-table row in §6.

## 6. Avio-gap table (Linux rows)

Status words: REAL means code exists and has a headless or compile
check behind it. PARTIAL means the entry runs but fails closed on this
box or needs a caller Extension. STUB means it returns an error today.
ABSENT means no code. File references are the state at `0a55177`.

| Stage | VAAPI | NVDEC / CUDA | VDPAU | DRM-PRIME decode | vk-video decode |
|---|---|---|---|---|---|
| Device create | REAL (`hw_accel.rs:233-375`, own DRM fd) | REAL, no index opt (`hw_accel.rs:249-251`) | ABSENT | ABSENT | ABSENT |
| `get_format` arm | REAL (`decoder.rs:209-278`) | REAL (`decoder.rs:573-...`) | ABSENT | ABSENT | ABSENT |
| Surface handle | REAL (`hw_frame.rs:28-33`, `data[3]`) | REAL luma only (`hw_frame.rs:35`, layout struct separate) | ABSENT | ABSENT | ABSENT |
| Tier-0 import | REAL (`linux_vaapi_vulkan.rs:251-...`) | PARTIAL (`with_layout` core REAL at `:441-...`, single-arg STUB at `:44-70`) | ABSENT | ABSENT (shapes vendored for VAAPI export only) | ABSENT |
| Tier-1 readback | REAL libva-direct (`:799-810`) | REAL with layout (`:1049-1098`, dlopen CUDA) | ABSENT | ABSENT | ABSENT |
| Dispatch | REAL (`playback.rs:425-426`, `:466-...`) | REAL (`playback.rs:435-440`, `:551-616`) | Terminal error only | Terminal error only | Terminal error only |
| Emulation guard | ABSENT (no vendor-string check) | N/A (FFmpeg has none either) | N/A | N/A | N/A |
| Pool extras | Flat +5 (no VO-held formula) | Shared formula (no `UNSAFE_OUTPUT` note) | N/A | N/A | N/A |

Cross-cutting notes:

- `decode/AGENTS.md` says "`get_format` matches VAAPI only". The code
  now holds four arms (VAAPI, D3D11VA, CUDA, VideoToolbox at
  `decoder.rs:657-660`). The AGENTS line is stale. Flagged for the
  decode owner, not edited here (read-only for this wave).
- The NVDEC module header cites `video/out/vulkan/utils.c` for the
  CUDA interop helpers. Grep finds no CUDA references in that file.
  The helpers live in `video/out/hwdec/hwdec_cuda_vk.c`
  (`cuda_ext_vk_init`, `:49-...`). Flagged as doc drift.
- `CpuFrame` is the single Tier-1 and Tier-2 carrier
  (`decode/src/hw_frame.rs:318-...`, NV12 value 23, P010 value 158,
  pinned against the linked FFmpeg by test). No second carrier exists.
- The shared upload tail `render_software_upload`
  (`render/src/pipeline.rs:589-593`) serves Tier-1 and Tier-2 on every
  row. Tier selection at open time plus per-frame Tier-0 to Tier-1
  fallback in dispatch follow `docs/14` steps 3 to 4, still pending as
  designed there.

## 7. Box-gated unknowns (no GPU here, no claims)

This VM has no GPU, no display, and no lavapipe ICD. The following
got as far as compile-link level or pure-gate level only, never
against a driver:

- Whether `vaExportSurfaceHandle` on real Intel and AMD drivers emits
  one fd or two, and which modifiers appear. The import path handles
  per-object fds with explicit modifiers. Opaque-tiling drivers would
  need proof.
- Whether `vaDeriveImage` succeeds on target drivers or the
  create-plus-get fallback does the real work. Both arms exist. No
  measurement picks one.
- CUDA copy throughput (sync vs async) and the `UNSAFE_OUTPUT` pool
  pressure on long GOPs. The v1 sync copy is correct by construction.
  Speed is unmeasured.
- Vulkan decode queue presence on target hardware, and the
  lock-plus-hold interop with Avio's render device. Zero code, zero
  proof.
- VDPAU behavior on Nouveau or old NVIDIA stacks. No code, and this
  box cannot run it anyway.
- Upstream mpv maintenance posture toward VDPAU past `c3ac7f3`
  (whether removal is planned). The tree at the pin carries it with no
  deprecation marker. Anything beyond the pin is unchecked.

## 8. Check log

- Worktree `../avio-hwdec-linux` on branch `agent/hwdec-linux` at
  `0a55177`. Output file is the only addition. `git status` must list
  exactly one new file before commit. No code files touched.
- mpv paths checked by grep or read: `video/decode/vd_lavc.c`
  (negotiation, autoprobe, device, `get_format`, pool),
  `video/hwdec.h` plus `video/hwdec.c` (device registry, six-entry
  `hwcontext_fns` table with no Vulkan member), `video/vaapi.c`,
  `video/vdpau.c`, `video/cuda.c`, `video/drmprime.c` (per-type
  create plus guards), `video/out/gpu/hwdec.h` plus `video/out/gpu/hwdec.c`
  (mapper driver table and loader), `video/out/hwdec/hwdec_vaapi.c`,
  `hwdec_cuda.c`, `hwdec_cuda_gl.c`, `hwdec_cuda_vk.c`,
  `hwdec_drmprime.c`, `hwdec_drmprime_overlay.c`, `hwdec_vulkan.c`,
  `video/out/opengl/hwdec_vdpau.c`, `video/out/vo_gpu_next.c`
  (`map_frame` `:979-1113`, acquire `:840-848`, `.map` plus `.unmap`
  registration `:1428-1429`), `video/out/vo_vaapi.c`
  (`:255-289`), `video/mp_image.c` (`:1105-1108`),
  `meson.build` (`:1339-1349`, `:1394-1415`, `:1480-1501`,
  `:1530-1546`, `:1836`, `:1888`). Negative results:
  `video/decode/` holds only `vd_lavc.c` (no per-API decode files),
  no Vulkan member in `hwcontext_fns[]`, no CUDA text in
  `video/out/vulkan/utils.c`, no deprecation text for VDPAU.
- FFmpeg symbols checked in the installed 7.1 headers:
  `hwcontext.h` (device enum, both context structs, alloc, init,
  create, transfer pair), `hwcontext_vaapi.h:68-81`,
  `hwcontext_cuda.h:42-...`, `hwcontext_drm.h:133-150`,
  `hwcontext_vdpau.h:35-38`, `hwcontext_vulkan.h:31`, `:213-294`,
  `pixfmt.h:126`, `:194`, `:256-260`, `:351`, `:379`,
  `codec.h:313-376`, `avcodec.h:793`, `:1450-1514`, `:2604`, `:2699`.
  `libavcodec/hwaccel.h` does not exist in 7.1. Config lives in
  `codec.h`.
- Avio paths checked by read: `decode/src/hw_accel.rs`,
  `decode/src/hw_frame.rs`, `decode/src/decoder.rs`,
  `decode/src/lib.rs:107-118`, `interop/src/linux_vaapi_vulkan.rs`,
  `interop/src/linux_nvdec_vulkan.rs`, `ffi/src/playback.rs`,
  `render/src/pipeline.rs:589-593`.
- Lint: `python3 scripts/ste-lint.py` outcome reported at commit
  time below. Prose avoids semicolons, the listed phrasal verbs, and
  the listed marketing adjectives. Advisory findings (if any) are
  left as written where the actor is genuinely the code or the
  header.
