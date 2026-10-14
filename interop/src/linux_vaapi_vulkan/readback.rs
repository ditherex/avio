//! Tier-1 VAAPI readback arm (docs/14 §4a): VA-API surface → owned `CpuFrame`.
//!
//! Split from `linux_vaapi_vulkan.rs`; Tier-0 DMA-BUF import stays there.
//! Shared items (`va_ffi`, handles, gates) resolve through the parent.

use super::*;

// ── Tier-1 VAAPI readback arm (docs/14 §4a) ──────────────────────────────────
//
// `readback_vaapi_to_cpu` downloads a VA-API surface to owned CPU bytes
// (`CpuFrame`) for the per-frame Tier-0→Tier-1 fallback in `render_frame`.
// Sequence (mpv oracle `video/out/vo_vaapi.c:258-335`, same shape as
// FFmpeg's `vaapi_transfer_data_from` in `libavutil/hwcontext_vaapi.c`):
//
// 1. `vaSyncSurface` (render thread blocks here — the row's sync story, §8).
// 2. `vaDeriveImage` (preferred); accept only when the derived fourcc is
//    NV12/P010 *and* dims match, else destroy and fall through (mpv `:265-280`).
// 3. Fallback: `vaQueryImageFormats` → `vaCreateImage` (NV12, else P010) →
//    `vaGetImage` (mpv `:281-289` + `va_image_format_from_imgfmt`).
// 4. Gate the final fourcc (NV12/P010 only → `UnsupportedFormat` otherwise).
// 5. `vaMapBuffer` → copy both planes with explicit pitches/offsets →
//    `vaUnmapBuffer` + `vaDestroyImage` *before* returning ("surface released
//    at copy end"). No pool: fresh `Vec`s per call (§5).
//
// Why libva-direct instead of the literal `av_hwframe_transfer_data`: that
// wrapper needs the live source `AVFrame *`, which stays behind decode's
// private `AvFrameGuard` (`decode/src/decoder.rs:155`) — decode/ is read-only
// for this arm, so the live frame is unreachable here. The driver entry
// points (and the derive-vs-get choice) are identical; only the wrapper is
// skipped. If decode/ later exposes the source frame, swapping the download
// body for `av_hwframe_transfer_data` keeps this arm's signature and gates.

// ── VA fourcc gate (pure; all builds, Linux) ───────────────────────────────
//
// `VA_FOURCC_*` values from libva `va/va.h:4397` (`NV12`) and `:4601`
// (`P010`) — stable ABI. Literals are pinned against two independent
// spellings in tests (docs/22 §5 drift-guard pattern).

/// VA image fourcc for 8-bit semi-planar 4:2:0 (`va.h:4397`).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
const VA_FOURCC_NV12: u32 = 0x3231564E;
/// VA image fourcc for 10-bit semi-planar 4:2:0 (`va.h:4601`).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
const VA_FOURCC_P010: u32 = 0x30313050;

/// NV12/P010-only gate over VA image fourccs (§4a "Source format gate").
///
/// Returns the `CpuFrame` pixel format for accepted fourccs; anything else
/// is `InteropError::UnsupportedFormat` so the caller falls through to the
/// next tier (Tier 2 software decode).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn va_fourcc_to_pix_fmt(fourcc: u32) -> Result<i32, InteropError> {
    match fourcc {
        VA_FOURCC_NV12 => Ok(CpuFrame::PIX_FMT_NV12),
        VA_FOURCC_P010 => Ok(CpuFrame::PIX_FMT_P010),
        other => Err(InteropError::UnsupportedFormat(format!(
            "VAAPI readback: unsupported VA image fourcc 0x{other:08x} (v1: NV12/P010 only)"
        ))),
    }
}

/// §5 even-dimension rule, checked before touching the driver (headless).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn validate_readback_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "VAAPI readback: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

// ── Driver handoff + pure assembly (Linux; no libva types) ─────────────────

/// Owned VA image bytes: the HW-gated handoff between the libva download
/// (needs a VA driver) and the pure assembly below.
///
/// `pitches`/`offsets` are the driver's per-plane values (`VAImage`
/// `pitches[0..2]`/`offsets[0..2]`); `data` is a full copy of the mapped
/// buffer taken while mapped, so the image is already unmapped+destroyed
/// when this value exists ("surface released at copy end").
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
#[derive(Debug)]
struct VaImageBytes {
    fourcc: u32,
    width: u32,
    height: u32,
    pitches: [u32; 2],
    offsets: [u32; 2],
    data: Vec<u8>,
}

