//! Hardware frame handle — the output of the decode pipeline.
//!
//! A [`HwFrame`] wraps an `AVFrame` that lives in GPU memory. Its
//! [`HwSurfaceHandle`] is an opaque platform-specific handle that the
//! interop layer in `engine-interop` imports into the target GPU backend.
//!
//! The frame is reference-counted via `AVFrame`'s internal buffer pool;
//! dropping the [`HwFrame`] releases it back to the decoder's surface pool.

use std::sync::Arc;

// ── HwSurfaceHandle ─────────────────────────────────────────────────────────

/// Opaque platform-specific GPU surface handle extracted from `AVFrame`.
///
/// Each variant corresponds to one row in the interop matrix. Only the
/// variant matching the current platform/OS is compiled in.
#[derive(Debug)]
#[non_exhaustive]
pub enum HwSurfaceHandle {
    /// Linux VA-API: `VASurfaceID` (u32) + the DRM render node fd that owns it.
    ///
    /// `surface_id` is extracted from `AVFrame::data[3]`.
    /// `drm_device_fd` is the file descriptor of the DRM device used to open
    /// the VAAPI device; the interop layer uses it to export a DMA-BUF fd via
    /// `vaExportSurfaceHandle`. Set to `-1` in Phase 0 (not yet needed).
    #[cfg(target_os = "linux")]
    Vaapi {
        surface_id: u32,
        drm_device_fd: std::os::unix::io::RawFd,
    },

    /// Linux NVDEC: CUDA device pointer (`CUdeviceptr`) for the luma plane.
    #[cfg(target_os = "linux")]
    Nvdec { cu_device_ptr: u64 },

    /// macOS VideoToolbox: `CVPixelBufferRef` (retained).
    #[cfg(target_os = "macos")]
    VideoToolbox {
        /// Raw pointer to the `CVPixelBuffer`. The engine holds a retain
        /// that is released when this handle is dropped.
        cv_pixel_buffer: *mut std::ffi::c_void,
    },

    /// Windows D3D11VA: pointer to `ID3D11Texture2D` + subresource index.
    #[cfg(target_os = "windows")]
    D3d11va {
        texture_ptr: *mut std::ffi::c_void,
        subresource: u32,
    },

    /// Software fallback: frame data lives in a CPU-side buffer.
    ///
    /// This variant is always compiled in so that the type is usable on every
    /// platform, even when no hw accelerator is present.
    Software {
        width: u32,
        height: u32,
        /// Pixel format (`AV_PIX_FMT_*` value as i32).
        pix_fmt: i32,
    },
}

// SAFETY: the raw pointers inside are valid for the lifetime of the `AVFrame`
// that backs this `HwFrame`, and `HwFrame` is not `Clone`.
unsafe impl Send for HwSurfaceHandle {}
unsafe impl Sync for HwSurfaceHandle {}

// ── NvdecFrameLayout ─────────────────────────────────────────────────────────

/// Decode-owned NVDEC readback inputs beyond the handle.
///
/// `HwSurfaceHandle::Nvdec` carries the luma `CUdeviceptr` only. The
/// interop row documents four more decode-owned inputs in its
/// `NvdecReadbackLayout` (`interop/src/linux_nvdec_vulkan.rs`). This struct
/// names them with the same field names and units so the render-thread
/// caller maps them across one by one. Field sources: `AVFrame.data[1]`,
/// `AVFrame.linesize[0..2]`, the frames-context `sw_format`, and
/// `AVCUDADeviceContext.cuda_ctx` through the frame's `hw_frames_ctx`
/// chain. Built by [`HwFrame::nvdec_layout`] while the frame's
/// drop guard keeps the `AVFrame` alive.
#[derive(Debug, Clone, Copy)]
pub struct NvdecFrameLayout {
    /// `AV_PIX_FMT_*` value of the CUDA planes (v1: NV12 or P010).
    /// Read from the frames-context `sw_format` when the device chain is
    /// reachable, else the frame format.
    pub pix_fmt: i32,
    /// `CUdeviceptr` for the chroma plane (`AVFrame.data[1]`). Never zero.
    pub chroma_device_ptr: u64,
    /// Device row stride in bytes per plane (`AVFrame.linesize[0..2]`).
    pub src_pitches: [usize; 2],
    /// Decode CUDA context (`AVCUDADeviceContext.cuda_ctx`) as `u64`.
    /// `None` when the device chain is unreachable. The copy refuses `None`.
    pub cuda_context: Option<u64>,
}

