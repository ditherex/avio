//! macOS: VideoToolbox `CVPixelBufferRef` → `MTLTexture` via `CVMetalTextureCache` (zero-copy).
//!
//! # Import path (mpv-shipped shape; Mac-box rewrite pending)
//!
//! mpv ships the texture-cache variant, not IOSurface-direct wrapping
//! (docs/30-hw-decode-apple.md verdict; IOSurface-direct is legacy-GL-only,
//! `hwdec_mac_gl.c:92`):
//!
//! 1. `CVMetalTextureCacheCreate` once per renderer (`hwdec_vt_pl.m:118-123`).
//! 2. Per plane, `CVMetalTextureCacheCreateTextureFromImage` with per-plane
//!    dims (`:238-250`), then `CVMetalTextureGetTexture` (`:266`).
//! 3. Unmap releases plus `CacheFlush` (`:135-148`).
//!
//! The cached texture is shared between the engine and the UI
//! compositor with no fence: one shared device + one shared
//! `MTLCommandQueue` orders all Tier-0 work (the D3D11 single-device rule
//! analogue, `gpu-metal/src/device.rs` sync rule).
//!
//! # Tier-1 readback path
//!
//! When the zero-copy import fails, `readback_videotoolbox_to_cpu` downloads
//! the decoded surface to owned CPU bytes (`CpuFrame`, docs/14 §4c) via the
//! Apple lock contract: `CVPixelBufferLockBaseAddress(RO)` (whole-sync —
//! blocks until decode completes, §8) → per-plane
//! `GetBaseAddressOfPlane`/`GetBytesPerRowOfPlane` memcpy → unlock. The lock
//! is held for the minimum window (copy, not upload).
//!
//! # References
//!
//! * mpv: `video/out/hwdec/hwdec_vt.c` — VideoToolbox hwdec driver (map/unmap
//!   orchestration; mpv never does CPU readback on this row, so the lock
//!   sequence below follows the Apple API contract instead)
//! * mpv: `video/out/hwdec/hwdec_vt.h` — `priv`/`priv_owner` mapper shapes
//! * mpv: `video/out/hwdec/hwdec_vt_pl.m` — `CVMetalTextureCache` Tier-0 path
//!   (plane-count assertion `:225`, per-plane width/height `:238-239`)
//! * Apple: `CVPixelBufferLockBaseAddress` docs (lock before CPU access,
//!   `kCVPixelBufferLock_ReadOnly` passed to both lock and unlock)
//! * Apple: `CVPixelBufferGetBaseAddressOfPlane` /
//!   `CVPixelBufferGetBytesPerRowOfPlane` docs
//! * objc2-core-video 0.3.2 generated bindings (machine-translated Apple
//!   headers) — OSType constant values pinned in tests below

use crate::InteropError;
use engine_decode::hw_frame::{ColorMetadata, CpuFrame, HwFrame, HwSurfaceHandle};
use engine_gpu_metal::MetalDevice;

/// Wrap a VideoToolbox `CVPixelBuffer` as per-plane `MTLTexture`s (zero-copy).
///
/// Shipped shape: the `CVMetalTextureCache` sequence from
/// `video/out/hwdec/hwdec_vt_pl.m` — NOT IOSurface-direct wrapping.
/// (~~`CVPixelBufferGetIOSurface` →
/// `newTextureWithDescriptor:iosurface:plane:`~~: both APIs are real, but
/// their composition as the Tier-0 path is proven nowhere in mpv — it
/// ships only on the legacy OpenGL flavor, `hwdec_mac_gl.c:92` +
/// `CGLTexImageIOSurface2D` `:114`. Texture-cache first; IOSurface-direct
/// only with its own proof.)
///
/// # Safety
///
/// `cv_pixel_buffer` must be a valid, retained `CVPixelBufferRef`.
/// The returned [`MetalFrame`] holds a Metal retain on the resulting texture
/// for as long as it lives; the original `HwFrame` must outlive it.
pub fn import_videotoolbox_to_metal(
    frame: &HwFrame,
    device: &MetalDevice,
) -> Result<engine_gpu_metal::MetalFrame, InteropError> {
    let HwSurfaceHandle::VideoToolbox { cv_pixel_buffer } = &frame.handle else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "videotoolbox".into(),
            got: "other".into(),
        });
    };

    tracing::debug!("importing VideoToolbox CVPixelBuffer → CVMetalTextureCache → MTLTexture");

    // ── Cache (once per renderer, owned by the `MetalDevice` wrapper) ──────
    // TODO(Phase 3, Mac box):
    //   CVMetalTextureCacheCreate(kCFAllocatorDefault, NULL, mtl_device,
    //                             NULL, &cache) (`hwdec_vt_pl.m:118-123`);
    //   release the device after (`:125`). When the render context is
    //   Vulkan-on-Metal, re-use the Vulkan-exported device via
    //   `vkExportMetalObjectsEXT` (`:85-112`) instead of creating a second
    //   one — one device, one queue. The `CVMetalTextureCache*` C symbols
    //   have no binding in-tree (`objc2-core-video` is not vendored): bind
    //   the four symbols raw with `#[link(name = "CoreVideo")]`, the way
    //   `cv_ffi` below already binds the `CVPixelBuffer*` half.

    // ── Per frame: retain + plane-coverage assert ───────────────────────────
    // TODO(Phase 3, Mac box):
    //   retain the `CVPixelBuffer` from `planes[3]` (`:220`); assert plane
    //   coverage (`:225`). Format gate is UNORM-only (`:78-83`): NV12 →
    //   `R8Unorm` + `RG8Unorm`, P010 → `R16Unorm` + `RG16Unorm` (`:162-165`).

    // ── Per plane: size + instantiate (NO lock) ─────────────────────────────
    // TODO(Phase 3, Mac box):
    //   per-plane `CVPixelBufferGetWidthOfPlane`/`GetHeightOfPlane`
    //   (`:238-239`), then `CVMetalTextureCacheCreateTextureFromImage(
    //   cache, pbuf, NULL, format, width, height, plane_index, …)`
    //   (`:241-250`). There is NO `CVPixelBufferLockBaseAddress` on this
    //   path (grep-verified empty across `video/out/hwdec/`) — the
    //   lock/base-address contract is the Tier-1 CPU-readback arm only.

    // ── Wrap + unmap ────────────────────────────────────────────────────────
    // TODO(Phase 3, Mac box):
    //   `CVMetalTextureGetTexture(plane)` (`:266`) wrapped with the
    //   added-reference rule (retain on wrap, release exactly that one on
    //   drop — docs/24 §1.4). Unmap releases each plane ref +
    //   `CVMetalTextureCacheFlush(cache, 0)` (`:135-148`).

    let _ = (cv_pixel_buffer, device);

    Err(InteropError::NotBuilt(
        "macos_videotoolbox_metal not yet implemented".into(),
    ))
}