/// Copy `rows` content rows of `row_bytes` each from `data` at `offset` with
/// source stride `src_stride` into a compact owned buffer (padding dropped).
///
/// All arithmetic is checked and every read is bounds-validated: driver
/// pitches are untrusted input, so overruns report `VaapiExport` instead of
/// panicking or reading out of bounds.
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn extract_plane_rows(
    data: &[u8],
    offset: usize,
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, InteropError> {
    if src_stride < row_bytes {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: plane stride {src_stride} narrower than row content {row_bytes}"
        )));
    }
    let span = src_stride
        .checked_mul(rows)
        .ok_or_else(|| InteropError::VaapiExport("VAAPI readback: stride*rows overflow".into()))?;
    let end = offset.checked_add(span).ok_or_else(|| {
        InteropError::VaapiExport("VAAPI readback: plane offset+span overflow".into())
    })?;
    if end > data.len() {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: plane range [{offset}..{end}) overruns mapped buffer (len {})",
            data.len()
        )));
    }
    let mut out = vec![
        0u8;
        row_bytes.checked_mul(rows).ok_or_else(|| {
            InteropError::VaapiExport("VAAPI readback: row_bytes*rows overflow".into())
        })?
    ];
    for y in 0..rows {
        let src = offset + y * src_stride;
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&data[src..src + row_bytes]);
    }
    Ok(out)
}

/// Pure assembly: gate → extract → `CpuFrame::new`.
///
/// Everything here is headless-testable; the only HW-gated input is `img`
/// itself. Strides are compacted to content width (the §5 contract allows any
/// explicit stride; compact minimises fallback-path memory).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn assemble_cpu_frame(
    width: u32,
    height: u32,
    pts_us: i64,
    color: &ColorMetadata,
    img: &VaImageBytes,
) -> Result<CpuFrame, InteropError> {
    // Gate first: a rejected fourcc must never trigger a copy (probed by the
    // `gate_precedes_copy` test with deliberately overrunning offsets).
    let pix_fmt = va_fourcc_to_pix_fmt(img.fourcc)?;
    validate_readback_dims(width, height)?;
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
        InteropError::UnsupportedFormat(format!(
            "VAAPI readback: no byte width for pixel format {pix_fmt}"
        ))
    })?;
    // Derived images must cover the frame (mpv `vo_vaapi.c:271-272` checks
    // equality; cover is the relaxed equivalent for cropped surfaces).
    if img.width < width || img.height < height {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: image {}x{} smaller than frame {width}x{height}",
            img.width, img.height
        )));
    }
    let row_bytes = width as usize * bpp;
    let chroma_rows = height as usize / 2;
    let y = extract_plane_rows(
        &img.data,
        img.offsets[0] as usize,
        img.pitches[0] as usize,
        row_bytes,
        height as usize,
    )?;
    let uv = extract_plane_rows(
        &img.data,
        img.offsets[1] as usize,
        img.pitches[1] as usize,
        row_bytes,
        chroma_rows,
    )?;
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

// ── Download source seam (Linux) ────────────────────────────────────────────

/// HW-gated source of `VaImageBytes`: one synchronous download.
///
/// The trait is the headless test seam — `readback_vaapi_with_source` runs
/// the full orchestration (handle check → dims → download → assemble)
/// against scripted mocks, while the real `LibvaDownload` needs a VA driver
/// (feature-gated below). No per-row prober lives here: tier selection stays
/// in `ffi/src/lib.rs` (this module's `AGENTS.md` boundary).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
trait VaDownload {
    fn download(
        &self,
        surface_id: u32,
        drm_fd: std::os::raw::c_int,
        width: u32,
        height: u32,
    ) -> Result<VaImageBytes, InteropError>;
}