// ── ColorMetadata ────────────────────────────────────────────────────────────

/// Colour space metadata extracted from the bitstream, passed to the render
/// pipeline for colour management.
#[derive(Debug, Clone, Default)]
pub struct ColorMetadata {
    /// `AVCOL_PRI_*` value (colour primaries).
    pub color_primaries: i32,
    /// `AVCOL_TRC_*` value (transfer characteristic / gamma curve).
    pub color_trc: i32,
    /// `AVCOL_SPC_*` value (YCbCr matrix coefficients).
    pub colorspace: i32,
    /// `AVCOL_RANGE_*` value (limited vs. full swing).
    pub color_range: i32,
    /// `AVCHROMA_LOC_*` value (chroma sample location).
    ///
    /// 0 = unspecified; 1 = left (MPEG/BT.601 default); 2 = centre.
    /// Passed to `pl_chroma_from_av()` in the render shim.
    pub chroma_location: i32,
    /// HDR10 static metadata (if present in the bitstream).
    pub hdr10: Option<Hdr10Metadata>,
}

/// HDR10 static metadata (SMPTE ST 2086 / CTA-861-G).
#[derive(Debug, Clone)]
pub struct Hdr10Metadata {
    /// Display primaries Red X (scaled by 50000).
    pub display_primaries_rx: u16,
    pub display_primaries_ry: u16,
    pub display_primaries_gx: u16,
    pub display_primaries_gy: u16,
    pub display_primaries_bx: u16,
    pub display_primaries_by: u16,
    /// White point (scaled by 50000).
    pub white_point_x: u16,
    pub white_point_y: u16,
    /// Max display luminance (scaled by 10000, cd/m²).
    pub max_luminance: u32,
    /// Min display luminance (scaled by 10000, cd/m²).
    pub min_luminance: u32,
    /// MaxCLL / MaxFALL (cd/m²).
    pub max_content_light_level: u16,
    pub max_frame_average_light_level: u16,
}

// ── HwFrame ──────────────────────────────────────────────────────────────────

/// A single decoded video frame living on GPU memory (or CPU for software).
///
/// The `_drop_guard` field keeps the backing `AVFrame` alive until this struct
/// is dropped. The `handle` field provides the native surface pointer for the
/// interop layer.
pub struct HwFrame {
    /// Native GPU surface handle for the interop layer.
    pub handle: HwSurfaceHandle,
    /// Presentation timestamp in microseconds (from `AVFrame::pts`).
    pub pts_us: i64,
    /// Frame duration in microseconds (0 if unknown).
    pub duration_us: i64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Frame sequence number since the start of the stream (0-based).
    pub frame_number: u64,
    /// Colour space / HDR metadata extracted from the bitstream.
    pub color_metadata: ColorMetadata,
    /// Keeps the backing `AVFrame *` alive. When dropped, the surface returns
    /// to the decoder's pool.
    pub(crate) _drop_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl HwFrame {
    /// Construct a new `HwFrame`, leaving `_drop_guard` empty.
    ///
    /// The caller is responsible for attaching a drop guard if the frame
    /// borrows GPU memory that must be kept alive (see
    /// [`VideoDecoder::decode_one_frame`][crate::decoder::VideoDecoder]).
    pub fn new(
        handle: HwSurfaceHandle,
        pts_us: i64,
        duration_us: i64,
        width: u32,
        height: u32,
        frame_number: u64,
        color_metadata: ColorMetadata,
    ) -> Self {
        Self {
            handle,
            pts_us,
            duration_us,
            width,
            height,
            frame_number,
            color_metadata,
            _drop_guard: None,
        }
    }

    /// PTS as seconds (floating point, for display).
    pub fn pts_seconds(&self) -> f64 {
        self.pts_us as f64 / 1_000_000.0
    }

    /// Attach a drop guard that keeps the backing GPU surface alive until this
    /// `HwFrame` is dropped.
    ///
    /// The decode crate attaches a refcounted `AVFrame` clone here so the
    /// VAAPI surface (or software buffer) stays valid while the interop and
    /// render pipeline processes the frame; dropping the `HwFrame` returns the
    /// surface to the decoder's pool.
    pub fn with_drop_guard(mut self, guard: Arc<dyn std::any::Any + Send + Sync>) -> Self {
        self._drop_guard = Some(guard);
        self
    }

    /// Clone the backing-store guard, if any.
    ///
    /// The D3D11VA import path (`interop/src/windows_d3d11va_d3d.rs`) moves a
    /// clone into the `D3dFrame` it returns: `AddRef` pins the *texture* but not the *pool slot*, so the
    /// source `AVFrame` must stay alive until `engine_release_frame`
    /// (docs/19 §1d). Cloning extends the slot hold without disturbing the
    /// `HwFrame` itself.
    pub fn drop_guard(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        self._drop_guard.clone()
    }
}

impl std::fmt::Debug for HwFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HwFrame")
            .field("pts_us", &self.pts_us)
            .field("pts_seconds", &self.pts_seconds())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_number", &self.frame_number)
            .finish()
    }
}

