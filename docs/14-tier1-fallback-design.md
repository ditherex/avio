# Tier-1 Fallback Design — HW Decode → Readback → Upload

Design doc for the Tier-1 fallback arm: when Tier-0 zero-copy import fails
(or the platform pair has no zero-copy path yet), download the decoded HW
surface to CPU bytes and re-upload them into the render pipeline. Per the
2026-10 ecosystem entry in `04-decisions.md`, Tier 1 is the
highest-robustness-per-effort fallback: headless-doable, one arm per
`interop/` row, with Tier 2 (SW decode → upload) below it and Tier 3
(`softbuffer` CPU present) as last resort.

Reference: `../mpv/` is the authoritative model throughout, plus the
Tier-0 pattern we mirror: `interop/src/linux_vaapi_vulkan.rs`
(`import_vaapi_to_vulkan`, 488 lines).

---

## 1. Guiding principle (same as Tier 0)

Own the plumbing, reuse the correctness. The download APIs
(`av_hwframe_transfer_data`, `ID3D11DeviceContext::Map`,
`CVPixelBufferLockBaseAddress`, `cuMemcpy2D`) and the upload API
(`pl_tex_upload`) already encode the hard-won layout/sync knowledge — as
with libplacebo for colour, re-deriving them would be effort with no
differentiation payoff (`01-master-plan.md` §9). What we own is the
*integration*: one readback function per interop row with a common CPU-byte
carrier, one shared upload entry point in `render/`, and a probing order
that selects the tier at runtime.

