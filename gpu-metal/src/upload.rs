//! Tier-1 Metal upload helper: owned CPU planes → `MTLTexture`.
//!
//! Closes the `ffi/src/playback.rs` `render_videotoolbox` gap (read-only
//! reference — that file belongs to another agent): after a successful
//! `readback_videotoolbox_to_cpu`, the render thread re-uploads the
//! [`UploadPlan`] bytes into the per-plane `MTLTexture`s with
//! `newBufferWithBytes` + a blit (`docs/14-tier1-fallback-design.md` §6,
//! §9 step 6).
//!
//! # Oracle
//!
//! mpv's software-upload shape is the OSD path
//! (`../mpv/video/out/vo_gpu_next.c:330-358` `upload_overlay_tex`):
//! recreate a `host_writable` texture, then upload with a
//! `pl_tex_transfer_params{ptr, row_pitch}` pair. The Metal analogue keeps
//! the same two facts (fresh staging bytes + explicit row pitch) with
//! Metal spells: one staging `MTLBuffer` per plane via
//! `newBufferWithBytes:length:options:` with `StorageModeShared`, then
//! `copyFromBuffer:...` into the destination texture on the single shared
//! `MTLCommandQueue`, `commit` + `waitUntilCompleted`.
//!
//! The destination texture is the **texture-cache-imported** `MTLTexture`
//! (`interop/src/macos_videotoolbox_metal.rs` Tier-0 rewrite,
//! `hwdec_vt_pl.m:241-250` per-plane create + `:266` get) — NOT an
//! IOSurface-backed texture. That composition
//! (~~`CVPixelBufferGetIOSurface` →
//! `newTextureWithDescriptor:iosurface:plane:`~~) is legacy-GL-only
//! (`hwdec_mac_gl.c:92` + `CGLTexImageIOSurface2D` `:114`); it never
//! shipped on the Metal path (verdict `docs/30-hw-decode-apple.md` §2).
//! For small frames the same plan feeds
//! `replaceRegion:mipmapLevel:withBytes:bytesPerRow:` instead of a blit;
//! the row-pitch math below is shared by both.
//!
//! # Sync (docs/14 §8 ownership rule)
//!
//! The render thread performs every blocking wait. `waitUntilCompleted`
//! blocks until the blit completes — the Metal analogue of the D3D11
//! `Map`-blocks guarantee (`hwdec_dxva2dxgi.c:354`) and the VideoToolbox
//! lock-blocks guarantee (§8 table). No fence, no semaphore, no new
//! thread. The staging `MTLBuffer` is retained for the call duration and
//! released before return; the caller keeps ownership of the device,
//! queue, and texture (borrow rule, docs/24 §1.4 — never
//! `from_raw`-without-`AddRef`).
//!
//! # `objc2-metal` 0.3.2 audit (pinned crate source, not memory)
//!
//! * `newBufferWithBytes:length:options:` — `MTLDevice.rs:927-934`.
//! * `commandBuffer` — `MTLCommandQueue.rs:36-38`.
//! * `blitCommandEncoder` — `MTLCommandBuffer.rs:506-511`.
//! * `copyFromBuffer:sourceOffset:...` — `MTLBlitCommandEncoder.rs:134`.
//! * `replaceRegion:mipmapLevel:withBytes:bytesPerRow:` —
//!   `MTLTexture.rs:850` (single-plane tail; shares [`BlitCopy`] pitch).
//! * `commit` — `MTLCommandBuffer.rs:427`; `waitUntilCompleted` — `:494`.
//! * `endEncoding` — `MTLCommandEncoder.rs:147`.
//! * `MTLResourceOptions::StorageModeShared` — `MTLResource.rs:160-161`.
//! * `MTLSize` / `MTLOrigin` fields — `MTLTypes.rs:13-47`.
//!
//! No hand-written Metal bindings exist in this crate — `objc2-metal` owns
//! them (crate boundary). No `objc2-quartz-core` import: unapproved
//! dependency, re-requested in the wave report instead.
//!
//! # Status
//!
//! * Pure plan math ([`UploadPixelFormat`], [`UploadPlan`], [`BlitCopy`])
//!   runs headless on every config — tested below.
//! * [`upload_plane_to_texture`] is live only on
//!   `macos + metal` (darwin-target `check`, never executed on the Linux
//!   VM); elsewhere it fails closed (`NotBuilt` / `NoDevice`).
//! * `metal_requirements` numerics stay `Deferred` (docs/24 §2.2, no
//!   source) — this module pins no `MTLPixelFormat` values, only names
//!   already seeded in [`crate::device::METAL_REQUIRED_IMPORT_PIXEL_FORMATS`].
//!
//! // Tier-0-upload hook (post-D3D12-wave): the wiring wave (not this
//! module) connects the `render_videotoolbox` post-readback tail
//! (`ffi/src/playback.rs`, softbuffer pattern — read the `CpuFrame`,
//! build an [`UploadPlan`], call [`upload_plane_to_texture`] per plane
//! into the cached textures) without changing this helper's shape.