// ── CpuFrame ──────────────────────────────────────────────────────────────────

/// Owned CPU-side frame carrier (Tier-1 fallback design, §5).
///
/// Both Tier-1 readback arms (one per `interop/` row) and Tier-2 software
/// upload converge on this type: each readback arm allocates and fills a
/// `CpuFrame` synchronously, and the shared render-side upload entry point
/// (`render_software_upload`, implemented by a sibling step) consumes it.
/// Tier-1 holds the decoder surface only for the duration of the copy; the
/// `CpuFrame` itself owns plain CPU memory (`Vec`s), so it drops on any
/// thread with no GPU drop-order constraint.
///
/// [`HwFrame::to_cpu_frame`][HwFrame#method.to_cpu_frame] (implemented next
/// to the decode extract path in `decoder.rs`) materialises a `CpuFrame`
/// from a live software `AVFrame`.
#[derive(Debug, Clone)]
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

impl CpuFrame {
    /// Numeric value of `AV_PIX_FMT_NV12` for the linked FFmpeg
    /// (libavutil 59.x; verified by compiling against the real header).
    ///
    /// Kept as a literal so this type (and its validation) works in stub
    /// builds without the `ffmpeg` feature. A ffmpeg-gated unit test asserts
    /// it matches `ffmpeg-sys-next::AVPixelFormat::AV_PIX_FMT_NV12`.
    pub const PIX_FMT_NV12: i32 = 23;
    /// Numeric value of `AV_PIX_FMT_P010LE` (== `AV_PIX_FMT_P010` on
    /// little-endian targets, which is every target this engine supports).
    ///
    /// Same literal-vs-binding rationale as [`PIX_FMT_NV12`][Self::PIX_FMT_NV12].
    pub const PIX_FMT_P010: i32 = 158;

    /// v1 format gate: NV12 and P010 only (§5 "Source format gate").
    pub fn is_supported_pix_fmt(pix_fmt: i32) -> bool {
        pix_fmt == Self::PIX_FMT_NV12 || pix_fmt == Self::PIX_FMT_P010
    }

    /// Bytes per pixel per row-byte unit: 1 for NV12, 2 for P010 (u16 LE).
    /// Returns `None` for unsupported formats.
    pub fn bytes_per_pixel(pix_fmt: i32) -> Option<usize> {
        match pix_fmt {
            Self::PIX_FMT_NV12 => Some(1),
            Self::PIX_FMT_P010 => Some(2),
            _ => None,
        }
    }

    /// Number of rows in `plane` (0 = luma at full height, 1 = chroma at half
    /// height). Returns `None` for an out-of-range plane index.
    pub fn plane_height(height: u32, plane: usize) -> Option<u32> {
        match plane {
            0 => Some(height),
            1 => Some(height / 2),
            _ => None,
        }
    }