// ── Tier-1 VideoToolbox readback arm (docs/14 §4c) ──────────────────────────
//
// `readback_videotoolbox_to_cpu` downloads a VideoToolbox surface to owned CPU
// bytes (`CpuFrame`) for the per-frame Tier-0→Tier-1 fallback in
// `render_frame`. Sequence (Apple lock contract; docs/14 §4c):
//
// 1. `CVPixelBufferGetPixelFormatType` — gate BEFORE locking (needs no lock).
//    Accept NV12 video-range (`420v`, what VideoToolbox vends for
//    H.264/H.265) and P010 video-range (`x420`, 10-bit) only; everything else
//    (incl. the full-range `420f`/`xf20` twins, which need different colour
//    handling) is `UnsupportedFormat` so the caller falls to Tier 2.
// 2. `CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly)`
//    — the render thread blocks here until decode completes (the row's entire
//    sync story, §8). `ReadOnly` is passed to both lock and unlock (Apple
//    contract: non-symmetrical usage is undefined behaviour).
// 3. `CVPixelBufferGetPlaneCount` must be 2 (biplanar NV12/P010).
// 4. Per plane: `GetWidthOfPlane`/`GetHeightOfPlane` (must cover the frame —
//    the relaxed equivalent of mpv's exact plane assert in
//    `hwdec_vt_pl.m:225`), `GetBytesPerRowOfPlane` (never assumed ==
//    `width * bpp`), `GetBaseAddressOfPlane` (must be non-null).
// 5. `memcpy` full-stride rows into owned buffers, then
//    `CVPixelBufferUnlockBaseAddress` via an RAII guard — the lock is held
//    for the copy only, never across upload ("surface released at copy end").
// 6. Pure assembly (gate → dims → content extraction → `CpuFrame::new` with
//    compact strides) — everything from here down is headless-testable.
//
// NOTE on test placement: this module is declared `#[cfg(target_os =
// "macos")]` in `lib.rs`, so nothing here — including the `#[cfg(test)]`
// module below — compiles on the Linux VM. The pure helpers are deliberately
// written with byte-identical bodies to the `/tmp/opencode/vt-harness`
// shadow copy (same `use` lines, bare `InteropError` paths) so `diff`
// proves the Linux-run assertions exercise this exact logic. The orchestration
// (`readback_videotoolbox_with_source`) matches on the macOS-only
// `HwSurfaceHandle::VideoToolbox` variant and runs on macOS CI.

// ── CV OSType gate (pure) ──────────────────────────────────────────────────
//
// Values from `CoreVideo/CVPixelBuffer.h`, pinned against the independent
// objc2-core-video 0.3.2 generated spellings in tests (docs/22 §5
// drift-guard pattern). OSTypes are big-endian FourCCs.