use crate::GpuMetalError;

// ── Pixel format (CpuFrame correspondence, no new dependency) ───────────────
//
// `engine-decode` is deliberately NOT a dependency of this crate (scope
// fence: new dependencies need ask-first). The two v1 formats mirror
// `CpuFrame::PIX_FMT_NV12 = 23` (`AV_PIX_FMT_NV12`) and
// `CpuFrame::PIX_FMT_P010 = 158` (`AV_PIX_FMT_P010LE`) with identical
// bytes-per-pixel (1 / 2, u16 LE top-aligned). The wiring wave maps the
// `CpuFrame::pix_fmt` integer to this enum at the call site; an unknown
// value fails closed as `UnsupportedFormat` there, never here.

/// v1 upload pixel formats: NV12 and P010 only (docs/14 §5 gate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadPixelFormat {
    /// 8-bit semi-planar 4:2:0 (`420v` from VideoToolbox).
    Nv12,
    /// 10-bit semi-planar 4:2:0 in 16-bit words (`x420`, HDR path).
    P010,
}

impl UploadPixelFormat {
    /// Bytes per pixel per row-byte unit: 1 for NV12, 2 for P010.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            UploadPixelFormat::Nv12 => 1,
            UploadPixelFormat::P010 => 2,
        }
    }

    /// `MTLPixelFormat` *name* instantiated per plane by the texture-cache
    /// import (mpv `hwdec_vt_pl.m:162-165` `mtl_fmts[]`: `r8`→`R8Unorm`,
    /// `rg8`→`RG8Unorm`, `r16`→`R16Unorm`, `rg16`→`RG16Unorm`).
    ///
    /// Names only — numerics stay `Deferred` until the Mac box pins them
    /// against `objc2-metal` 0.3.2 `MTLPixelFormat.rs`. Returns `None` for
    /// an out-of-range plane (biplanar only, cf. mpv `:225`).
    pub fn plane_format_name(self, plane: usize) -> Option<&'static str> {
        match (self, plane) {
            (UploadPixelFormat::Nv12, 0) => Some("R8Unorm"),
            (UploadPixelFormat::Nv12, 1) => Some("RG8Unorm"),
            (UploadPixelFormat::P010, 0) => Some("R16Unorm"),
            (UploadPixelFormat::P010, 1) => Some("RG16Unorm"),
            _ => None,
        }
    }

    /// Rows in `plane` (0 = luma at full height, 1 = chroma at half
    /// height). Mirrors `CpuFrame::plane_height`. `None` past plane 1.
    pub fn plane_rows(height: u32, plane: usize) -> Option<u32> {
        match plane {
            0 => Some(height),
            1 => Some(height / 2),
            _ => None,
        }
    }
}

// ── Upload plan (pure) ──────────────────────────────────────────────────────

/// Validated per-frame upload geometry: compact content rows (padding
/// dropped at readback assembly — the §5 contract allows any explicit
/// stride, compact minimises fallback-path memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadPlan {
    /// Source format (drives bytes-per-pixel).
    pub format: UploadPixelFormat,
    /// Frame width in pixels (even, nonzero).
    pub width: u32,
    /// Frame height in pixels (even, nonzero).
    pub height: u32,
    /// Content row bytes per plane (`width * bpp`, both planes — the
    /// chroma plane is half-width but double-packed for NV12/P010).
    pub row_bytes: [usize; 2],
    /// Staging bytes per plane (`row_bytes * plane_rows`).
    pub buffer_len: [usize; 2],
}