    /// Validating constructor enforcing the §5 layout contract.
    ///
    /// * `pix_fmt` must be NV12 or P010, else `DecodeError::SurfaceExtract`
    ///   (the decode-crate spelling of the design's `UnsupportedFormat`).
    /// * Height must be even (odd heights are `UnsupportedFormat` per §5);
    ///   width must be even too, otherwise the half-width chroma plane has
    ///   no well-defined size.
    /// * Each stride must cover its row (`stride >= width * bpp`) and each
    ///   plane buffer must hold exactly `stride * plane_height` bytes
    ///   (padding preserved — the uploader never assumes
    ///   `stride == width * bpp`).
    pub fn new(
        width: u32,
        height: u32,
        pix_fmt: i32,
        planes: [Vec<u8>; 2],
        strides: [usize; 2],
        color_metadata: ColorMetadata,
        pts_us: i64,
    ) -> Result<Self, crate::DecodeError> {
        let bpp = Self::bytes_per_pixel(pix_fmt).ok_or_else(|| {
            crate::DecodeError::SurfaceExtract(format!(
                "unsupported pixel format {pix_fmt} for CpuFrame (v1: NV12/P010 only)"
            ))
        })?;
        if width == 0 || height == 0 {
            return Err(crate::DecodeError::SurfaceExtract(format!(
                "invalid CpuFrame dimensions {width}x{height}"
            )));
        }
        if height % 2 != 0 {
            return Err(crate::DecodeError::SurfaceExtract(format!(
                "odd CpuFrame height {height} (NV12/P010 require even heights)"
            )));
        }
        if width % 2 != 0 {
            return Err(crate::DecodeError::SurfaceExtract(format!(
                "odd CpuFrame width {width} (NV12/P010 require even widths)"
            )));
        }
        let row_bytes = width as usize * bpp;
        for plane in 0..2 {
            let plane_rows = Self::plane_height(height, plane).expect("plane < 2");
            if strides[plane] < row_bytes {
                return Err(crate::DecodeError::SurfaceExtract(format!(
                    "CpuFrame plane {plane} stride {} smaller than row width {row_bytes}",
                    strides[plane],
                )));
            }
            let want = strides[plane] * plane_rows as usize;
            if planes[plane].len() != want {
                return Err(crate::DecodeError::SurfaceExtract(format!(
                    "CpuFrame plane {plane} size {} != stride {} x rows {plane_rows}",
                    planes[plane].len(),
                    strides[plane],
                )));
            }
        }
        Ok(Self {
            width,
            height,
            pix_fmt,
            planes,
            strides,
            color_metadata,
            pts_us,
        })
    }

    /// Stride-independent row extraction: the `y`-th row of `plane` as exactly
    /// `width * bpp` content bytes (padding excluded).
    ///
    /// Returns `None` when `plane` is out of range, `y` is past the plane
    /// height, or the row would overrun the plane buffer.
    pub fn row(&self, plane: usize, y: u32) -> Option<&[u8]> {
        let plane_rows = Self::plane_height(self.height, plane)?;
        if y >= plane_rows {
            return None;
        }
        // `bpp` is always `Some` here: `new` guarantees a supported format,
        // and every other constructor funnels through `new`.
        let row_bytes = self.width as usize * Self::bytes_per_pixel(self.pix_fmt)?;
        let start = y as usize * self.strides[plane];
        let end = start.checked_add(row_bytes)?;
        self.planes[plane].get(start..end)
    }
}