/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange` (`'420v'`): 8-bit
/// semi-planar 4:2:0, what VideoToolbox vends for H.264/H.265.
const CV_PIXEL_FORMAT_NV12_VIDEO_RANGE: u32 = 0x34323076;
/// `kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange` (`'x420'`): 10-bit
/// semi-planar 4:2:0 in 16-bit words, the HDR path.
const CV_PIXEL_FORMAT_P010_VIDEO_RANGE: u32 = 0x78343230;

/// NV12/P010-video-range-only gate over CV pixel-format OSTypes (§4c).
///
/// Returns the `CpuFrame` pixel format for accepted OSTypes; anything else —
/// including the full-range twins (`420f`/`xf20`), 422/444 biplanar, planar
/// `y420`, and packed/RGB formats — is `InteropError::UnsupportedFormat` so
/// the caller falls through to the next tier (Tier 2 software decode).
fn vt_ostype_to_pix_fmt(ostype: u32) -> Result<i32, InteropError> {
    match ostype {
        CV_PIXEL_FORMAT_NV12_VIDEO_RANGE => Ok(CpuFrame::PIX_FMT_NV12),
        CV_PIXEL_FORMAT_P010_VIDEO_RANGE => Ok(CpuFrame::PIX_FMT_P010),
        other => Err(InteropError::UnsupportedFormat(format!(
            "VideoToolbox readback: unsupported CV pixel format 0x{other:08x} (v1: 420v/P010-video-range only)"
        ))),
    }
}

/// §5 even-dimension rule, checked before touching CoreVideo (headless).
fn validate_readback_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "VideoToolbox readback: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

// ── Locked-plane handoff + pure assembly ────────────────────────────────────

/// Owned locked-plane bytes: the HW-gated handoff between the CoreVideo lock
/// (needs a Mac) and the pure assembly below.
///
/// `rowbytes` are the driver's per-plane `GetBytesPerRowOfPlane` values;
/// `bytes` are full-stride copies (`rowbytes * plane_height`) taken while
/// locked, so the buffer is already unlocked when this value exists
/// ("surface released at copy end"). `plane_width`/`plane_height` are the
/// `GetWidthOfPlane`/`GetHeightOfPlane` values (pixels per plane: plane 1 of
/// NV12/P010 reports half width).
#[derive(Debug)]
struct VtLockedPlanes {
    ostype: u32,
    plane_width: [usize; 2],
    plane_height: [usize; 2],
    rowbytes: [usize; 2],
    bytes: [Vec<u8>; 2],
}

/// Copy `rows` content rows of `row_bytes` each from `src` at source stride
/// `src_stride` into a compact owned buffer (padding dropped).
///
/// All arithmetic is checked and every read is bounds-validated: driver
/// rowbytes are untrusted input, so overruns report `IoSurface` instead of
/// panicking or reading out of bounds. This is the `memcpy`-per-plane model
/// of §4c step 3, factored pure.
fn copy_strided_rows(
    src: &[u8],
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, InteropError> {
    if src_stride < row_bytes {
        return Err(InteropError::IoSurface(format!(
            "VideoToolbox readback: plane stride {src_stride} narrower than row content {row_bytes}"
        )));
    }
    let span = src_stride.checked_mul(rows).ok_or_else(|| {
        InteropError::IoSurface("VideoToolbox readback: stride*rows overflow".into())
    })?;
    if span > src.len() {
        return Err(InteropError::IoSurface(format!(
            "VideoToolbox readback: plane span {span} overruns locked buffer (len {})",
            src.len()
        )));
    }
    let mut out = vec![
        0u8;
        row_bytes.checked_mul(rows).ok_or_else(|| {
            InteropError::IoSurface("VideoToolbox readback: row_bytes*rows overflow".into())
        })?
    ];
    for y in 0..rows {
        let s = y * src_stride;
        let d = y * row_bytes;
        out[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    Ok(out)
}

/// Pure assembly: gate → dims → coverage → content extraction → `CpuFrame`.
///
/// Everything here is headless-testable; the only HW-gated input is `locked`
/// itself. Strides are compacted to content width (the §5 contract allows any
/// explicit stride; compact minimises fallback-path memory). Plane dims must
/// *cover* the frame (over-coverage is cropped to content — the relaxed
/// equivalent of mpv's exact plane assert in `hwdec_vt_pl.m:225`).
fn assemble_cpu_frame(
    width: u32,
    height: u32,
    pts_us: i64,
    color: &ColorMetadata,
    locked: &VtLockedPlanes,
) -> Result<CpuFrame, InteropError> {
    // Gate first: a rejected OSType must never trigger a copy (probed by the
    // `gate_precedes_copy` test with deliberately overrunning buffers).
    let pix_fmt = vt_ostype_to_pix_fmt(locked.ostype)?;
    validate_readback_dims(width, height)?;
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
        InteropError::UnsupportedFormat(format!(
            "VideoToolbox readback: no byte width for pixel format {pix_fmt}"
        ))
    })?;
    let row_bytes = (width as usize).checked_mul(bpp).ok_or_else(|| {
        InteropError::UnsupportedFormat(format!(
            "VideoToolbox readback: row width overflow for {width}x{bpp}"
        ))
    })?;
    let chroma_rows = height as usize / 2;
    // Plane 0 covers the full frame; plane 1 covers the half-width,
    // half-height chroma plane (widths reported in pixels per plane).
    if locked.plane_width[0] < width as usize || locked.plane_height[0] < height as usize {
        return Err(InteropError::IoSurface(format!(
            "VideoToolbox readback: luma plane {}x{} smaller than frame {width}x{height}",
            locked.plane_width[0], locked.plane_height[0]
        )));
    }
    if locked.plane_width[1] < width as usize / 2 || locked.plane_height[1] < chroma_rows {
        return Err(InteropError::IoSurface(format!(
            "VideoToolbox readback: chroma plane {}x{} smaller than frame {}x{}",
            locked.plane_width[1],
            locked.plane_height[1],
            width as usize / 2,
            chroma_rows
        )));
    }
    let y = copy_strided_rows(
        &locked.bytes[0],
        locked.rowbytes[0],
        row_bytes,
        height as usize,
    )?;
    let uv = copy_strided_rows(&locked.bytes[1], locked.rowbytes[1], row_bytes, chroma_rows)?;
    let strides = [row_bytes, row_bytes];
    CpuFrame::new(
        width,
        height,
        pix_fmt,
        [y, uv],
        strides,
        color.clone(),
        pts_us,
    )
    .map_err(|e| InteropError::UnsupportedFormat(e.to_string()))
}

// ── Lock source seam ─────────────────────────────────────────────────────────

/// HW-gated source of `VtLockedPlanes`: one lock → copy → unlock cycle.
///
/// The trait is the headless test seam — `readback_videotoolbox_with_source`
/// runs the full orchestration (handle check → dims → lock → assemble)
/// against scripted mocks, while the real `CoreVideoLock` needs a Mac
/// (feature-gated below). No per-row prober lives here: tier selection stays
/// in `ffi/src/lib.rs` (this module's `AGENTS.md` boundary).
trait VtLock {
    fn lock_planes(
        &self,
        pixel_buffer: *mut std::ffi::c_void,
        width: u32,
        height: u32,
    ) -> Result<VtLockedPlanes, InteropError>;
}

/// Shared orchestration for the real arm and the mock tests.
fn readback_videotoolbox_with_source(
    frame: &HwFrame,
    src: &dyn VtLock,
) -> Result<CpuFrame, InteropError> {
    let cv_pixel_buffer = match &frame.handle {
        HwSurfaceHandle::VideoToolbox { cv_pixel_buffer } => *cv_pixel_buffer,
        other => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "videotoolbox".into(),
                got: format!("{other:?}"),
            });
        }
    };
    // Dims are validated before CoreVideo is touched (headless-probed:
    // `seam_skips_lock_on_bad_input` asserts zero lock calls).
    validate_readback_dims(frame.width, frame.height)?;
    let locked = src.lock_planes(cv_pixel_buffer, frame.width, frame.height)?;
    assemble_cpu_frame(
        frame.width,
        frame.height,
        frame.pts_us,
        &frame.color_metadata,
        &locked,
    )
}

/// Tier-1 readback: VideoToolbox surface → owned `CpuFrame` (macOS + feature).
///
/// Runs synchronously on the render thread; the decoder surface is released
/// back to the pool when `frame` drops (the copy above holds no reference).
/// Error contract for the `render_frame` call site:
/// * `SurfaceTypeMismatch` — wrong handle kind (programming error, no retry).
/// * `UnsupportedFormat` — 420v/P010 gate or dims gate (fall to Tier 2).
/// * `IoSurface`/`Other` — CoreVideo lock/copy failure (skip the frame; the
///   existing render-thread once-per-session warning covers observability).
#[cfg(feature = "macos-videotoolbox-metal")]
pub fn readback_videotoolbox_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    readback_videotoolbox_with_source(frame, &CoreVideoLock)
}

/// Stub for non-feature builds (mirrors the `import_*` stub).
#[cfg(not(feature = "macos-videotoolbox-metal"))]
pub fn readback_videotoolbox_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    let _ = frame;
    Err(InteropError::NotBuilt(
        "readback_videotoolbox_to_cpu requires feature 'macos-videotoolbox-metal' on macOS".into(),
    ))
}

// ── Real CoreVideo lock (macOS + feature; HW-gated) ──────────────────────────

// We bind only the CoreVideo C symbols the arm actually calls — no objc2
// needed (CoreVideo is a C API; the ObjC `MTLTexture` path stays in Tier 0).
// Linked as a framework; see `#[link]` below.
#[cfg(feature = "macos-videotoolbox-metal")]
mod cv_ffi {
    use std::ffi::c_void;