/// Shared orchestration for the real arm and the mock tests.
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn readback_vaapi_with_source(
    frame: &HwFrame,
    src: &dyn VaDownload,
) -> Result<CpuFrame, InteropError> {
    let (surface_id, drm_fd) = match &frame.handle {
        HwSurfaceHandle::Vaapi {
            surface_id,
            drm_device_fd,
        } => (*surface_id, *drm_device_fd),
        other => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "vaapi".into(),
                got: format!("{other:?}"),
            });
        }
    };
    // Dims are validated before the driver is touched (headless-probed:
    // `seam_skips_driver_on_bad_input` asserts zero driver calls).
    validate_readback_dims(frame.width, frame.height)?;
    let img = src.download(surface_id, drm_fd, frame.width, frame.height)?;
    assemble_cpu_frame(
        frame.width,
        frame.height,
        frame.pts_us,
        &frame.color_metadata,
        &img,
    )
}

/// Tier-1 readback: VA-API surface → owned `CpuFrame` (Linux + feature).
///
/// Runs synchronously on the render thread; the decoder surface is released
/// back to the pool when `frame` drops (the copy above holds no reference).
/// Error contract for the Part-2 call site (`render_frame`):
/// * `SurfaceTypeMismatch` — wrong handle kind (programming error, no retry).
/// * `UnsupportedFormat` — NV12/P010 gate or dims gate (fall to Tier 2).
/// * `VaapiExport`/`Other` — driver/download failure (skip the frame; the
///   existing render-thread once-per-session warning covers observability).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
pub fn readback_vaapi_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    readback_vaapi_with_source(frame, &LibvaDownload)
}

/// Stub for non-Linux / non-feature builds (mirrors the `import_*` stub).
#[cfg(not(all(feature = "linux-vaapi-vulkan", target_os = "linux")))]
pub fn readback_vaapi_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    let _ = frame;
    Err(InteropError::NotBuilt(
        "readback_vaapi_to_cpu requires feature 'linux-vaapi-vulkan' on Linux".into(),
    ))
}

// ── Real libva download (Linux + feature; HW-gated) ─────────────────────────

/// RAII `vaTerminate` for the temporary per-call display (mirrors the Tier-0
/// open-temporary-display shape in `import_vaapi_to_vulkan`).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
struct DisplayGuard(va_ffi::VADisplay);

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
impl Drop for DisplayGuard {
    fn drop(&mut self) {
        unsafe {
            va_ffi::vaTerminate(self.0);
        }
    }
}

/// Real [`VaDownload`]: `vaSyncSurface` → derive (checked) → create+get
/// fallback → map → copy → unmap+destroy, all inside one unsafe scope per
/// FFI call (`#![deny(unsafe_op_in_unsafe_fn)]`).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
struct LibvaDownload;

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
impl VaDownload for LibvaDownload {
    fn download(
        &self,
        surface_id: u32,
        drm_fd: std::os::raw::c_int,
        width: u32,
        height: u32,
    ) -> Result<VaImageBytes, InteropError> {
        use std::ffi::c_void;

        if drm_fd < 0 {
            return Err(InteropError::Other(
                "drm_device_fd is -1; readback needs a real fd from av_hwdevice_ctx_create".into(),
            ));
        }
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            return Err(InteropError::UnsupportedFormat(format!(
                "VAAPI readback: dimensions {width}x{height} exceed VAImage u16 range"
            )));
        }

        // ── Open a temporary VA display (Tier-0 shape) ──────────────────
        let display = unsafe { va_ffi::vaGetDisplayDRM(drm_fd) };
        if display.is_null() {
            return Err(InteropError::VaapiExport(
                "vaGetDisplayDRM returned NULL".into(),
            ));
        }
        let mut major = 0;
        let mut minor = 0;
        let st = unsafe { va_ffi::vaInitialize(display, &mut major, &mut minor) };
        if st != va_ffi::VA_STATUS_SUCCESS {
            unsafe {
                va_ffi::vaTerminate(display);
            }
            return Err(InteropError::VaapiExport(format!(
                "vaInitialize failed (status={st})"
            )));
        }
        let _display = DisplayGuard(display);