/// Copy the NV12/P010 planes out of a live `AVFrame` (FFmpeg-only).
///
/// Reads `data[0..2]` + `linesize[0..2]` + dimensions + format and returns
/// owned plane buffers with explicit strides. The caller must guarantee the
/// frame outlives the call (for [`HwFrame::to_cpu_frame`] this is the
/// `_drop_guard` lifetime); the returned `Vec`s are independent copies.
///
/// `linesize` values are validated positive; formats outside NV12/P010 and
/// odd dimensions are rejected exactly like [`CpuFrame::new`] rejects them
/// (via `new`, so the gate logic lives in one place).
#[cfg(feature = "ffmpeg")]
pub(crate) fn copy_cpu_planes(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<([Vec<u8>; 2], [usize; 2]), crate::DecodeError> {
    let width = frame.width as u32;
    let height = frame.height as u32;
    let pix_fmt = frame.format;
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
        crate::DecodeError::SurfaceExtract(format!(
            "unsupported pixel format {pix_fmt} for CpuFrame (v1: NV12/P010 only)"
        ))
    })?;
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "invalid CpuFrame dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    let row_bytes = width as usize * bpp;
    let mut planes: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    let mut strides = [0usize; 2];
    for plane in 0..2 {
        let linesize = frame.linesize[plane];
        if linesize <= 0 || (linesize as usize) < row_bytes {
            return Err(crate::DecodeError::SurfaceExtract(format!(
                "AVFrame plane {plane} linesize {linesize} smaller than row width {row_bytes}"
            )));
        }
        let stride = linesize as usize;
        let rows = CpuFrame::plane_height(height, plane).expect("plane < 2") as usize;
        let mut buf = vec![0u8; stride * rows];
        // SAFETY: `data[plane]` points at `linesize * rows` readable bytes
        // for a valid decoded software AVFrame, and the caller guarantees
        // the frame outlives this copy.
        unsafe {
            let src = frame.data[plane] as *const u8;
            if src.is_null() {
                return Err(crate::DecodeError::SurfaceExtract(format!(
                    "AVFrame plane {plane} data pointer is null"
                )));
            }
            for y in 0..rows {
                let src_row = src.add(y * stride);
                let dst_row = buf.as_mut_ptr().add(y * stride);
                std::ptr::copy_nonoverlapping(src_row, dst_row, stride);
            }
        }
        planes[plane] = buf;
        strides[plane] = stride;
    }
    Ok((planes, strides))
}

// ── Color extraction helper (FFmpeg-only) ─────────────────────────────────────

// ── Missing ffmpeg-sys-next bindings ─────────────────────────────────────────
//
// `ffmpeg-sys-next` does not currently generate Rust structs for
// `AVMasteringDisplayMetadata` or `AVContentLightMetadata` even though it does
// bind the `AV_FRAME_DATA_*` enum variants that reference them.  We define
// them here from the FFmpeg 5-7 headers, which have a stable layout:
//
//   libavutil/mastering_display_metadata.h (all fields unchanged since FFmpeg 4)
//
// Verified against FFmpeg 7.0 source.

/// `AVMasteringDisplayMetadata` — SMPTE ST 2086 mastering display metadata.
///
/// Layout matches the C struct exactly (all fields are AVRational = 8 bytes).
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvMasteringDisplayMetadata {
    /// CIE 1931 xy chromaticity coordinates — `[primary][xy]` order (R, G, B).
    display_primaries: [[ffmpeg_sys_next::AVRational; 2]; 3],
    /// CIE 1931 xy chromaticity of the white point.
    white_point: [ffmpeg_sys_next::AVRational; 2],
    /// Min display luminance (cd/m²).
    min_luminance: ffmpeg_sys_next::AVRational,
    /// Max display luminance (cd/m²).
    max_luminance: ffmpeg_sys_next::AVRational,
    /// Non-zero if `display_primaries` and `white_point` are valid.
    has_primaries: i32,
    /// Non-zero if `min_luminance` / `max_luminance` are valid.
    has_luminance: i32,
}

/// `AVContentLightMetadata` — CTA-861-G content light level.
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvContentLightMetadata {
    /// Max content light level (cd/m²).
    #[allow(non_snake_case)]
    MaxCLL: u32,
    /// Max frame-average light level (cd/m²).
    #[allow(non_snake_case)]
    MaxFALL: u32,
}

// ── Color extraction helper (FFmpeg-only) ─────────────────────────────────────