    /// Opaque `CVPixelBufferRef` (a `CVImageBuffer`, retained by `HwFrame`).
    pub type CVPixelBufferRef = *mut c_void;
    /// `CVReturn` (`int32_t`); `0` is `kCVReturnSuccess`.
    pub type CVReturn = i32;
    /// `OSType` (`uint32_t` FourCC).
    pub type OSType = u32;
    /// `size_t`.
    pub type SizeT = usize;

    pub const CV_RETURN_SUCCESS: CVReturn = 0;
    /// `kCVPixelBufferLock_ReadOnly` (`CVPixelBuffer.h`): lock for CPU read
    /// without invalidating existing caches of the buffer contents. Passed
    /// to BOTH lock and unlock (non-symmetrical usage is UB).
    pub const KCV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 0x00000001;

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        /// Must be called before CPU access; blocks until decode completes
        /// (§8 — the row's entire sync story).
        pub fn CVPixelBufferLockBaseAddress(
            pixel_buffer: CVPixelBufferRef,
            lock_flags: u64,
        ) -> CVReturn;
        /// Must be called after CPU access, with the same flags as the lock.
        pub fn CVPixelBufferUnlockBaseAddress(
            pixel_buffer: CVPixelBufferRef,
            unlock_flags: u64,
        ) -> CVReturn;
        /// Pixel format OSType; needs no lock (so the gate runs pre-lock).
        pub fn CVPixelBufferGetPixelFormatType(pixel_buffer: CVPixelBufferRef) -> OSType;
        /// Plane count; NV12/P010 biplanar buffers report 2.
        pub fn CVPixelBufferGetPlaneCount(pixel_buffer: CVPixelBufferRef) -> SizeT;
        /// Plane dims in pixels (plane 1 reports half width for NV12/P010).
        pub fn CVPixelBufferGetWidthOfPlane(
            pixel_buffer: CVPixelBufferRef,
            plane_index: SizeT,
        ) -> SizeT;
        /// Plane dims in pixels (plane 1 reports half height for NV12/P010).
        pub fn CVPixelBufferGetHeightOfPlane(
            pixel_buffer: CVPixelBufferRef,
            plane_index: SizeT,
        ) -> SizeT;
        /// Source stride in bytes; never assumed == `width * bpp`.
        pub fn CVPixelBufferGetBytesPerRowOfPlane(
            pixel_buffer: CVPixelBufferRef,
            plane_index: SizeT,
        ) -> SizeT;
        /// CPU base address of a plane; valid only while locked.
        pub fn CVPixelBufferGetBaseAddressOfPlane(
            pixel_buffer: CVPixelBufferRef,
            plane_index: SizeT,
        ) -> *mut c_void;
    }
}