        // ── Sync: the render thread blocks here (§8) ────────────────────
        let st = unsafe { va_ffi::vaSyncSurface(display, surface_id) };
        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaSyncSurface failed (status={st})"
            )));
        }

        // ── Derive (preferred); create+get fallback (mpv `:265-289`) ────
        // SAFETY: `image` is a zeroed all-integer struct; every FFI call
        // below takes a valid pointer and its status is checked.
        let image: va_ffi::VAImage = unsafe {
            let mut image = std::mem::MaybeUninit::<va_ffi::VAImage>::zeroed().assume_init();
            let st = va_ffi::vaDeriveImage(display, surface_id, &mut image);
            let mut derived_ok = false;
            if st == va_ffi::VA_STATUS_SUCCESS {
                // Accept only gated fourccs at matching dims (mpv `:269-279`);
                // anything else is destroyed and falls through to create+get.
                if (image.format.fourcc == VA_FOURCC_NV12 || image.format.fourcc == VA_FOURCC_P010)
                    && image.width as u32 == width
                    && image.height as u32 == height
                    && image.num_planes >= 2
                {
                    derived_ok = true;
                } else {
                    va_ffi::vaDestroyImage(display, image.image_id);
                }
            }
            if !derived_ok {
                image = create_get_image(display, surface_id, width, height)?;
            }
            image
        };

        // Gate the final fourcc before mapping (defense in depth: the derive
        // path pre-checked, the create path asked for a gated format).
        if va_fourcc_to_pix_fmt(image.format.fourcc).is_err() {
            unsafe {
                va_ffi::vaDestroyImage(display, image.image_id);
            }
            return Err(InteropError::UnsupportedFormat(format!(
                "VAAPI readback: unsupported VA image fourcc 0x{:08x}",
                image.format.fourcc
            )));
        }
        if image.num_planes < 2 {
            unsafe {
                va_ffi::vaDestroyImage(display, image.image_id);
            }
            return Err(InteropError::VaapiExport(format!(
                "VAAPI readback: image has {} planes, need 2",
                image.num_planes
            )));
        }

        // ── Map → copy → unmap+destroy (surface released at copy end) ───
        // SAFETY: `buf` comes from a live image; `data_size` bounds the
        // mapped range (validated against plane extents before copying).
        let bytes: VaImageBytes = unsafe {
            let mut mapped: *mut c_void = std::ptr::null_mut();
            let st = va_ffi::vaMapBuffer(display, image.buf, &mut mapped);
            if st != va_ffi::VA_STATUS_SUCCESS || mapped.is_null() {
                va_ffi::vaDestroyImage(display, image.image_id);
                return Err(InteropError::VaapiExport(format!(
                    "vaMapBuffer failed (status={st})"
                )));
            }
            let data_size = image.data_size as usize;
            let mapped_bytes = std::slice::from_raw_parts(mapped as *const u8, data_size);
            // Validate plane extents against the mapped range *before* the
            // copy: a lying driver must not cause an out-of-bounds read.
            for plane in 0..2 {
                let end = (image.offsets[plane] as usize)
                    .checked_add(
                        (image.pitches[plane] as usize)
                            .checked_mul(if plane == 0 {
                                height as usize
                            } else {
                                height as usize / 2
                            })
                            .ok_or_else(|| {
                                InteropError::VaapiExport(
                                    "VAAPI readback: pitch*rows overflow".into(),
                                )
                            })?,
                    )
                    .ok_or_else(|| {
                        InteropError::VaapiExport("VAAPI readback: offset+span overflow".into())
                    })?;
                if end > data_size {
                    va_ffi::vaUnmapBuffer(display, image.buf);
                    va_ffi::vaDestroyImage(display, image.image_id);
                    return Err(InteropError::VaapiExport(format!(
                        "VAAPI readback: plane {plane} range end {end} exceeds data_size {data_size}"
                    )));
                }
            }
            let owned = mapped_bytes.to_vec();
            va_ffi::vaUnmapBuffer(display, image.buf);
            va_ffi::vaDestroyImage(display, image.image_id);
            VaImageBytes {
                fourcc: image.format.fourcc,
                width: image.width as u32,
                height: image.height as u32,
                pitches: [image.pitches[0], image.pitches[1]],
                offsets: [image.offsets[0], image.offsets[1]],
                data: owned,
            }
        };

        tracing::debug!(
            fourcc = format!("{:08x}", bytes.fourcc),
            width = bytes.width,
            height = bytes.height,
            "VA-API → CPU readback complete"
        );
        Ok(bytes)
    }
}