/// Extract [`ColorMetadata`] from an `AVFrame`.
///
/// This is a free function rather than a method so it stays close to the
/// unsafe FFmpeg call site.
#[cfg(feature = "ffmpeg")]
pub(crate) fn color_metadata_from_av_frame(frame: &ffmpeg_sys_next::AVFrame) -> ColorMetadata {
    use ffmpeg_sys_next::*;

    // HDR10 static metadata is in a side-data entry.
    let hdr10 = unsafe {
        let sd = av_frame_get_side_data(
            frame as *const AVFrame,
            AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        );
        if sd.is_null() {
            None
        } else {
            let md = &*((*sd).data as *const AvMasteringDisplayMetadata);
            // Luminance values are stored as AVRational (num/den) scaled to
            // cd/m². Max luminance: den=10000, min luminance: den=10000.
            let max_lum = if md.has_luminance != 0 {
                (md.max_luminance.num as u64 * 10000 / md.max_luminance.den.max(1) as u64) as u32
            } else {
                0
            };
            let min_lum = if md.has_luminance != 0 {
                (md.min_luminance.num as u64 * 10000 / md.min_luminance.den.max(1) as u64) as u32
            } else {
                0
            };

            // Content light level
            let (max_cll, max_fall) = {
                let sd2 = av_frame_get_side_data(
                    frame as *const AVFrame,
                    AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
                );
                if sd2.is_null() {
                    (0u16, 0u16)
                } else {
                    let cl = &*((*sd2).data as *const AvContentLightMetadata);
                    (cl.MaxCLL as u16, cl.MaxFALL as u16)
                }
            };

            if md.has_primaries != 0 {
                let p = &md.display_primaries;
                Some(Hdr10Metadata {
                    display_primaries_rx: rational_to_u16_50k(p[0][0]),
                    display_primaries_ry: rational_to_u16_50k(p[0][1]),
                    display_primaries_gx: rational_to_u16_50k(p[1][0]),
                    display_primaries_gy: rational_to_u16_50k(p[1][1]),
                    display_primaries_bx: rational_to_u16_50k(p[2][0]),
                    display_primaries_by: rational_to_u16_50k(p[2][1]),
                    white_point_x: rational_to_u16_50k(md.white_point[0]),
                    white_point_y: rational_to_u16_50k(md.white_point[1]),
                    max_luminance: max_lum,
                    min_luminance: min_lum,
                    max_content_light_level: max_cll,
                    max_frame_average_light_level: max_fall,
                })
            } else {
                None
            }
        }
    };

    ColorMetadata {
        color_primaries:  frame.color_primaries as i32,
        color_trc:        frame.color_trc as i32,
        colorspace:       frame.colorspace as i32,
        color_range:      frame.color_range as i32,
        chroma_location:  frame.chroma_location as i32,
        hdr10,
    }
}

/// Convert an `AVRational` to a u16 scaled by 50000 (SMPTE ST 2086 convention).
#[cfg(feature = "ffmpeg")]
#[inline]
fn rational_to_u16_50k(r: ffmpeg_sys_next::AVRational) -> u16 {
    if r.den == 0 {
        return 0;
    }
    let scaled = (r.num as i64 * 50_000) / r.den as i64;
    scaled.clamp(0, u16::MAX as i64) as u16
}

// ── CpuFrame tests (§10.1: layout math) ───────────────────────────────────────

#[cfg(test)]
mod cpu_frame_tests {
    use super::*;