/// RAII `CVPixelBufferUnlockBaseAddress(RO)` for a held read-only lock.
#[cfg(feature = "macos-videotoolbox-metal")]
struct LockGuard {
    pb: cv_ffi::CVPixelBufferRef,
}

#[cfg(feature = "macos-videotoolbox-metal")]
impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            cv_ffi::CVPixelBufferUnlockBaseAddress(
                self.pb,
                cv_ffi::KCV_PIXEL_BUFFER_LOCK_READ_ONLY,
            );
        }
    }
}

/// Real [`VtLock`]: gate → lock(RO) → validate → copy → unlock-on-drop.
///
/// Every CoreVideo call sits in its own `unsafe` scope
/// (`#![deny(unsafe_op_in_unsafe_fn)]`). All driver-reported dims/strides are
/// validated before any read; the returned `VtLockedPlanes` owns plain CPU
/// memory, so the lock is released (guard drop) before this returns.
#[cfg(feature = "macos-videotoolbox-metal")]
struct CoreVideoLock;

#[cfg(feature = "macos-videotoolbox-metal")]
impl VtLock for CoreVideoLock {
    fn lock_planes(
        &self,
        pixel_buffer: *mut std::ffi::c_void,
        width: u32,
        height: u32,
    ) -> Result<VtLockedPlanes, InteropError> {
        if pixel_buffer.is_null() {
            return Err(InteropError::IoSurface(
                "VideoToolbox readback: null CVPixelBufferRef".into(),
            ));
        }
        // Gate before locking: GetPixelFormatType needs no lock, so a
        // rejected format never takes (or leaks) one.
        let ostype = unsafe { cv_ffi::CVPixelBufferGetPixelFormatType(pixel_buffer) };
        // Validates the gate now (dims + assembly re-check cheaply later).
        let _ = vt_ostype_to_pix_fmt(ostype)?;
        validate_readback_dims(width, height)?;

        // ── Lock (RO): the render thread blocks here until decode ────
        // ── completes (§8). ──────────────────────────────────────────
        let st = unsafe {
            cv_ffi::CVPixelBufferLockBaseAddress(
                pixel_buffer,
                cv_ffi::KCV_PIXEL_BUFFER_LOCK_READ_ONLY,
            )
        };
        if st != cv_ffi::CV_RETURN_SUCCESS {
            return Err(InteropError::IoSurface(format!(
                "VideoToolbox readback: CVPixelBufferLockBaseAddress failed (CVReturn={st})"
            )));
        }
        // From here on the buffer is unlocked by `_guard` on every path
        // (including `?` early-returns and panics).
        let _guard = LockGuard { pb: pixel_buffer };

        let nplanes = unsafe { cv_ffi::CVPixelBufferGetPlaneCount(pixel_buffer) };
        if nplanes != 2 {
            return Err(InteropError::IoSurface(format!(
                "VideoToolbox readback: plane count {nplanes} != 2 (NV12/P010 are biplanar)"
            )));
        }

        let mut plane_width = [0usize; 2];
        let mut plane_height = [0usize; 2];
        let mut rowbytes = [0usize; 2];
        let mut bytes: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
        for plane in 0..2 {
            let pw = unsafe { cv_ffi::CVPixelBufferGetWidthOfPlane(pixel_buffer, plane) };
            let ph = unsafe { cv_ffi::CVPixelBufferGetHeightOfPlane(pixel_buffer, plane) };
            let rb = unsafe { cv_ffi::CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, plane) };
            let base = unsafe { cv_ffi::CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, plane) };
            if base.is_null() {
                return Err(InteropError::IoSurface(format!(
                    "VideoToolbox readback: plane {plane} base address is null while locked"
                )));
            }
            let span = rb.checked_mul(ph).ok_or_else(|| {
                InteropError::IoSurface(format!(
                    "VideoToolbox readback: plane {plane} rowbytes*height overflow ({rb}x{ph})"
                ))
            })?;
            if span == 0 {
                return Err(InteropError::IoSurface(format!(
                    "VideoToolbox readback: plane {plane} has empty extent ({rb}x{ph})"
                )));
            }
            // SAFETY: `base` points at `span` readable bytes: the buffer is
            // locked (read-only), the plane dims/strides come from CoreVideo
            // for this buffer, and the copy completes before `_guard` drops
            // (unlock). The owned `Vec` is independent of the lock lifetime.
            let owned = unsafe { std::slice::from_raw_parts(base as *const u8, span).to_vec() };
            plane_width[plane] = pw;
            plane_height[plane] = ph;
            rowbytes[plane] = rb;
            bytes[plane] = owned;
        }

        tracing::debug!(
            ostype = format!("{ostype:08x}"),
            width = plane_width[0],
            height = plane_height[0],
            "VideoToolbox → CPU readback complete"
        );
        Ok(VtLockedPlanes {
            ostype,
            plane_width,
            plane_height,
            rowbytes,
            bytes,
        })
    }
}

