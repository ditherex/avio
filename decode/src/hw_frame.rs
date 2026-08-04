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