    /// Fill a plane buffer with position-dependent bytes so row extraction
    /// can be checked exactly: `buf[i] = (i * 7 + 1) % 256`.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    fn nv12_frame() -> CpuFrame {
        // 8x4 with padded strides (stride 12 > width 8): exercises the
        // stride != width path the uploader must also handle.
        let planes = [patterned(12 * 4), patterned(12 * 2)];
        CpuFrame::new(8, 4, CpuFrame::PIX_FMT_NV12, planes, [12, 12], ColorMetadata::default(), 1234)
            .expect("valid NV12 fixture")
    }

    #[test]
    fn nv12_round_trip_padded_strides() {
        let f = nv12_frame();
        assert_eq!(f.width, 8);
        assert_eq!(f.height, 4);
        assert_eq!(f.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(f.strides, [12, 12]);
        assert_eq!(f.planes[0].len(), 12 * 4);
        assert_eq!(f.planes[1].len(), 12 * 2);
        assert_eq!(f.pts_us, 1234);
        // Stride-independent row extraction: content bytes only, no padding.
        let row0 = f.row(0, 0).expect("luma row 0");
        assert_eq!(row0.len(), 8);
        assert_eq!(row0, &patterned(12 * 4)[0..8]);
        let row3 = f.row(0, 3).expect("luma row 3");
        assert_eq!(row3, &patterned(12 * 4)[36..44]);
        let crow1 = f.row(1, 1).expect("chroma row 1");
        assert_eq!(crow1.len(), 8);
        assert_eq!(crow1, &patterned(12 * 2)[12..20]);
        // Out-of-range access returns None, never panics.
        assert!(f.row(0, 4).is_none());
        assert!(f.row(1, 2).is_none());
        assert!(f.row(2, 0).is_none());
    }

    #[test]
    fn p010_round_trip_padded_strides() {
        // 8x4 P010: row content = width * 2 = 16 bytes, stride 20 (padded).
        let planes = [patterned(20 * 4), patterned(20 * 2)];
        let f = CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_P010,
            planes,
            [20, 20],
            ColorMetadata::default(),
            0,
        )
        .expect("valid P010 fixture");
        assert_eq!(f.planes[0].len(), 20 * 4);
        assert_eq!(f.planes[1].len(), 20 * 2);
        let row = f.row(0, 1).expect("luma row 1");
        assert_eq!(row.len(), 16);
        assert_eq!(row, &patterned(20 * 4)[20..36]);
        let crow = f.row(1, 0).expect("chroma row 0");
        assert_eq!(crow.len(), 16);
        assert!(f.row(1, 2).is_none());
    }

    #[test]
    fn rejects_odd_height() {
        let planes = [patterned(8 * 5), patterned(8 * 2)];
        let err = CpuFrame::new(
            8,
            5,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [8, 8],
            ColorMetadata::default(),
            0,
        )
        .expect_err("odd height must be rejected");
        assert!(err.to_string().contains("odd"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_odd_width() {
        // Odd widths have no well-defined half-width chroma plane.
        let planes = [patterned(7 * 4), patterned(7 * 2)];
        let err = CpuFrame::new(
            7,
            4,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [7, 7],
            ColorMetadata::default(),
            0,
        )
        .expect_err("odd width must be rejected");
        assert!(err.to_string().contains("odd"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_unknown_pix_fmt() {
        // YUV420P (planar, 3 planes) does not fit the 2-plane carrier;
        // NV21 (swapped chroma order) and ARGB are not v1 formats either.
        for pix_fmt in [0, 24, 25, -1] {
            let planes = [Vec::new(), Vec::new()];
            let err = CpuFrame::new(
                8,
                4,
                pix_fmt,
                planes,
                [8, 8],
                ColorMetadata::default(),
                0,
            )
            .expect_err("unknown pix_fmt must be rejected");
            assert!(
                err.to_string().contains("unsupported"),
                "pix_fmt={pix_fmt}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn rejects_bad_stride_and_size() {
        // Stride narrower than the row.
        let planes = [patterned(7 * 4), patterned(7 * 2)];
        assert!(CpuFrame::new(8, 4, CpuFrame::PIX_FMT_NV12, planes, [7, 8], ColorMetadata::default(), 0).is_err());
        // Plane buffer not exactly stride * rows.
        let planes = [patterned(8 * 4 - 1), patterned(8 * 2)];
        assert!(CpuFrame::new(8, 4, CpuFrame::PIX_FMT_NV12, planes, [8, 8], ColorMetadata::default(), 0).is_err());
        // Zero dimensions.
        let planes = [Vec::new(), Vec::new()];
        assert!(CpuFrame::new(0, 4, CpuFrame::PIX_FMT_NV12, planes, [8, 8], ColorMetadata::default(), 0).is_err());
    }

    /// The literal format constants must match the FFmpeg headers (drift guard
    /// for the stub-build literals).
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn pix_fmt_consts_match_ffmpeg() {
        use ffmpeg_sys_next::AVPixelFormat;
        assert_eq!(CpuFrame::PIX_FMT_NV12, AVPixelFormat::AV_PIX_FMT_NV12 as i32);
        // LE is every target this engine supports; the `AV_PIX_FMT_P010`
        // endian-alias macro itself is not bound by ffmpeg-sys-next
        // (function-like macros don't survive bindgen), so assert the LE
        // spelling the engine actually compares against.
        assert_eq!(CpuFrame::PIX_FMT_P010, AVPixelFormat::AV_PIX_FMT_P010LE as i32);
    }
}