/// Create+get fallback: enumerate image formats, prefer NV12 then P010
/// (mpv `va_image_format_from_imgfmt`), create at frame dims, `vaGetImage`
/// the full surface. Returns a live image the caller must destroy.
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
unsafe fn create_get_image(
    display: va_ffi::VADisplay,
    surface_id: u32,
    width: u32,
    height: u32,
) -> Result<va_ffi::VAImage, InteropError> {
    // SAFETY: caller guarantees a live initialised display; every FFI call
    // below takes valid pointers and its status is checked.
    unsafe {
        let max = va_ffi::vaMaxNumImageFormats(display);
        if max <= 0 || max > 1024 {
            return Err(InteropError::VaapiExport(format!(
                "vaMaxNumImageFormats returned {max}"
            )));
        }
        let mut formats = vec![
            std::mem::MaybeUninit::<va_ffi::VAImageFormat>::zeroed()
                .assume_init();
            max as usize
        ];
        let mut count = 0;
        let st = va_ffi::vaQueryImageFormats(display, formats.as_mut_ptr(), &mut count);
        if st != va_ffi::VA_STATUS_SUCCESS || count <= 0 {
            return Err(InteropError::VaapiExport(format!(
                "vaQueryImageFormats failed (status={st}, count={count})"
            )));
        }
        let formats = &formats[..count as usize];
        let mut chosen: Option<va_ffi::VAImageFormat> = None;
        for want in [VA_FOURCC_NV12, VA_FOURCC_P010] {
            if let Some(f) = formats.iter().find(|f| f.fourcc == want) {
                chosen = Some(*f);
                break;
            }
        }
        let mut format = chosen.ok_or_else(|| {
            InteropError::UnsupportedFormat(
                "VAAPI readback: driver offers no NV12/P010 image format".into(),
            )
        })?;

        let mut image = std::mem::MaybeUninit::<va_ffi::VAImage>::zeroed().assume_init();
        let st = va_ffi::vaCreateImage(
            display,
            &mut format,
            width as std::os::raw::c_int,
            height as std::os::raw::c_int,
            &mut image,
        );
        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaCreateImage failed (status={st})"
            )));
        }
        let st = va_ffi::vaGetImage(
            display,
            surface_id,
            0,
            0,
            width as std::os::raw::c_uint,
            height as std::os::raw::c_uint,
            image.image_id,
        );
        if st != va_ffi::VA_STATUS_SUCCESS {
            va_ffi::vaDestroyImage(display, image.image_id);
            return Err(InteropError::VaapiExport(format!(
                "vaGetImage failed (status={st})"
            )));
        }
        Ok(image)
    }
}

// ── Tier-1 readback tests (docs/14 §10.1–10.5, headless slice) ─────────────────
//
// Everything here runs without a GPU/driver: param validation, the NV12/P010
// gate matrix, stride math, and scripted driver-outcome sequences through the
// `VaDownload` seam. Real transfer (`LibvaDownload`) needs a VAAPI device and
// is covered by the HW-gated test at the bottom (honestly `#[ignore]`d here).
//
// These tests are Linux-gated (the `Vaapi` handle variant exists only there)
// but feature-free, so they run in the stub suite
// (`cargo test --workspace --no-default-features`) as well as the feature build.

#[cfg(all(test, target_os = "linux"))]
mod readback_tests {
    use super::*;
    use std::cell::Cell;

    /// Fill `len` bytes with position-dependent content (`(i*7+1)%256`), the
    /// same readable pattern decode's `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    /// Synthetic downloaded image: 8x4 NV12 with padded pitches
    /// (stride 12 > content 8), chroma plane offset past luma + 4 pad bytes.
    fn mock_nv12_image() -> VaImageBytes {
        let stride = 12usize;
        let mut data = vec![0u8; stride * 4 + 4 + stride * 2];
        let luma = patterned(stride * 4);
        let chroma = patterned(stride * 2);
        data[0..stride * 4].copy_from_slice(&luma);
        let coff = stride * 4 + 4;
        data[coff..coff + stride * 2].copy_from_slice(&chroma);
        VaImageBytes {
            fourcc: VA_FOURCC_NV12,
            width: 8,
            height: 4,
            pitches: [stride as u32, stride as u32],
            offsets: [0, coff as u32],
            data,
        }
    }