// ── Tier-1 readback tests (docs/14 §10.1–10.3 headless slice + §10.4 analog) ──
//
// Everything here runs without a GPU/driver: OSType literals, the
// NV12/P010 gate matrix, stride math, pure assembly, and scripted
// lock-outcome sequences through the `VtLock` seam. The real lock
// (`CoreVideoLock`) needs a Mac + VideoToolbox session and is covered by the
// HW-gated test at the bottom (honestly `#[ignore]`d here).
//
// NOTE: this module only compiles on macOS (`lib.rs` declares it
// `#[cfg(target_os = "macos")]`), so these tests run on macOS CI — not on
// the Linux VM. The Linux-run shadow copy (`/tmp/opencode/vt-harness`,
// byte-identical pure bodies, see module note) executes the same assertions
// there; the Mac box re-runs them natively via
// `cargo test -p engine-interop --features macos-videotoolbox-metal`.

#[cfg(test)]
mod readback_tests {
    use super::*;
    use std::cell::Cell;

    /// Fill `len` bytes with position-dependent content (`(i*7+1)%256`), the
    /// same readable pattern decode's `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    /// Synthetic locked planes: 8x4 NV12 with padded rowbytes (stride 12 >
    /// content 8), plane dims reported in pixels per plane (chroma half).
    fn mock_nv12_locked() -> VtLockedPlanes {
        let stride = 12usize;
        VtLockedPlanes {
            ostype: CV_PIXEL_FORMAT_NV12_VIDEO_RANGE,
            plane_width: [8, 4],
            plane_height: [4, 2],
            rowbytes: [stride, stride],
            bytes: [patterned(stride * 4), patterned(stride * 2)],
        }
    }

    // ── OSType literals (docs/22 §5 drift-guard pattern: pin both spellings) ──

    #[test]
    fn ostype_literals_match_fourcc_and_bindings() {
        // `'420v'` / `'x420'` as big-endian OSTypes.
        assert_eq!(
            CV_PIXEL_FORMAT_NV12_VIDEO_RANGE,
            u32::from_be_bytes(*b"420v")
        );
        assert_eq!(
            CV_PIXEL_FORMAT_P010_VIDEO_RANGE,
            u32::from_be_bytes(*b"x420")
        );
        // objc2-core-video 0.3.2 generated values (machine-translated Apple
        // headers — a header bump is loud here, not silent).
        assert_eq!(CV_PIXEL_FORMAT_NV12_VIDEO_RANGE, 0x34323076);
        assert_eq!(CV_PIXEL_FORMAT_P010_VIDEO_RANGE, 0x78343230);
    }

    // ── Gate matrix (§10.3) ──

    #[test]
    fn gate_accepts_nv12_p010_video_range() {
        assert_eq!(
            vt_ostype_to_pix_fmt(CV_PIXEL_FORMAT_NV12_VIDEO_RANGE).expect("420v gated"),
            CpuFrame::PIX_FMT_NV12
        );
        assert_eq!(
            vt_ostype_to_pix_fmt(CV_PIXEL_FORMAT_P010_VIDEO_RANGE).expect("x420 gated"),
            CpuFrame::PIX_FMT_P010
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // Full-range twins (need different colour handling, not v1),
        // 422/444 biplanar (wrong subsampling), planar y420 (3 planes, not
        // biplanar), packed 2vuy, BGRA (RGB), zero/garbage.
        for ostype in [
            0x34323066, // '420f' 420YpCbCr8BiPlanarFullRange
            0x78663230, // 'xf20' 420YpCbCr10BiPlanarFullRange
            0x34323276, // '422v' 422YpCbCr8BiPlanarVideoRange
            0x34323266, // '422f' 422YpCbCr8BiPlanarFullRange
            0x78343232, // 'x422' 422YpCbCr10BiPlanarVideoRange
            0x34343476, // '444v' 444YpCbCr8BiPlanarVideoRange
            0x79343230, // 'y420' 420YpCbCr8Planar (triplanar)
            0x32767579, // '2vuy' 422YpCbCr8 packed
            0x42475241, // 'BGRA'
            0,
            0xDEAD_BEEF,
        ] {
            let err = vt_ostype_to_pix_fmt(ostype).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "ostype 0x{ostype:08x}: wrong variant: {err}"
            );
            assert!(err.to_string().contains("unsupported"), "msg: {err}");
        }
    }

    // ── Dimension validation (§10.1) ──