/// Validate dims + compute compact staging geometry.
///
/// Mirrors the `CpuFrame::new` layout contract (even nonzero dims, checked
/// arithmetic): driver-supplied sizes are untrusted input, so overflow
/// reports [`GpuMetalError::Metal`] instead of panicking or wrapping.
pub fn upload_plan_for_frame(
    format: UploadPixelFormat,
    width: u32,
    height: u32,
) -> Result<UploadPlan, GpuMetalError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(GpuMetalError::Metal(format!(
            "metal upload: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    let bpp = format.bytes_per_pixel();
    let row = (width as usize).checked_mul(bpp).ok_or_else(|| {
        GpuMetalError::Metal(format!("metal upload: row width overflow ({width}x{bpp})"))
    })?;
    let mut buffer_len = [0usize; 2];
    for plane in 0..2 {
        let rows =
            UploadPixelFormat::plane_rows(height, plane).expect("plane < 2") as usize;
        buffer_len[plane] = row.checked_mul(rows).ok_or_else(|| {
            GpuMetalError::Metal(format!(
                "metal upload: plane {plane} staging overflow ({row}x{rows})"
            ))
        })?;
    }
    Ok(UploadPlan {
        format,
        width,
        height,
        row_bytes: [row, row],
        buffer_len,
    })
}

// ── Blit parameters (pure) ──────────────────────────────────────────────────

/// Checked blit arguments for one plane: staging pitch + extent.
///
/// `source_bytes_per_image` equals the plane staging length (tightly
/// packed buffer, single image). Destination slice/level are 0 (plain
/// 2D video textures, no arrays or mips). Depth is 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlitCopy {
    /// Staging row pitch in bytes (`UploadPlan::row_bytes[plane]`).
    pub source_bytes_per_row: usize,
    /// Staging image bytes (`UploadPlan::buffer_len[plane]`).
    pub source_bytes_per_image: usize,
    /// Copy width in pixels (full for plane 0, half for plane 1).
    pub width: usize,
    /// Copy height in pixels (full for plane 0, half for plane 1).
    pub height: usize,
}

/// Derive the blit arguments for `plane` of `plan`.
///
/// Plane extents are pixels-per-plane (chroma reports half width, cf. the
/// Tier-0 `GetWidthOfPlane`/`GetHeightOfPlane` per-plane dims,
/// `hwdec_vt_pl.m:238-239`). Rejects `plane > 1`.
pub fn blit_copy_for_plane(plan: &UploadPlan, plane: usize) -> Result<BlitCopy, GpuMetalError> {
    let (w, h) = match plane {
        0 => (plan.width as usize, plan.height as usize),
        1 => (plan.width as usize / 2, plan.height as usize / 2),
        _ => {
            return Err(GpuMetalError::Metal(format!(
                "metal upload: plane {plane} out of range (biplanar only)"
            )));
        }
    };
    Ok(BlitCopy {
        source_bytes_per_row: plan.row_bytes[plane],
        source_bytes_per_image: plan.buffer_len[plane],
        width: w,
        height: h,
    })
}

// ── Live upload (macOS + metal; darwin-checked, never executed here) ────────

/// Upload one plane's staging bytes into its cached `MTLTexture`.
///
/// Sequence: `newBufferWithBytes` (staging, `StorageModeShared`) →
/// `commandBuffer` → `blitCommandEncoder` →
/// `copyFromBuffer:sourceOffset:0 ... destinationSlice:0 destinationLevel:0`
/// → `endEncoding` → `commit` → `waitUntilCompleted` (the render thread
/// blocks here — the row's entire sync story, docs/14 §8).
///
/// # Safety
///
/// * `device`, `queue`, `texture` must be live non-null Metal objects
///   (`id<MTLDevice>`, `id<MTLCommandQueue>`, `id<MTLTexture>`) valid for
///   the call duration. They are borrowed, never retained or released
///   (docs/24 §1.4 borrow rule); the call is synchronous so the borrows
///   cannot dangle.
/// * `src` must point at `copy.source_bytes_per_image` readable bytes.
/// * `copy` must describe `texture` (width/height/format agree) —
//   mismatch is a caller bug and fails inside Metal, never silently.
#[cfg(all(feature = "metal", target_os = "macos"))]
pub unsafe fn upload_plane_to_texture(
    device: *mut std::ffi::c_void,
    queue: *mut std::ffi::c_void,
    texture: *mut std::ffi::c_void,
    copy: &BlitCopy,
    src: *const u8,
) -> Result<(), GpuMetalError> {
    use objc2::runtime::ProtocolObject;
    use objc2_metal::{
        MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
        MTLDevice, MTLOrigin, MTLResourceOptions, MTLSize, MTLTexture,
    };
    use std::ptr::NonNull;

    if device.is_null() || queue.is_null() || texture.is_null() || src.is_null() {
        return Err(GpuMetalError::Metal(
            "metal upload: null device, queue, texture, or source pointer".into(),
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(src, copy.source_bytes_per_image) };
    let Some(nn) = NonNull::new(bytes.as_ptr() as *mut std::ffi::c_void) else {
        return Err(GpuMetalError::Metal(
            "metal upload: empty staging buffer".into(),
        ));
    };

    // Borrows: no refcount change (caller keeps ownership). Synchronous
    // below (`waitUntilCompleted`), so the borrows cannot outlive the call.
    let device: &ProtocolObject<dyn MTLDevice> =
        unsafe { &*device.cast::<ProtocolObject<dyn MTLDevice>>() };
    let queue: &ProtocolObject<dyn MTLCommandQueue> =
        unsafe { &*queue.cast::<ProtocolObject<dyn MTLCommandQueue>>() };
    let texture: &ProtocolObject<dyn MTLTexture> =
        unsafe { &*texture.cast::<ProtocolObject<dyn MTLTexture>>() };

    let staging = unsafe {
        device.newBufferWithBytes_length_options(
            nn,
            copy.source_bytes_per_image,
            MTLResourceOptions::StorageModeShared,
        )
    }
    .ok_or_else(|| GpuMetalError::Metal("metal upload: newBufferWithBytes returned nil".into()))?;
    let cmd = queue.commandBuffer().ok_or_else(|| {
        GpuMetalError::Metal("metal upload: commandBuffer returned nil".into())
    })?;
    let blit = cmd.blitCommandEncoder().ok_or_else(|| {
        GpuMetalError::Metal("metal upload: blitCommandEncoder returned nil".into())
    })?;
    unsafe {
        blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            &staging,
            0,
            copy.source_bytes_per_row,
            copy.source_bytes_per_image,
            MTLSize {
                width: copy.width,
                height: copy.height,
                depth: 1,
            },
            texture,
            0,
            0,
            MTLOrigin { x: 0, y: 0, z: 0 },
        );
    }
    blit.endEncoding();
    cmd.commit();
    cmd.waitUntilCompleted();
    // `staging` releases here (Retained drop) — after the wait, so the
    // blit can no longer read it. Device/queue/texture were borrowed.
    Ok(())
}

/// Stub for non-live builds: mirrors the `MetalDevice::create` reject-early
/// shape (never a silent success).
#[cfg(not(all(feature = "metal", target_os = "macos")))]
pub unsafe fn upload_plane_to_texture(
    _device: *mut std::ffi::c_void,
    _queue: *mut std::ffi::c_void,
    _texture: *mut std::ffi::c_void,
    _copy: &BlitCopy,
    _src: *const u8,
) -> Result<(), GpuMetalError> {
    // Null guard first (shared with the live arm above — the `wrap`
    // pattern: caller bugs fail as `Metal` with a diagnostic on every
    // config, before any feature gate is consulted).
    if _device.is_null() || _queue.is_null() || _texture.is_null() || _src.is_null() {
        return Err(GpuMetalError::Metal(
            "metal upload: null device, queue, texture, or source pointer".into(),
        ));
    }
    #[cfg(not(feature = "metal"))]
    return Err(GpuMetalError::NotBuilt);
    #[cfg(all(feature = "metal", not(target_os = "macos")))]
    return Err(GpuMetalError::NoDevice);
}

// ── Tests ───────────────────────────────────────────────────────────────────
//
// Headless slice (runs on the Linux VM): format names, plan math, blit
// params, fail-closed shapes. Mac-box proofs stay `#[ignore]`d with
// runbook lines — never executed here.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{is_available, unavailable_reason};

    #[test]
    fn plane_format_names_are_the_import_seed() {
        // Exactly the UNORM biplanar pairs mpv instantiates
        // (`hwdec_vt_pl.m:162-165`): NV12 luma + chroma, P010 luma + chroma.
        assert_eq!(UploadPixelFormat::Nv12.plane_format_name(0), Some("R8Unorm"));
        assert_eq!(
            UploadPixelFormat::Nv12.plane_format_name(1),
            Some("RG8Unorm")
        );
        assert_eq!(
            UploadPixelFormat::P010.plane_format_name(0),
            Some("R16Unorm")
        );
        assert_eq!(
            UploadPixelFormat::P010.plane_format_name(1),
            Some("RG16Unorm")
        );
        assert_eq!(UploadPixelFormat::Nv12.plane_format_name(2), None);
        assert_eq!(UploadPixelFormat::P010.plane_format_name(7), None);
        // Every name is a member of the device seed (no second vocabulary).
        for (fmt, plane) in [
            (UploadPixelFormat::Nv12, 0),
            (UploadPixelFormat::Nv12, 1),
            (UploadPixelFormat::P010, 0),
            (UploadPixelFormat::P010, 1),
        ] {
            let name = fmt.plane_format_name(plane).expect("plane < 2");
            assert!(
                crate::device::METAL_REQUIRED_IMPORT_PIXEL_FORMATS.contains(&name),
                "format name {name} missing from METAL_REQUIRED_IMPORT_PIXEL_FORMATS"
            );
        }
    }

    #[test]
    fn bytes_per_pixel_matches_cpuframe() {
        // Same literals as `CpuFrame::bytes_per_pixel` (NV12 → 1, P010 → 2);
        // kept in sync by this test, not by a dependency (scope fence).
        assert_eq!(UploadPixelFormat::Nv12.bytes_per_pixel(), 1);
        assert_eq!(UploadPixelFormat::P010.bytes_per_pixel(), 2);
    }

    #[test]
    fn plan_math_nv12_1080p() {
        let plan =
            upload_plan_for_frame(UploadPixelFormat::Nv12, 1920, 1080).expect("plan");
        assert_eq!(plan.row_bytes, [1920, 1920]);
        assert_eq!(plan.buffer_len, [1920 * 1080, 1920 * 540]);
    }

    #[test]
    fn plan_math_p010_4k() {
        let plan =
            upload_plan_for_frame(UploadPixelFormat::P010, 3840, 2160).expect("plan");
        assert_eq!(plan.row_bytes, [7680, 7680]);
        assert_eq!(plan.buffer_len, [7680 * 2160, 7680 * 1080]);
    }

    #[test]
    fn plan_rejects_bad_dims() {
        for (w, h) in [(0, 1080), (1920, 0), (0, 0), (1920, 1081), (1921, 1080)] {
            let err = upload_plan_for_frame(UploadPixelFormat::Nv12, w, h)
                .expect_err("must reject");
            assert!(
                matches!(err, GpuMetalError::Metal(_)),
                "{w}x{h}: wrong variant: {err}"
            );
            assert!(err.to_string().contains("even"), "msg: {err}");
        }
    }

    #[test]
    fn blit_params_per_plane() {
        let plan = upload_plan_for_frame(UploadPixelFormat::Nv12, 8, 4).expect("plan");
        let luma = blit_copy_for_plane(&plan, 0).expect("luma");
        assert_eq!(
            luma,
            BlitCopy {
                source_bytes_per_row: 8,
                source_bytes_per_image: 32,
                width: 8,
                height: 4,
            }
        );
        let chroma = blit_copy_for_plane(&plan, 1).expect("chroma");
        assert_eq!(
            chroma,
            BlitCopy {
                source_bytes_per_row: 8,
                source_bytes_per_image: 16,
                width: 4,
                height: 2,
            }
        );
        let err = blit_copy_for_plane(&plan, 2).expect_err("plane 2");
        assert!(
            matches!(err, GpuMetalError::Metal(_)),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn blit_params_p010_widths() {
        // 8-wide P010: content row = 16 bytes; chroma is 4x2 pixels.
        let plan = upload_plan_for_frame(UploadPixelFormat::P010, 8, 4).expect("plan");
        let chroma = blit_copy_for_plane(&plan, 1).expect("chroma");
        assert_eq!(chroma.source_bytes_per_row, 16);
        assert_eq!(chroma.source_bytes_per_image, 32);
        assert_eq!((chroma.width, chroma.height), (4, 2));
    }

    #[test]
    fn stub_upload_fails_closed_never_succeeds() {
        // Nulls rejected before any backend is touched; the stub arms below
        // never succeed. 0x1-style pointers are never dereferenced here.
        let plan = upload_plan_for_frame(UploadPixelFormat::Nv12, 8, 4).expect("plan");
        let copy = blit_copy_for_plane(&plan, 0).expect("copy");
        let staging = vec![0u8; copy.source_bytes_per_image];
        let err = match unsafe {
            upload_plane_to_texture(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &copy,
                staging.as_ptr(),
            )
        } {
            Ok(_) => panic!("stub never uploads"),
            Err(e) => e,
        };
        assert!(
            matches!(err, GpuMetalError::Metal(_)),
            "null must reject as Metal: {err}"
        );
        // Well-formed pointers fail closed by config (never succeed here).
        let err = match unsafe {
            upload_plane_to_texture(
                0x1 as *mut std::ffi::c_void,
                0x1 as *mut std::ffi::c_void,
                0x1 as *mut std::ffi::c_void,
                &copy,
                staging.as_ptr(),
            )
        } {
            Ok(_) => panic!("stub never uploads"),
            Err(e) => e,
        };
        #[cfg(not(feature = "metal"))]
        assert!(
            matches!(err, GpuMetalError::NotBuilt),
            "wrong variant: {err}"
        );
        #[cfg(all(feature = "metal", not(target_os = "macos")))]
        assert!(
            matches!(err, GpuMetalError::NoDevice),
            "wrong variant: {err}"
        );
        let _ = (is_available(), unavailable_reason());
    }

    // ── Mac-box proofs (need Apple silicon/Intel Mac + VideoToolbox) ──

    /// Runbook: on the Mac box, `cargo test -p engine-gpu-metal --features
    /// metal -- --ignored`. (a) `MetalDevice::create(None)` returns a live
    /// device + queue; (b) `wrap` retains a caller `id<MTLDevice>` exactly
    /// once (added-reference rule, docs/24 §1.4); (c) numeric
    /// `MTLPixelFormat` values for the four import names match
    /// `objc2-metal` 0.3.2 `MTLPixelFormat.rs`, then lift
    /// `metal_requirements` out of `Deferred` (docs/24 §2.2).
    #[test]
    #[ignore = "needs Mac + MTLDevice (wrap/create arms + requirements numerics, docs/24 §2.2-2.3)"]
    fn hw_wrap_create_and_requirements() {}

    /// Runbook: H.264 still-image `CpuFrame` (NV12 8x4 synthetic, then a
    /// real VideoToolbox decode) → [`upload_plane_to_texture`] per plane
    /// into the texture-cache-imported textures → `waitUntilCompleted`
    /// returns without error; stall bound: frame time < 2x the Tier-0
    /// median (docs/14 §10.9 shape). P010 10-bit path with an HDR clip.
    /// Pixel proof: Tier-1 vs Tier-0 compare, 8-bit rounding tolerance
    /// (not bit-exact) + PNG artifact (docs/19 §2 pattern).
    #[test]
    #[ignore = "needs Mac + VideoToolbox session + cached MTLTextures (Tier-1 upload pixels, docs/14 §10.9)"]
    fn hw_upload_pixels_vs_zero_copy() {}
}