    // ── Fourcc literals (docs/22 §5 drift-guard pattern: pin both spellings) ──

    #[test]
    fn fourcc_literals_match_ascii_and_header() {
        assert_eq!(VA_FOURCC_NV12, u32::from_le_bytes(*b"NV12"));
        assert_eq!(VA_FOURCC_P010, u32::from_le_bytes(*b"P010"));
        // libva va.h values (checked into the test so a header bump is loud).
        assert_eq!(VA_FOURCC_NV12, 0x3231564E);
        assert_eq!(VA_FOURCC_P010, 0x30313050);
    }

    // ── Gate matrix (§10.3) ──

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(
            va_fourcc_to_pix_fmt(VA_FOURCC_NV12).expect("NV12 gated"),
            CpuFrame::PIX_FMT_NV12
        );
        assert_eq!(
            va_fourcc_to_pix_fmt(VA_FOURCC_P010).expect("P010 gated"),
            CpuFrame::PIX_FMT_P010
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // YV12/I420 (planar triple), YUY2 (packed), NV21 (swapped chroma),
        // ARGB/xRGB (RGB), P016 (16-bit variant, not v1), zero/garbage.
        for fourcc in [
            u32::from_le_bytes(*b"YV12"),
            u32::from_le_bytes(*b"I420"),
            u32::from_le_bytes(*b"YUY2"),
            u32::from_le_bytes(*b"NV21"),
            u32::from_le_bytes(*b"ARGB"),
            u32::from_le_bytes(*b"XR30"),
            u32::from_le_bytes(*b"P016"),
            0,
            0xDEAD_BEEF,
        ] {
            let err = va_fourcc_to_pix_fmt(fourcc).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "fourcc 0x{fourcc:08x}: wrong variant: {err}"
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
    fn extract_rows_padded_nv12() {
        // Mapped buffer: luma stride 12 (content 8), 4 pad bytes, chroma.
        let stride = 12usize;
        let mut data = vec![0u8; stride * 4 + 4 + stride * 2];
        data[0..stride * 4].copy_from_slice(&patterned(stride * 4));
        let coff = stride * 4 + 4;
        data[coff..coff + stride * 2].copy_from_slice(&patterned(stride * 2));
        let y = extract_plane_rows(&data, 0, stride, 8, 4).expect("luma extract");
        assert_eq!(y.len(), 32);
        assert_eq!(&y[0..8], &patterned(stride * 4)[0..8]);
        assert_eq!(&y[24..32], &patterned(stride * 4)[36..44]);
        let uv = extract_plane_rows(&data, coff, stride, 8, 2).expect("chroma extract");
        assert_eq!(uv.len(), 16);
        assert_eq!(&uv[8..16], &patterned(stride * 2)[12..20]);
    }

    #[test]
    fn extract_rows_p010_widths() {
        // 8-wide P010: content row = 16 bytes, driver stride 24.
        let data = patterned(24 * 6);
        let y = extract_plane_rows(&data, 0, 24, 16, 4).expect("luma");
        assert_eq!(y.len(), 64);
        assert_eq!(&y[16..32], &data[24..40]);
        let uv = extract_plane_rows(&data, 24 * 4, 24, 16, 2).expect("chroma");
        assert_eq!(uv.len(), 32);
    }

    #[test]
    fn extract_rows_rejects_overruns() {
        let data = patterned(64);
        // Stride narrower than content.
        assert!(extract_plane_rows(&data, 0, 4, 8, 4).is_err());
        // Offset outside the buffer.
        assert!(extract_plane_rows(&data, 100, 8, 8, 1).is_err());
        // Rows run past the end.
        assert!(extract_plane_rows(&data, 0, 8, 8, 100).is_err());
        // Offset+span overflow (must error, never panic/wrap).
        assert!(extract_plane_rows(&data, usize::MAX - 4, 8, 8, 1).is_err());
        // Stride*rows overflow.
        assert!(extract_plane_rows(&data, 0, usize::MAX / 2 + 1, 8, 3).is_err());
        // Zero rows is a well-defined empty copy.
        assert_eq!(
            extract_plane_rows(&data, 0, 8, 8, 0).expect("empty"),
            Vec::<u8>::new()
        );
    }

    // ── Pure assembly (§10.1: layout math end to end) ──

    #[test]
    fn assemble_nv12_mock() {
        let img = mock_nv12_image();
        let color = ColorMetadata {
            color_primaries: 1,
            ..ColorMetadata::default()
        };
        let cpu = assemble_cpu_frame(8, 4, 4321, &color, &img).expect("assemble");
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
        // 8x4 P010, stride 24, content 16.
        let stride = 24usize;
        let data = patterned(stride * 6);
        let img = VaImageBytes {
            fourcc: VA_FOURCC_P010,
            width: 8,
            height: 4,
            pitches: [stride as u32, stride as u32],
            offsets: [0, (stride * 4) as u32],
            data,
        };
        let cpu = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img).expect("assemble");
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        assert_eq!(cpu.strides, [16, 16]);
        assert_eq!(cpu.planes[0].len(), 64);
        assert_eq!(cpu.planes[1].len(), 32);
        assert_eq!(cpu.row(0, 0).expect("row").len(), 16);
    }

    #[test]
    fn gate_precedes_copy() {
        // Overrunning offsets would fail the copy — but the fourcc gate must
        // fire first (proves gate-before-map ordering for the real arm).
        let img = VaImageBytes {
            fourcc: u32::from_le_bytes(*b"YV12"),
            width: 8,
            height: 4,
            pitches: [8, 8],
            offsets: [usize::MAX as u32, 0],
            data: vec![0u8; 64],
        };
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img)
            .expect_err("gate must fire");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn assemble_rejects_small_image() {
        let mut img = mock_nv12_image();
        img.width = 4; // driver image smaller than the frame
        let err =
            assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img).expect_err("must reject");
        assert!(matches!(err, InteropError::VaapiExport(_)), "msg: {err}");
    }