There is no cross-platform readback abstraction: each (decode surface ×
GPU backend) row gets its own arm, exactly like Tier 0 (`01-master-plan.md`
principle #3). The arms converge on one CPU-frame type (§5).

## 2. The mpv model

mpv separates *mapping* (zero-copy hwdec) from *software upload*, with an
automatic fallthrough between them:

| piece | file | role |
|-------|------|------|
| `map_frame` / `unmap_frame` | `video/out/vo_gpu_next.c:979-1113` | try the `ra_hwdec` mapper first; `dst_params` re-describes the frame when mapping succeeds |
| `.map` / `.unmap` vtable | `video/out/vo_gpu_next.c:1428-1429` | per-hwdec mapper registration (`hwdec_acquire` path) |
| `pl_tex_upload` (OSD path) | `video/out/vo_gpu_next.c:353` | CPU-bytes → `pl_tex` upload pattern: `host_writable` tex + `pl_tex_transfer_params{ptr, row_pitch}` |
| `pl_tex_download` | `video/out/vo_gpu_next.c:2099` | the reverse direction (screenshot path); proves the transfer-param shape |
| VAAPI hwdec mapper | `video/out/hwdec/hwdec_vaapi.c` (+ `video/out/hwdec/hwdec_drmprime.c`) | DRM-PRIME export for the Tier-0 path; download falls through to software upload |
| D3D11 staging + Map | `video/out/d3d11/hwdec_dxva2dxgi.c:212,227,334` | 16×16 staging texture probe, `CopySubresourceRegion` → `ID3D11DeviceContext_Map` ("should block until the [copy] completes", `:332-334`) |
| CUDA device→host copy | `video/out/hwdec/hwdec_cuda.c:260` | `cuMemcpy2DAsync` — the NVDEC download primitive |
| VideoToolbox interop | `video/out/hwdec/hwdec_vt.c` | `CVPixelBuffer`-backed hwdec; CPU access is `CVPixelBufferLock` + base address (Apple API contract) |

Key lifecycle fact the design must mirror: mpv's `map_frame` tries the
hwdec mapper and, when there is no mapper (`!fp->hwdec`), falls through to
the plain software-upload path with the *same* `pl_frame` construction —
colour metadata handling is identical either way. Our Tier 1 does the same:
readback failure degrades to Tier 2 (SW decode), never to a dropped frame,
and `ColorMetadata` flows unchanged through all three tiers
(`decode/src/hw_frame.rs` — colour extraction is tier-independent).

## 3. Where it lives in our architecture

```
decode thread (owns FFmpeg demux)          render thread (owns GPU + libplacebo)
┌─────────────────────────────┐            ┌───────────────────────────────────┐
│ VideoDecoder → HwFrame       │            │ Tier-0: import_*_to_* (zero-copy) │
│  (Vaapi / D3d11va /          │  channel → │ Tier-1: readback_* → CpuFrame     │
│   VideoToolbox / Nvdec)      │            │         → upload_software → pl_tex│
│                              │            │ Tier-2: HwFrame::Software ──┘     │
│                              │            │   (same upload entry point)       │
│ Tier select happens at       │            │ render(input, output, params)     │
│ open_video_decoder time      │            │ (unchanged downstream)            │
│ (ffi/src/lib.rs:417)         │            │                                   │
└─────────────────────────────┘            └───────────────────────────────────┘
```

- **Decode side:** unchanged. The decoder still emits `HwFrame` with a
  platform `HwSurfaceHandle`; the render-thread dispatcher
  (`ffi/src/playback.rs:270` `render_frame`) gains a Tier-1 branch per
  surface type. Probing (§7) decides *which decoder* to open; the
  per-frame Tier-1 branch decides *how to get bytes out* when Tier-0
  import fails on an already-open HW decoder.
- **Render side:** the render thread owns every GPU object — the same
  single-owner rule that already puts all libplacebo objects there.
  Readback (Map/lock/copy — all blocking) and upload both execute on the
  render thread, so no new thread or queue is introduced. The existing
  `render(input, output, params)` downstream path is untouched: Tier 1
  only changes *how the input `pl_tex` gets populated* (§6).
- **Dispatch shape (mirrors Tier 0):** each row module gains one
  function next to its `import_*`:

  ```
  interop/src/linux_vaapi_vulkan.rs:    readback_vaapi_to_cpu(frame)      -> Result<CpuFrame, InteropError>
  interop/src/windows_d3d11va_d3d.rs:   readback_d3d11va_to_cpu(frame)    -> Result<CpuFrame, InteropError>
  interop/src/windows_d3d11va_vulkan.rs:(shares the D3D11VA readback; upload targets Vulkan)
  interop/src/macos_videotoolbox_metal.rs: readback_videotoolbox_to_cpu(frame) -> Result<CpuFrame, InteropError>
  interop/src/linux_nvdec_vulkan.rs:    readback_nvdec_to_cpu(frame)      -> Result<CpuFrame, InteropError>
  render/src/pipeline.rs:               upload_software(frame: &CpuFrame) -> Result<RenderOutput, RenderError>
  ```

## 4. Per-row fallback arms

Each arm returns owned CPU bytes (`CpuFrame`, §5) and maps its native
errors into the existing `InteropError` variants (`VaapiExport`,
`D3dShare`, `IoSurface`, `VkExternalMemory`, `UnsupportedFormat`,
`Other`). No new error enum is needed.

### 4a. VAAPI → CPU (Linux)

Two mechanisms, in preference order:

1. **`av_hwframe_transfer_data` (preferred).** FFmpeg's generic
   HW→SW download: allocate a destination `AVFrame` with the software
   pixel format (`AV_PIX_FMT_NV12` / `P010`), call
   `av_hwframe_transfer_data(dst, src, 0)`. FFmpeg's VAAPI backend
   (`libavutil/hwcontext_vaapi.c:vaapi_transfer_data_from`) picks
   `vaDeriveImage` vs `vaGetImage` internally per driver. This is the
   portable choice — it survives driver quirks (old iGPUs, `vaDeriveImage`
   failures) that a hand-rolled export path would not. mpv's own VAAPI
   download path goes through the same libavutil backend.
2. **DRM-PRIME mmap (documented alternative, not v1).** `vaExportSurfaceHandle`
   (same call Tier 0 uses, `linux_vaapi_vulkan.rs:219-226`) + `mmap` the
   exported GEM BO fd directly. Avoids a copy but reintroduces
   per-driver modifier/tiling handling on the CPU side — exactly the
   complexity Tier 0 already owns on the GPU side. Revisit only if
   `av_hwframe_transfer_data` proves measurably slower on a target
   device; the arm's return type (`CpuFrame`) is identical either way.

Source format gate: accept NV12 and P010 only
(`drm_fourcc_to_vk_format` in `linux_vaapi_vulkan.rs:138` already encodes
this allowlist); anything else is `InteropError::UnsupportedFormat` and
the prober falls to Tier 2.

### 4b. D3D11VA → CPU (Windows)

The mpv pattern verbatim (`video/out/d3d11/hwdec_dxva2dxgi.c:212-337`):

1. Create a `D3D11_USAGE_STAGING` texture with `D3D11_CPU_ACCESS_READ`,
   sized to the frame (mpv probes a 16×16 staging texture first to dodge
   driver bugs — copy that probe).
2. `ID3D11DeviceContext::CopySubresourceRegion` decoder texture →
   staging (subresource-aware: `HwSurfaceHandle::D3d11va.subresource`).
3. `ID3D11DeviceContext::Map` the staging texture with
   `D3D11_MAP_READ` — this blocks until the copy completes (mpv `:332-334`),
   so no explicit fence is needed on this row (§8).
4. Copy out `RowPitch`-strided rows into the owned `CpuFrame` buffer,
   then `Unmap`. Never hand the mapped pointer upstream: the staging
   texture is released on the render thread before upload begins.

D3D12 consumers (`windows_d3d11va_d3d` D3D12 promotion): read back
through the D3D11 staging texture, then upload into the D3D12 path —
do not build a D3D12 readback heap in v1.

### 4c. VideoToolbox → CPU (macOS)

1. `CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly)`
   — blocks until the decode work completes; this is the entire sync
   story on this row (§8).
2. `CVPixelBufferGetBaseAddressOfPlane(0/1)` + `GetBytesPerRowOfPlane`
   for the two NV12 planes (VideoToolbox vends NV12
   `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange` for H.264/H.265;
   P010 `kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange` for 10-bit —
   gate both, reject the rest as `UnsupportedFormat`).
3. `memcpy` both planes into the owned buffer, then
   `CVPixelBufferUnlockBaseAddress`. The lock is held for the minimum
   window (copy, not upload).

### 4d. NVDEC → CPU (Linux)

`cuMemcpy2D` (device→host) per plane from the `CUdeviceptr` in
`HwSurfaceHandle::Nvdec`, exactly the primitive mpv uses
(`video/out/hwdec/hwdec_cuda.c:260` `cuMemcpy2DAsync`). v1 uses the
synchronous `cuMemcpy2D` on the render thread (simplest correct sync —
the copy completes before the call returns); the async + stream-sync
variant is a later optimisation, not a correctness requirement.
Pitch handling: `srcPitch` is the device pitch reported by CUDA, `dstPitch`
is the `CpuFrame` row stride — they are *not* assumed equal.

## 5. The `CpuFrame` carrier + NV12/P010 layout

**Gap this design closes:** `HwSurfaceHandle::Software` today carries
only `width/height/pix_fmt` (`decode/src/decoder.rs:566`) — the `AVFrame`
data pointers stay behind the decode crate wall, kept alive by
`_drop_guard` (`decode/src/hw_frame.rs:138`) but unreachable. Tier 1 and
Tier 2 both need owned, self-describing CPU bytes. New type (lives in
`engine-decode`, next to `HwFrame`, so both `interop` readback arms and
`render` upload share it):

```rust
pub struct CpuFrame {
    pub width: u32,
    pub height: u32,
    /// AV_PIX_FMT_* value (v1: NV12 and P010 only).
    pub pix_fmt: i32,
    /// Owned plane bytes: [luma, chroma] for NV12/P010.
    pub planes: [Vec<u8>; 2],
    /// Row stride in bytes per plane (may exceed width * bpp).
    pub strides: [usize; 2],
    /// Colour/HDR metadata — cloned through from the source HwFrame.
    pub color_metadata: ColorMetadata,
    pub pts_us: i64,
}
```

Layout contract (both producers and the uploader obey it):

| format | plane 0 (Y) | plane 1 (UV) | notes |
|--------|-------------|--------------|-------|
| NV12 | `w×h` bytes, full res | `w×h/2` bytes interleaved U,V; half width *and* height | 8-bit; most common (H.264/H.265/VP9 SDR) |
| P010 | `w×h` × u16 LE | `w×h/2` × u16 LE interleaved | 10-bit in 16-bit words, top-aligned; HDR path |

Strides are explicit because VAAPI `vaImage` pitches, D3D11 `RowPitch`,
and `CVPixelBufferGetBytesPerRowOfPlane` all over-allocate. The uploader
never assumes `stride == width * bytes_per_pixel`. Height is assumed even
(all target codecs produce even dimensions; odd heights are
`UnsupportedFormat`).

Lifecycle: the readback arm allocates and fills the `CpuFrame`
synchronously on the render thread; the `HwFrame` (and its decoder-pool
surface) is released as soon as the copy completes — Tier 1 holds the
decoder surface for *less* time than Tier 0 holds the DMA-BUF import.
`CpuFrame` drops with its `Vec`s; no pool, no cache in v1 (allocation per
frame at 1080p NV12 ≈ 3 MB — acceptable for a fallback path; pool later
if profiling says so).

## 6. Upload path into `render/`

**Gap this design closes:** `render/src/engine_placebo_shim.c` has no
CPU-bytes upload today — only `engine_pl_wrap_vkimage` (wrap an existing
`VkImage`, `pipeline.rs:243`) and `engine_pl_create_output_tex` (fresh
RGBA8 output, `pipeline.rs:273`). Tier 1 adds one shim function plus one
pipeline method; everything downstream (`engine_pl_render_image`,
hold-for-blit) is untouched.

New shim function (C, modelled on mpv's OSD upload,
`video/out/vo_gpu_next.c:330-358`):

```c
// Create a host-writable pl_tex of (w,h,format) and upload CPU planes into it.
// planes[0]=Y, planes[1]=UV; strides[0..1] are row pitches in bytes.
EnginePlTex *engine_pl_upload_sw_frame(EnginePlVk *vk, int w, int h,
                                       uint32_t vk_format,
                                       const void *planes[2],
                                       const size_t strides[2]);
```

Implementation notes: `pl_tex_recreate` with `host_writable=true,
sampleable=true` (mpv `:331-337`), then `pl_tex_upload` with a
`pl_tex_transfer_params{tex, ptr, row_pitch}` per plane (mpv `:343-353`).
Format mapping reuses the existing DRM-FourCC logic: NV12 →
`VK_FORMAT_G8_B8R8_2PLANE_420_UNORM`, P010 →
`VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16`
(`linux_vaapi_vulkan.rs:141-146`). Input usage flags stay
`SAMPLED | TRANSFER_SRC`, matching the Tier-0 wrap path
(`pipeline.rs:240`) so the released-to-libplacebo layout contract
(`UNDEFINED` + no semaphore, `pipeline.rs:259-269`) is identical.

New pipeline method (Rust):

```rust
impl RenderPipeline {
    /// Tier-1/Tier-2 entry point: upload CPU planes into a pl_tex,
    /// then run the standard render() tail (output tex → render_image → hold).
    pub fn render_software_upload(&self, frame: &CpuFrame, params: &RenderParams)
        -> Result<RenderOutput, RenderError>;
}
```

Internally: `engine_pl_upload_sw_frame` → `engine_pl_tex_release` →
shared tail (create output tex → `engine_pl_render_image` with the same
`ColorMetadata`→cd/m² conversion at `pipeline.rs:298-308` → hold for
blit). Refactor the tail out of `render_placebo` so both entry points
share it — no duplicated colour/render logic. Tier 2 (`HwFrame::Software`
+ newly exposed SW bytes, §9 step 1) converges on this same method;
Tier 1 and Tier 2 differ only in *where the bytes came from*.

Non-Vulkan backends: D3D11VA-native upload is `UpdateSubresource` on the
shared device (no staging needed — decoder and renderer share the DXGI
device); Metal upload is `newBufferWithBytes` + blit into the
`IOSurface`-backed texture (or `replaceRegion:` for small frames). Both
are row-module work (§9 steps 5–6), not part of the shared Vulkan path.

## 7. Per-OS per-codec probing order (Tier 0 → Tier 1 → Tier 2)

**What exists:** `open_video_decoder` (`ffi/src/lib.rs:417-457`) already
probes Tier 0 → Tier 2 on Linux (try `HwAccelKind::Vaapi`, on error fall
back to `HwAccelKind::Software` with a `Warning` event at `:531-534`).
Tier 1 slots into the middle without changing the shape — it is a *second
chance for the HW decoder*, not a new decoder kind.

Probing tables (first success wins; order = fastest correct path first).
Study reference for the trial-and-cache structure: `mediadecode-ffmpeg`'s
probe order (try HW configs per codec, remember the working one).

**Linux:**

| codec | Tier 0 | Tier 1 | Tier 2 |
|-------|--------|--------|--------|
| H.264 | VAAPI → DMA-BUF | VAAPI → `av_hwframe_transfer_data` | SW (`libavcodec`) → upload |
| H.265/HEVC | VAAPI → DMA-BUF | VAAPI → transfer | SW → upload |
| VP9 | VAAPI → DMA-BUF (driver-dependent) | VAAPI → transfer | SW → upload |
| AV1 | VAAPI → DMA-BUF (modern iGPU/dGPU only) | VAAPI → transfer | dav1d-via-FFmpeg → upload |
| VP8 / MPEG-4 / other | — (no VAAPI profile) | — | SW → upload directly |

**Windows (Phase 4):**

| codec | Tier 0 | Tier 1 | Tier 2 |
|-------|--------|--------|--------|
| H.264/H.265/VP9/AV1 | D3D11VA → native / → NT-handle Vulkan | D3D11VA → staging + Map | SW → upload |
| legacy (MPEG-2/VC-1/VP8) | D3D11VA native where profile exists | staging + Map | SW → upload |

**macOS (Phase 3):**

| codec | Tier 0 | Tier 1 | Tier 2 |
|-------|--------|--------|--------|
| H.264/H.265 | VideoToolbox → IOSurface → MTLTexture | VT → lock + bytes → Metal upload | SW → upload |
| VP9/AV1 | — (no VT profile) | — | SW → upload directly |

Rules:

1. **Per-codec, not per-file.** The trial list is keyed by codec ID
   (old iGPUs are H.264-only; AV1 HW needs modern silicon — the
   `04-decisions.md` Tier rationale). Cache the winning tier per
   `(HwAccelKind, codec_id)` for the process lifetime so the second file
   with the same codec skips failed tiers.
2. **Tier-1-within-Tier-0 at frame granularity.** Even when the Tier-0
   *decoder* opens successfully, an individual frame's zero-copy import
   can fail (modifier unsupported, multi-object layout, transient export
   error). `render_frame` (`ffi/src/playback.rs:270`) falls back
   per-frame: import error → `readback_*` → upload, and only if readback
   *also* fails does the frame surface an error (never silently skip —
  (&(Tier 1 is per-frame resilient, Tier selection is per-codec sticky).
3. **Tier 2 is the "any device" answer** (`04-decisions.md` 2026-10),
   not Tier 0. Codecs with no HW profile on the OS go straight to SW
   without emitting a spurious warning.
4. **Warning text distinguishes the tiers** (§10): Tier 0→1
   ("zero-copy unavailable, using GPU-decode/CPU-upload") vs Tier 0→2
   ("hardware decode unavailable, using software decode" — the existing
   `ffi/src/lib.rs:452` string).

## 8. Cross-API sync (fences / semaphores — who signals)

No new sync primitive is introduced; each row reuses the blocking
guarantee of its download call, and the existing libplacebo semaphore
plumbing (`sem_in`/`sem_out` in `engine_pl_tex_release` /
`engine_pl_tex_hold_for_blit`, `render/src/ffi.rs:109-123`) covers the
upload→render handoff. Ownership rule: **the render thread performs every
blocking wait; the decode thread never blocks on the GPU.**

| row | download sync | who signals / waits |
|-----|---------------|---------------------|
| VAAPI `av_hwframe_transfer_data` | synchronous by contract (returns after the copy) | FFmpeg's VAAPI backend inserts the driver fence internally; render thread waits by calling |
| VAAPI DRM-PRIME mmap (alt.) | explicit: `vaSyncSurface` before `mmap` read | render thread calls `vaSyncSurface(surface_id)` then reads |
| D3D11VA staging + Map | `Map` blocks until `CopySubresourceRegion` completes (mpv `hwdec_dxva2dxgi.c:332-334`) | GPU completion signals; render thread waits inside `Map` |
| VideoToolbox lock | `CVPixelBufferLockBaseAddress` blocks until decode completes | VideoToolbox session signals; render thread waits inside lock |
| NVDEC `cuMemcpy2D` | synchronous memcpy (v1) | CUDA driver signals; render thread waits by calling |
| Upload → libplacebo | `pl_tex_upload` is queue-synchronous inside libplacebo; `engine_pl_tex_release` takes `sem_in` for the async case | render thread passes `sem_in=0` (matching the Tier-0 wrap at `pipeline.rs:259-269`); libplacebo transitions layouts internally |

Drop-order safety follows the existing `RenderPipelineHandle` pattern
(pipeline before device, `04-decisions.md` 2026-08 render entry):
`CpuFrame` owns only CPU memory so it has no GPU drop-order constraint —
it may drop on any thread, unlike `VulkanFrame`/`RenderOutput`.

## 9. ABI impact analysis: NONE

Tier 1 is an internal fallback — no new `engine_*` function, no struct
layout change, no `ENGINE_API_VERSION` bump:

- `engine_load_file` / `engine_acquire_frame` /
  `engine_frame_native_handle` / `engine_release_frame` behave
  identically; the caller cannot distinguish which tier produced a
  frame (same `VkImage`-out contract, same PTS/width/height accessors).
- The existing `render_software` passthrough
  (`ffi/src/playback.rs:362` — "CPU→GPU upload not yet implemented")
  is *replaced* by the real upload; its `warned_software` once-per-session
  trace becomes the Tier-2 upload path, not a new ABI surface.
- Error convention unchanged: tier-internal failures are return-code +
  `engine_last_error` internally; only unrecoverable failures (all tiers
  exhausted) reach the caller as errors.

**Observability (no new events):** tier transitions reuse the existing
`Warning(String)` → `ENGINE_EVENT_WARNING` path (`core/src/event.rs:38`,
`ffi/src/lib.rs:206,904-905`) that `open_video_decoder` already uses for
Tier 0→2 (`ffi/src/lib.rs:531-534`). One warning per transition per
session (first-frame or open-time), not per frame — per-frame warnings
would flood the bounded bus and trip the overflow marker. A future
machine-readable tier query (e.g. a `hw-tier` string property under the
ABI 0.6 typed-values plan, `docs/11-abi-blueprints.md`) is explicitly
deferred, not part of this design.

## 10. Acceptance tests

Split follows the headless-vs-hardware-gated policy (`04-decisions.md`
process entry): everything that does not need a GPU runs in this VM;
everything that touches a real driver is written now, gated, and run later.

**Headless-unit (VM-doable, `cargo test --workspace --no-default-features`
or `ffmpeg`-gated):**

1. `CpuFrame` layout math: synthetic NV12/P010 buffers with padded
   strides → assert plane sizes, stride-independent row extraction, and
   rejection of odd heights / unknown `pix_fmt` (`UnsupportedFormat`).
2. Upload-param construction: given a `CpuFrame` with known strides,
   assert the `(ptr, row_pitch)` pairs handed to the shim equal the
   expected plane offsets — testable against the `NotBuilt` shim stub
   (no libplacebo link needed).
3. Format gate matrix: NV12/P010 accepted, all other FourCC/`pix_fmt`
   rejected, per row module (pure functions, no HW).
4. Prober unit tests: scripted open-failure sequences (Tier 0 fails →
   Tier 1 tried → Tier 1 fails → Tier 2; Tier-0-only codec skips Tier 1;
   cached tier skips failed tiers on second open) with a mock opener —
   no FFmpeg needed.
5. Warning discipline: at most one tier-transition warning per session;
   per-frame Tier-0→1 fallbacks stay silent (assert via the `EventBus`
   directly, `core/src/event.rs` test pattern).

**lavapipe / software-Vulkan runtime (Step 3 runtime, still headless):**

6. Full Tier-1 loop on lavapipe: synthetic `CpuFrame` → upload →
   `render_software_upload` → hold-for-blit → assert non-zero output
   image handle and correct dimensions; pixel-compare the Tier-1 output
   against the Tier-0 wrap path fed with equivalent content.
7. `render_software_upload` tail-shared-with-`render` assertion: same
   `ColorMetadata` (incl. HDR10) through both entry points produces
   identical `engine_pl_render_image` arguments (byte-level mock or
   shim-level capture).

**Real-HW runtime (hardware-gated, one case per row):**

8. Linux/VAAPI: decode H.264 with VAAPI → force Tier 1 (feature-flag or
   env override that disables DMA-BUF import) → readback → upload →
   pixel-compare vs Tier-0 frame (tolerance for 8-bit rounding, not
   bit-exact); assert no stall (frame time < 2× Tier-0 median).
9. Windows/macOS/NVDEC rows: same shape when their Phase lands —
   zero-copy frame vs readback frame pixel-compare on real silicon.

## 11. Ordered implementation steps (one agent each)

| # | step | files touched | verify |
|---|------|---------------|--------|
| 1 | `CpuFrame` carrier + expose SW bytes: new `CpuFrame` in `decode/src/hw_frame.rs`; extend `extract_surface_handle` (`decode/src/decoder.rs:541`) path so Tier-2 frames can materialise a `CpuFrame` from the live `AVFrame` (data+linesize+format, guarded by `_drop_guard` lifetime) | `decode/src/hw_frame.rs` | headless tests §10.1, §10.3 |
| 2 | Upload entry point: `engine_pl_upload_sw_frame` in `render/src/engine_placebo_shim.c` + `ffi.rs` decl; `render_software_upload` in `render/src/pipeline.rs` with the shared render tail refactor | `render/src/engine_placebo_shim.c`, `render/src/ffi.rs`, `render/src/pipeline.rs` | `cargo check --features linux-vaapi-vulkan,libplacebo`; headless tests §10.2, §10.7 (lavapipe later) |
| 3 | VAAPI readback arm: `readback_vaapi_to_cpu` in `interop/src/linux_vaapi_vulkan.rs` via `av_hwframe_transfer_data` + NV12/P010 gate; per-frame fallback in `render_frame` (`ffi/src/playback.rs:270`) | `interop/src/linux_vaapi_vulkan.rs`, `ffi/src/playback.rs` | headless §10.3; HW §10.8 |
| 4 | Probing middle slot: Tier 0→1→2 trial list + per-codec cache + tier-distinguishing warnings in `open_video_decoder` (`ffi/src/lib.rs:417`); replace `render_software` passthrough with the §6 upload call | `ffi/src/lib.rs`, `ffi/src/playback.rs` | headless §10.4, §10.5 |
| 5 | D3D11VA staging arm (Windows agent): `readback_d3d11va_to_cpu` in `interop/src/windows_d3d11va_d3d.rs` (staging + Map per `hwdec_dxva2dxgi.c:212-337`); `UpdateSubresource` upload for the native-D3D path | `interop/src/windows_d3d11va_d3d.rs` (+ `windows_d3d11va_vulkan.rs` share) | compiles on Windows CI; HW §10.9 |
| 6 | VideoToolbox lock arm (macOS agent): `readback_videotoolbox_to_cpu` in `interop/src/macos_videotoolbox_metal.rs`; Metal buffer upload | `interop/src/macos_videotoolbox_metal.rs` | compiles on macOS CI; HW §10.9 |
| 7 | NVDEC copy arm (Phase-5 agent): `readback_nvdec_to_cpu` in `interop/src/linux_nvdec_vulkan.rs` via sync `cuMemcpy2D` (per `hwdec_cuda.c:260`) | `interop/src/linux_nvdec_vulkan.rs` | headless gate tests; HW §10.9 |
| 8 | Sync hardening + lavapipe loop (§10.6): fence/semaphore audit per §8 table; full Tier-1→render→blit test on the lavapipe runtime | tests only (+ fixes as found) | lavapipe §10.6 green |

Dependencies: 1 → 2 → {3, 5, 6, 7} in parallel → 4 (needs 1+2+3 to test
the Linux table end to end) → 8. Steps 5–7 are OS-gated and fully
parallelisable. No step touches `engine.h`, `ffi/include/`, or the
status docs (propose those lines in the implementer's report).

---

Decision made: **Tier 1 = per-row `readback_*` arms converging on an
owned `CpuFrame` (NV12/P010, explicit strides), one shared
`render_software_upload` entry point (new `engine_pl_upload_sw_frame`
shim + shared render tail), per-codec Tier 0→1→2 probing with a sticky
cache in `open_video_decoder`, render-thread-owned blocking sync per
row, zero ABI change with transitions observable only via the existing
`ENGINE_EVENT_WARNING`.** Per-frame import failure falls back to
readback; readback failure falls back to Tier 2; only total exhaustion
errors. Revisit only with measured evidence (per the 2026-10 binding
entry in `04-decisions.md`).