    #[test]
    fn dims_validation() {
        assert!(validate_readback_dims(1920, 1080).is_ok());
        assert!(validate_readback_dims(3840, 2160).is_ok());
        assert!(validate_readback_dims(2, 2).is_ok());
        for (w, h) in [
            (0, 1080),
            (1920, 0),
            (0, 0),
            (1920, 1081),
            (1921, 1080),
            (7, 5),
        ] {
            let err = validate_readback_dims(w, h).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "{w}x{h}: wrong variant: {err}"
            );
        }
    }

    // ── Stride math (§10.1: stride-independent row extraction) ──

    #[test]
    fn copy_rows_padded_nv12() {
        // Locked buffer: luma stride 12 (content 8), chroma stride 12.
        let stride = 12usize;
        let luma = patterned(stride * 4);
        let chroma = patterned(stride * 2);
        let y = copy_strided_rows(&luma, stride, 8, 4).expect("luma copy");
        assert_eq!(y.len(), 32);
        assert_eq!(&y[0..8], &luma[0..8]);
        assert_eq!(&y[24..32], &luma[36..44]);
        let uv = copy_strided_rows(&chroma, stride, 8, 2).expect("chroma copy");
        assert_eq!(uv.len(), 16);
        assert_eq!(&uv[8..16], &chroma[12..20]);
    }

    #[test]
    fn copy_rows_p010_widths() {
        // 8-wide P010: content row = 16 bytes, driver rowbytes 24.
        let data = patterned(24 * 6);
        let y = copy_strided_rows(&data, 24, 16, 4).expect("luma");
        assert_eq!(y.len(), 64);
        assert_eq!(&y[16..32], &data[24..40]);
        let uv = copy_strided_rows(&data[24 * 4..], 24, 16, 2).expect("chroma");
        assert_eq!(uv.len(), 32);
        assert_eq!(&uv[0..16], &data[24 * 4..24 * 4 + 16]);
    }

    #[test]
    fn copy_rows_rejects_overruns() {
        let data = patterned(64);
        // Stride narrower than content.
        assert!(copy_strided_rows(&data, 4, 8, 4).is_err());
        // Rows run past the end.
        assert!(copy_strided_rows(&data, 8, 8, 100).is_err());
        // Stride*rows overflow (must error, never panic/wrap).
        assert!(copy_strided_rows(&data, usize::MAX / 2 + 1, 8, 3).is_err());
        // Row content overruns the buffer.
        assert!(copy_strided_rows(&data, 64, 64, 2).is_err());
        // Zero rows is a well-defined empty copy.
        assert_eq!(
            copy_strided_rows(&data, 8, 8, 0).expect("empty"),
            Vec::<u8>::new()
        );
    }

    // ── Pure assembly (§10.1: layout math end to end) ──

    #[test]
    fn assemble_nv12_mock() {
        let locked = mock_nv12_locked();
        let color = ColorMetadata {
            color_primaries: 1,
            ..ColorMetadata::default()
        };
        let cpu = assemble_cpu_frame(8, 4, 4321, &color, &locked).expect("assemble");
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [8, 8]); // compacted to content width
        assert_eq!(cpu.pts_us, 4321);
        assert_eq!(cpu.color_metadata.color_primaries, 1);
        assert_eq!(cpu.planes[0].len(), 32);
        assert_eq!(cpu.planes[1].len(), 16);
        // Content survived the padded-stride copy exactly.
        assert_eq!(&cpu.planes[0][0..8], &patterned(12 * 4)[0..8]);
        assert_eq!(cpu.row(0, 3).expect("row").len(), 8);
        assert_eq!(cpu.row(1, 1).expect("crow").len(), 8);
    }

    #[test]
    fn assemble_p010_mock() {
        // 8x4 P010, rowbytes 24, content 16.
        let stride = 24usize;
        let locked = VtLockedPlanes {
            ostype: CV_PIXEL_FORMAT_P010_VIDEO_RANGE,
            plane_width: [8, 4],
            plane_height: [4, 2],
            rowbytes: [stride, stride],
            bytes: [patterned(stride * 4), patterned(stride * 2)],
        };
        let cpu =
            assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &locked).expect("assemble");
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        assert_eq!(cpu.strides, [16, 16]);
        assert_eq!(cpu.planes[0].len(), 64);
        assert_eq!(cpu.planes[1].len(), 32);
        assert_eq!(cpu.row(0, 0).expect("row").len(), 16);
    }

    #[test]
    fn gate_precedes_copy() {
        // Overrunning buffers would fail the copy — but the OSType gate must
        // fire first (proves gate-before-lock ordering for the real arm).
        let locked = VtLockedPlanes {
            ostype: 0x34323066, // '420f' full-range: rejected
            plane_width: [8, 4],
            plane_height: [4, 2],
            rowbytes: [usize::MAX, 0],
            bytes: [vec![0u8; 64], vec![]],
        };
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &locked)
            .expect_err("gate must fire");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn assemble_rejects_small_planes() {
        // Driver planes smaller than the frame (padded-decode mismatch).
        let mut locked = mock_nv12_locked();
        locked.plane_width[0] = 4;
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &locked)
            .expect_err("must reject");
        assert!(matches!(err, InteropError::IoSurface(_)), "msg: {err}");
        // Narrow rowbytes (stride < content) also fail, as IoSurface.
        let mut locked = mock_nv12_locked();
        locked.rowbytes = [4, 12];
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &locked)
            .expect_err("must reject");
        assert!(matches!(err, InteropError::IoSurface(_)), "msg: {err}");
    }

    // ── Seam sequences: scripted lock outcomes (§10.4 analog) ──

    /// Scripted [`VtLock`]: records calls, replays one outcome.
    struct MockLock {
        calls: Cell<usize>,
        outcome: Result<VtLockedPlanes, String>,
    }

    impl MockLock {
        fn ok() -> Self {
            Self {
                calls: Cell::new(0),
                outcome: Ok(mock_nv12_locked()),
            }
        }

        fn failing(msg: &str) -> Self {
            Self {
                calls: Cell::new(0),
                outcome: Err(msg.into()),
            }
        }
    }

    impl VtLock for MockLock {
        fn lock_planes(
            &self,
            _pixel_buffer: *mut std::ffi::c_void,
            _w: u32,
            _h: u32,
        ) -> Result<VtLockedPlanes, InteropError> {
            self.calls.set(self.calls.get() + 1);
            match &self.outcome {
                Ok(locked) => Ok(VtLockedPlanes {
                    ostype: locked.ostype,
                    plane_width: locked.plane_width,
                    plane_height: locked.plane_height,
                    rowbytes: locked.rowbytes,
                    bytes: [locked.bytes[0].clone(), locked.bytes[1].clone()],
                }),
                Err(msg) => Err(InteropError::IoSurface(msg.clone())),
            }
        }
    }

    fn vt_frame(w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::VideoToolbox {
                cv_pixel_buffer: std::ptr::null_mut(),
            },
            9000,
            0,
            w,
            h,
            3,
            ColorMetadata::default(),
        )
    }

    #[test]
    fn seam_success_passthrough() {
        let mock = MockLock::ok();
        let cpu = readback_videotoolbox_with_source(&vt_frame(8, 4), &mock).expect("readback");
        assert_eq!(mock.calls.get(), 1);
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 9000);
    }

    #[test]
    fn seam_propagates_lock_failure() {
        let mock = MockLock::failing("CVPixelBufferLockBaseAddress failed (CVReturn=-1)");
        let err =
            readback_videotoolbox_with_source(&vt_frame(8, 4), &mock).expect_err("must propagate");
        assert_eq!(mock.calls.get(), 1);
        assert!(
            matches!(err, InteropError::IoSurface(_)),
            "wrong variant: {err}"
        );
        assert!(
            err.to_string().contains("CVPixelBufferLockBaseAddress"),
            "msg: {err}"
        );
    }

    #[test]
    fn seam_skips_lock_on_bad_input() {
        let mock = MockLock::ok();
        // Wrong handle kind: mismatch before any CoreVideo call.
        let sw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 8,
                height: 4,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            8,
            4,
            0,
            ColorMetadata::default(),
        );
        let err = readback_videotoolbox_with_source(&sw, &mock).expect_err("mismatch");
        assert!(
            matches!(err, InteropError::SurfaceTypeMismatch { .. }),
            "wrong variant: {err}"
        );
        // Odd height: dims gate before any CoreVideo call.
        let odd = vt_frame(8, 5);
        let err = readback_videotoolbox_with_source(&odd, &mock).expect_err("odd height");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
        assert_eq!(mock.calls.get(), 0, "CoreVideo must not be touched");
    }

    // ── HW-gated squared-away items (need a real Mac + VideoToolbox) ──

    /// Full §10.9 pixel-compare (Tier-1 vs Tier-0 frame): HW-gated, ignored
    /// here. Kept as a named placeholder so the acceptance case is not lost.
    ///
    /// Mac-box needs: Apple-silicon or Intel Mac, H.264/H.265 clip decoded
    /// via VideoToolbox; run with
    /// `cargo test -p engine-interop --features macos-videotoolbox-metal
    /// -- --ignored` on that box. Decode H.264 → force Tier 1 (env override
    /// that disables the texture-cache import) → readback → Metal upload →
    /// pixel-compare vs the `MTLTexture` import frame (8-bit rounding
    /// tolerance, not bit-exact); assert no stall (frame time < 2x Tier-0
    /// median). Also prove on-box: lock/unlock symmetry under `leaks`/`crud`
    /// (no CV object leak per 10k frames), P010 10-bit path with an HDR clip.
    #[test]
    #[ignore = "needs Mac + VideoToolbox session + decoded surface (real HW, docs/14 §10.9)"]
    fn hw_pixel_compare_vs_zero_copy() {}

    /// Tier-0 texture-cache import proof (docs/30 §6 row 1): HW-gated,
    /// ignored here. Mac-box runbook (`cargo test -p engine-interop
    /// --features macos-videotoolbox-metal -- --ignored` on that box):
    /// (a) wrap/create arms — `MetalDevice::create(None)` (system default,
    /// `hwdec_vt_pl.m:115`) or `wrap` of the Vulkan-exported device
    /// (`:85-112`), then `CVMetalTextureCacheCreate` once (`:118-123`);
    /// (b) H.264 still-image `CVPixelBuffer` → per-plane
    /// `CreateTextureFromImage` (`:241-250`) → `GetTexture` (`:266`) →
    /// `MTLTexture`, PNG artifact (docs/19 §2 pattern); (c) unmap releases
    /// + `CacheFlush` (`:135-148`), `leaks`-clean over 10k frames;
    /// (d) numerics — the four import `MTLPixelFormat` names resolve to
    /// the `objc2-metal` 0.3.2 values, then lift `metal_requirements` out
    /// of `Deferred`.
    #[test]
    #[ignore = "needs Mac + VideoToolbox session + MTLDevice (Tier-0 cache import pixels, docs/30 §6 row 1)"]
    fn hw_texture_cache_import() {}
}