    // ── Seam sequences: scripted driver outcomes (§10.4 analog) ──

    /// Scripted [`VaDownload`]: records calls, replays one outcome.
    struct MockDownload {
        calls: Cell<usize>,
        last_fd: Cell<std::os::raw::c_int>,
        outcome: Result<VaImageBytes, String>,
    }

    impl MockDownload {
        fn ok() -> Self {
            Self {
                calls: Cell::new(0),
                last_fd: Cell::new(-999),
                outcome: Ok(mock_nv12_image()),
            }
        }

        fn failing(msg: &str) -> Self {
            Self {
                calls: Cell::new(0),
                last_fd: Cell::new(-999),
                outcome: Err(msg.into()),
            }
        }
    }

    impl VaDownload for MockDownload {
        fn download(
            &self,
            _surface: u32,
            drm_fd: std::os::raw::c_int,
            _w: u32,
            _h: u32,
        ) -> Result<VaImageBytes, InteropError> {
            self.calls.set(self.calls.get() + 1);
            self.last_fd.set(drm_fd);
            match &self.outcome {
                Ok(img) => Ok(VaImageBytes {
                    fourcc: img.fourcc,
                    width: img.width,
                    height: img.height,
                    pitches: img.pitches,
                    offsets: img.offsets,
                    data: img.data.clone(),
                }),
                Err(msg) => Err(InteropError::VaapiExport(msg.clone())),
            }
        }
    }

    fn vaapi_frame(w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 7,
                drm_device_fd: 11,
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
        let mock = MockDownload::ok();
        let cpu = readback_vaapi_with_source(&vaapi_frame(8, 4), &mock).expect("readback");
        assert_eq!(mock.calls.get(), 1);
        assert_eq!(mock.last_fd.get(), 11); // fd forwarded to the driver
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 9000);
    }

    #[test]
    fn seam_propagates_driver_failure() {
        let mock = MockDownload::failing("vaSyncSurface failed (status=-1)");
        let err =
            readback_vaapi_with_source(&vaapi_frame(8, 4), &mock).expect_err("must propagate");
        assert_eq!(mock.calls.get(), 1);
        assert!(
            matches!(err, InteropError::VaapiExport(_)),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("vaSyncSurface"), "msg: {err}");
    }

    // ── Stub entry contracts (no feature: nothing linked) ──

    /// Without the feature both entries report `NotBuilt` before touching
    /// anything (mirrors the NVDEC stub test; the device dangle is safe —
    /// stubs return before dereferencing it).
    #[cfg(not(feature = "linux-vaapi-vulkan"))]
    #[test]
    fn stub_entries_report_not_built() {
        let frame = vaapi_frame(8, 4);
        // SAFETY: stubs return `NotBuilt` before touching `device`.
        let device: &VulkanDevice =
            unsafe { &*std::ptr::NonNull::<VulkanDevice>::dangling().as_ptr() };
        assert!(matches!(
            import_vaapi_to_vulkan(&frame, device)
                .err()
                .expect("stub must err"),
            InteropError::NotBuilt(_)
        ));
        assert!(matches!(
            readback_vaapi_to_cpu(&frame).expect_err("stub"),
            InteropError::NotBuilt(_)
        ));
    }

    #[test]
    fn seam_skips_driver_on_bad_input() {
        let mock = MockDownload::ok();
        // Wrong handle kind: mismatch before any driver call.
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
        let err = readback_vaapi_with_source(&sw, &mock).expect_err("mismatch");
        assert!(
            matches!(err, InteropError::SurfaceTypeMismatch { .. }),
            "wrong variant: {err}"
        );
        // Odd height: dims gate before any driver call.
        let odd = vaapi_frame(8, 5);
        let err = readback_vaapi_with_source(&odd, &mock).expect_err("odd height");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
        assert_eq!(mock.calls.get(), 0, "driver must not be touched");
    }

    // ── HW-gated squared-away items (need a real VAAPI device) ──

    /// Real transfer needs HW: a VA driver, a DRM render node, and a decoded
    /// VAAPI surface. This VM has none (`/dev/dri` absent, no GPU), so the
    /// honest coverage here is graceful failure, not pixels.
    ///
    /// Box/HW needs for the full §10.8 case: Intel/AMD iGPU or dGPU with a
    /// VAAPI driver, `/dev/dri/renderD128`, H.264 clip; run with
    /// `cargo test -p engine-interop --features linux-vaapi-vulkan
    /// -- --ignored` on that box.
    #[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
    #[test]
    fn real_download_rejects_dead_fd_without_hanging() {
        // fd -1 is rejected before any libva call (no driver, no hang).
        let frame = HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 0,
                drm_device_fd: -1,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = readback_vaapi_to_cpu(&frame).expect_err("dead fd must fail");
        assert!(
            err.to_string().contains("-1"),
            "unexpected error (must name the dead fd): {err}"
        );
    }

    /// Full §10.8 pixel-compare (Tier-1 vs Tier-0 frame): HW-gated, ignored
    /// here. Kept as a named placeholder so the acceptance case is not lost.
    #[test]
    #[ignore = "needs VAAPI device + decoded surface (real HW, docs/14 §10.8)"]
    fn hw_pixel_compare_vs_zero_copy() {
        // On the HW box: decode H.264 via VAAPI → readback_vaapi_to_cpu →
        // upload → pixel-compare vs the DMA-BUF import frame (8-bit rounding
        // tolerance, not bit-exact); assert frame time < 2x Tier-0 median.
    }

    /// `VAImage` layout drift guard (docs/22 §5 pattern): the repr must match
    /// `va/va.h:4706-4746` exactly (u16 dims included).
    #[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
    #[test]
    fn va_image_layout_matches_header() {
        use super::va_ffi::{VAImage, VAImageFormat};
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<VAImageFormat>(), 48);
        assert_eq!(size_of::<VAImage>(), 120);
        assert_eq!(offset_of!(VAImage, image_id), 0);
        assert_eq!(offset_of!(VAImage, format), 4);
        assert_eq!(offset_of!(VAImage, buf), 52);
        assert_eq!(offset_of!(VAImage, width), 56);
        assert_eq!(offset_of!(VAImage, height), 58);
        assert_eq!(offset_of!(VAImage, data_size), 60);
        assert_eq!(offset_of!(VAImage, num_planes), 64);
        assert_eq!(offset_of!(VAImage, pitches), 68);
        assert_eq!(offset_of!(VAImage, offsets), 80);
    }
}
