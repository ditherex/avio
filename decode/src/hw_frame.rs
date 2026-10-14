//! Hardware frame handle — the output of the decode pipeline.
//!
//! A [`HwFrame`] wraps an `AVFrame` that lives in GPU memory. Its
//! [`HwSurfaceHandle`] is an opaque platform-specific handle that the
//! interop layer in `engine-interop` imports into the target GPU backend.
//!
//! The frame is reference-counted via `AVFrame`'s internal buffer pool;
//! dropping the [`HwFrame`] releases it back to the decoder's surface pool.

use std::sync::Arc;

// ── FFmpeg attribute extraction ─────────────────────────────────────────────
// `AVFrame` → engine-type extraction (`*_from_av_frame`) lives in `extract.rs`
// (FFmpeg-only). Re-exported here so `decoder.rs` paths are unchanged;
// tests move with the code they cover.
mod extract;

#[cfg(feature = "ffmpeg")]
pub(crate) use extract::{
    color_metadata_from_av_frame, crop_from_av_frame, orientation_from_av_frame,
    sar_from_av_frame,
};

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

    /// Linux VDPAU: `VdpVideoSurface` id + readback through FFmpeg.
    ///
    /// `surface` is extracted from `AVFrame::data[3]` — the one HW payload
    /// slot stated in FFmpeg header text rather than inferred from usage
    /// (`libavutil/pixfmt.h:194`: "Picture.data[3] contains a
    /// `VdpVideoSurface`").
    ///
    /// Readback-first by verdict (docs/04-decisions.md 2026-10-13 VDPAU
    /// entry): bytes leave the surface through the generic
    /// `av_hwframe_transfer_data` download (`HwFrame::vdpau_readback`),
    /// never through a zero-copy mapper — mpv's only VDPAU mapper is the
    /// GL/X11-gated `vdpau-gl` driver (`video/out/opengl/hwdec_vdpau.c:239`)
    /// and there is no Vulkan or dmabuf mapper anywhere in the tree. A
    /// zero-copy VDPAU→GL mapper stays OUT.
    #[cfg(target_os = "linux")]
    Vdpau {
        /// The `VdpVideoSurface` id (`AVFrame.data[3]`). Never zero: a null
        /// slot fails closed at extraction.
        surface: u32,
    },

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

    /// Android MediaCodec: opaque output-buffer pointer (`AVMediaCodecBuffer *`).
    ///
    /// FFmpeg 7.1 frames with `AV_PIX_FMT_MEDIACODEC`
    /// (`libavutil/pixfmt.h:316`) carry the codec output buffer in
    /// `AVFrame.data[3]` — the same slot VideoToolbox uses for its
    /// `CVPixelBufferRef`. mpv reads exactly that slot and releases it with
    /// render set (`video/out/hwdec/hwdec_aimagereader.c:343-346`).
    ///
    /// The buffer only exists because a Surface-backed device decoded it:
    /// `AVMediaCodecDeviceContext { surface, native_window, create_window }`
    /// (`libavutil/hwcontext_mediacodec.h:27-59`) plus the per-codec
    /// `AVMediaCodecContext { surface }` binding
    /// (`libavcodec/mediacodec.h:33-40`, lifecycle `:50-68`, release/render
    /// `:73-101`). This handle carries the frame payload only, never the
    /// device or codec context — same split as the VideoToolbox arm.
    ///
    /// Android-only: the release (`av_mediacodec_release_buffer`) and import
    /// (`AImageReader` → `AHardwareBuffer`) consumers live in the NDK wave
    /// (docs/31 M3–M4). There is deliberately no `AHardwareBuffer` import
    /// here — no mpv oracle exists for it (docs/31 §3a).
    #[cfg(target_os = "android")]
    MediaCodec {
        /// Raw pointer to the `AVMediaCodecBuffer`. Owned by the backing
        /// `AVFrame` (kept alive by the `HwFrame` drop guard); released back
        /// to the codec by the interop row, never freed directly.
        buffer_ptr: *mut std::ffi::c_void,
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

// ── Crop + orientation metadata ──────────────────────────────────────────────
//
// Presentation geometry sourced from the decoded `AVFrame`, independent of
// pixel bytes and colour. mpv oracle: `video/mp_image.c:1112-1115` (crop
// insets propagate verbatim into the display rect) and `:1157-1168`
// (displaymatrix side data maps to rotate/vflip). Both travel on `HwFrame`
// next to `ColorMetadata` so every tier (zero-copy, readback, software)
// reports identical geometry.

/// Crop insets in pixels, sourced from `AVFrame.crop_*`.
///
/// Each edge counts discarded pixels: `left`/`top` shift the visible origin,
/// `right`/`bottom` pull in the far edges. All zero means the full frame is
/// visible. Raw insets are stored verbatim; coherence against a concrete
/// frame size is checked by [`CropRect::rect`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CropRect {
    /// Discarded columns on the left (`AVFrame.crop_left`).
    pub left: u32,
    /// Discarded rows on the top (`AVFrame.crop_top`).
    pub top: u32,
    /// Discarded columns on the right (`AVFrame.crop_right`).
    pub right: u32,
    /// Discarded rows on the bottom (`AVFrame.crop_bottom`).
    pub bottom: u32,
}

impl CropRect {
    /// Visible rectangle as `(x0, y0, x1, y1)` for a `width`×`height` frame.
    ///
    /// mpv shape (`mp_image.c:1112-1115`): `x0 = left`, `y0 = top`,
    /// `x1 = width - right`, `y1 = height - bottom`. Returns `None` when the
    /// insets do not fit (underflow or an empty/negative-area rect) so the
    /// caller keeps the full frame instead of a garbage rect.
    pub fn rect(&self, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let x1 = width.checked_sub(self.right)?;
        let y1 = height.checked_sub(self.bottom)?;
        if self.left >= x1 || self.top >= y1 {
            return None;
        }
        Some((self.left, self.top, x1, y1))
    }
}

/// Display orientation sourced from displaymatrix side data.
///
/// mpv semantics (`mp_image.c:1157-1168`): clockwise degrees to rotate the
/// presented image, plus a vertical flip from a negative matrix determinant.
/// `(0, false)` means present as decoded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameOrientation {
    /// Clockwise rotation in degrees, normalized to `0..360`.
    pub rotation_degrees: i32,
    /// Vertical flip (negative displaymatrix determinant).
    pub flip_vertical: bool,
}

// ── Sample aspect ratio + display-size math ───────────────────────────────────
//
// A 1080x1080 VP9/WebM plays through Tier-2 but looks horizontally stretched:
// the engine presents at container w×h while the file's display aspect
// differs. mpv never does this: every decoded `AVFrame`'s
// `sample_aspect_ratio` flows verbatim into `mp_image_params.p_w/p_h`
// (`video/mp_image.c:1102-1103`) and every display-size decision derives from
// `mp_image_params_get_dsize` (`mp_image.c:779-795`), with window fitting in
// `video/out/aspect.c` (`aspect_calc_panscan` + `mp_get_src_dst_rects`).
// This engine read SAR nowhere (grep: zero `sample_aspect` hits), so any
// SAR≠1:1 file stretched. The structs + pure helpers below close the decode
// side; the D3D11 present tail consumes them (see `present_d3d11_frame_internal`
// in `ffi/src/lib.rs`). Policy, mpv-matching: keep-aspect with no panscan
// zoom (`aspect.c:29-63` with `panscan == 0`): scale to fit, centre, bar the
// remainder (letterbox/pillarbox). The remainder pixel on odd splits goes to
// the bottom/right — documented, not mpv-pinned (mpv centres with float
// align, which lands within one pixel of this integer form).

/// Sample (pixel) aspect ratio as a ratio pair.
///
/// `(0, 0)` (the default) means unspecified — the container reports no SAR
/// (FFmpeg leaves `AVFrame.sample_aspect_ratio` / `AVStream.sample_aspect_ratio`
/// zeroed), and every consumer must fall back to container dims. Any pair
/// with a non-positive component is likewise unspecified: mpv calls negative
/// params invalid (`mp_image_params_valid`, `mp_image.c:854`) and its dsize
/// math no-ops on zeros (`:791-794` require the divisor `>= 1`), so treating
/// them as "present at container size" matches mpv's observable behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SampleAspectRatio {
    /// Horizontal SAR component (`AVRational.num`, mpv `p_w`).
    pub num: i32,
    /// Vertical SAR component (`AVRational.den`, mpv `p_h`).
    pub den: i32,
}

impl SampleAspectRatio {
    /// Canonical constructor: non-positive components collapse to the
    /// unspecified `(0, 0)`; positive pairs reduce by their GCD ("reduced
    /// ratio pair" — `1920:1080` SAR input stores as `16:9`, same DAR).
    pub fn from_raw(num: i32, den: i32) -> Self {
        if num <= 0 || den <= 0 {
            return Self { num: 0, den: 0 };
        }
        let g = gcd(num as i64, den as i64) as i32;
        Self {
            num: num / g,
            den: den / g,
        }
    }

    /// `true` when no usable SAR is present (zero, negative, or default).
    pub fn is_unspecified(&self) -> bool {
        self.num <= 0 || self.den <= 0
    }

    /// Display size derived from the coded size and this SAR.
    ///
    /// Integer mirror of mpv `mp_image_params_get_dsize` (`mp_image.c:779-795`,
    /// minus the crop-rect branch — callers pass the already-visible size,
    /// e.g. after [`CropRect::rect`]): wider-than-tall pixels stretch the
    /// width, taller-than-wide stretch the height, everything else (1:1,
    /// unspecified, invalid) returns the coded size unchanged. Products run
    /// in `i64` (no overflow for legal frame dims) and clamp to
    /// `[1, i32::MAX]` (mpv `MPCLAMP(..., 1, INT_MAX)`).
    pub fn display_size(&self, width: u32, height: u32) -> (u32, u32) {
        let mut dw = width as i64;
        let mut dh = height as i64;
        if self.num > self.den && self.den >= 1 {
            dw = (dw * self.num as i64 / self.den as i64).clamp(1, i32::MAX as i64);
        }
        if self.den > self.num && self.num >= 1 {
            dh = (dh * self.den as i64 / self.num as i64).clamp(1, i32::MAX as i64);
        }
        (dw as u32, dh as u32)
    }
}

/// Greatest common divisor (Euclid, `i64` to hold `i32::MIN.unsigned_abs()`).
/// `gcd(0, 0)` returns 1 so [`SampleAspectRatio::from_raw`] never divides by
/// zero (that input canonicalises to unspecified before dividing anyway).
fn gcd(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    if a == 0 { 1 } else { a }
}

/// Fit a `dw`×`dh` display image into a `bw`×`bh` backbuffer, keep-aspect.
///
/// Returns the centred content rect as `(x0, y0, x1, y1)` — the letterbox /
/// pillarbox policy mpv computes in `aspect_calc_panscan` (`aspect.c:29-63`,
/// `panscan == 0` arm: fit, never crop, never stretch) plus the centring of
/// `src_dst_split_scaling` (`:76-114`, default `align == 0` centres).
/// The limiting axis is picked by cross-multiplication (`dw*bh` vs `dh*bw`,
/// `u64` — no float, no overflow for legal dims): content at least as wide
/// (relatively) as the box takes the full width and bars top/bottom
/// (letterbox); narrower content takes the full height and bars left/right
/// (pillarbox). The fitted edge divides down (floor); the offset halves down
/// (floor), so an odd remainder pixel lands bottom/right.
///
/// Fail-safes (never divide by zero, never return an empty rect): zero
/// content dims → the full backbuffer (nothing to fit — present as-is);
/// zero backbuffer dims clamp to 1 (mpv `aspect.c:140-141`
/// `window = MPMAX(1, window)`); the fitted edges floor at 1 and clamp to
/// the backbuffer.
pub fn fit_content_rect(dw: u32, dh: u32, bw: u32, bh: u32) -> (u32, u32, u32, u32) {
    let (bw, bh) = (bw.max(1), bh.max(1));
    if dw == 0 || dh == 0 {
        return (0, 0, bw, bh);
    }
    let (cw, ch) = if (dw as u64) * (bh as u64) >= (dh as u64) * (bw as u64) {
        // Content at least as wide (relatively) as the box: full width, bar
        // top/bottom (letterbox).
        let h = ((dh as u64) * (bw as u64) / (dw as u64)).clamp(1, bh as u64) as u32;
        (bw, h)
    } else {
        // Content relatively narrower: full height, bar left/right (pillarbox).
        let w = ((dw as u64) * (bh as u64) / (dh as u64)).clamp(1, bw as u64) as u32;
        (w, bh)
    };
    let x0 = (bw - cw) / 2;
    let y0 = (bh - ch) / 2;
    (x0, y0, x0 + cw, y0 + ch)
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
    /// Visible crop insets sourced from `AVFrame.crop_*` (all zero means the
    /// full frame is visible). Tier-independent, like colour metadata.
    pub crop: CropRect,
    /// Display orientation sourced from displaymatrix side data (`(0, false)`
    /// means present as decoded). Tier-independent, like colour metadata.
    pub orientation: FrameOrientation,
    /// Sample aspect ratio for this frame (canonicalised + reduced).
    /// `(0, 0)` means unspecified: present at container dims.
    /// Tier-independent, like colour metadata — the Tier-2
    /// upload arms read it off the `HwFrame` (not the `CpuFrame`, which
    /// carries pixels only) when sizing the output.
    ///
    /// Precedence mirrors mpv `f_decoder_wrapper.c:640-677` and is resolved
    /// in `extract_frame`: the decoder's per-frame SAR wins when reported;
    /// otherwise the container (stream) SAR applies.
    pub sar: SampleAspectRatio,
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
            crop: CropRect::default(),
            orientation: FrameOrientation::default(),
            sar: SampleAspectRatio::default(),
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
    /// Numeric value of `AV_PIX_FMT_YUV420P` (0 — the first real format in
    /// `pixfmt.h`).
    ///
    /// Accepted INPUT for the Tier-2 YUV420P→NV12 repack only
    /// ([`copy_yuv420p_planes_as_nv12`]); never stored in the carrier — the
    /// repacked frame is always NV12, so [`CpuFrame::new`] keeps its
    /// NV12/P010 gate. Same literal-vs-binding rationale as
    /// [`PIX_FMT_NV12`][Self::PIX_FMT_NV12].
    pub const PIX_FMT_YUV420P: i32 = 0;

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

// ── YUV420P → NV12 repack (Tier-2 MPEG-4 arm) ─────────────────────────────────
//
// MPEG-4 (and other legacy codecs) software-decode to planar YUV420P, which
// does not fit the 2-plane `CpuFrame` carrier. The repack below converts
// those bytes to NV12 so the Tier-2 upload tails (`D3dFrame::upload_cpu_frame`
// on Windows, `render_software_upload` on Vulkan) stay single-format.
//
// Kernel provenance: the scalar inverse of the ported `split_semiplanar`
// kernel in `decode/tests/mpv_repack.rs` (`nv12_splits_uv_in_order`, mpv
// `repack.c:148-149`) — Y verbatim, U/V interleaved per pair — closed by its
// round-trip property (`semiplanar_split_round_trips`: split then
// re-interleave is the identity). Scalar loop matching the ported code, no
// SIMD, no new deps.

/// Repack planar YUV420P rows into compact NV12 planes.
///
/// `y`/`u`/`v` are the source plane bytes with their source strides
/// (`y_stride >= width`, `u_stride`/`v_stride >= width/2`); `width` and
/// `height` must both be even and nonzero (checked by the caller,
/// [`copy_yuv420p_planes_as_nv12`]). Returns compact `[luma, chroma]` planes
/// with strides `[width, width]`: luma rows copy verbatim (padding excluded),
/// chroma rows interleave one U byte then one V byte per pair.
pub fn repack_yuv420p_to_nv12(
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    u_stride: usize,
    v: &[u8],
    v_stride: usize,
    width: usize,
    height: usize,
) -> [Vec<u8>; 2] {
    let mut luma = vec![0u8; width * height];
    for (row, dst_row) in luma.chunks_exact_mut(width).enumerate() {
        let src = &y[row * y_stride..row * y_stride + width];
        dst_row.copy_from_slice(src);
    }
    let half_w = width / 2;
    let half_h = height / 2;
    let mut chroma = vec![0u8; width * half_h];
    for row in 0..half_h {
        let us = &u[row * u_stride..row * u_stride + half_w];
        let vs = &v[row * v_stride..row * v_stride + half_w];
        let dst = &mut chroma[row * width..row * width + width];
        for (x, pair) in dst.chunks_exact_mut(2).enumerate() {
            pair[0] = us[x];
            pair[1] = vs[x];
        }
    }
    [luma, chroma]
}

/// Copy planar YUV420P out of a live `AVFrame`, repacked as NV12 (FFmpeg-only).
///
/// Reads `data[0..3]` + `linesize[0..3]` + dimensions and returns owned
/// compact NV12 planes (`strides == [width, width]`) via
/// [`repack_yuv420p_to_nv12`]. The caller must guarantee the frame outlives
/// the call (for [`HwFrame::cpu_frame_from_software`] this is the
/// `_drop_guard` lifetime); the returned `Vec`s are independent copies.
///
/// Validation mirrors [`copy_cpu_planes`]: a non-YUV420P format is
/// `SurfaceExtract("unsupported ...")` with the same message shape as the
/// NV12/P010 gate, and odd/zero dimensions are rejected exactly like
/// [`CpuFrame::new`] rejects them (so the repack output always passes the
/// carrier constructor).
#[cfg(feature = "ffmpeg")]
pub(crate) fn copy_yuv420p_planes_as_nv12(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<([Vec<u8>; 2], [usize; 2]), crate::DecodeError> {
    let width = frame.width as u32;
    let height = frame.height as u32;
    if frame.format != CpuFrame::PIX_FMT_YUV420P {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "unsupported pixel format {} for CpuFrame (v1: NV12/P010 only)",
            frame.format,
        )));
    }
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "invalid CpuFrame dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    let w = width as usize;
    let h = height as usize;
    let y_stride = frame.linesize[0];
    let u_stride = frame.linesize[1];
    let v_stride = frame.linesize[2];
    if y_stride <= 0 || (y_stride as usize) < w {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "AVFrame luma linesize {y_stride} smaller than row width {w}"
        )));
    }
    if u_stride <= 0 || (u_stride as usize) < w / 2 {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "AVFrame U linesize {u_stride} smaller than row width {}",
            w / 2,
        )));
    }
    if v_stride <= 0 || (v_stride as usize) < w / 2 {
        return Err(crate::DecodeError::SurfaceExtract(format!(
            "AVFrame V linesize {v_stride} smaller than row width {}",
            w / 2,
        )));
    }
    // SAFETY: `data[0..3]` point at `linesize * rows` readable bytes for a
    // valid decoded software AVFrame, and the caller guarantees the frame
    // outlives this copy (same contract as `copy_cpu_planes`).
    unsafe {
        for (name, ptr) in [
            ("Y", frame.data[0]),
            ("U", frame.data[1]),
            ("V", frame.data[2]),
        ] {
            if ptr.is_null() {
                return Err(crate::DecodeError::SurfaceExtract(format!(
                    "AVFrame {name} plane data pointer is null"
                )));
            }
        }
        let y =
            std::slice::from_raw_parts(frame.data[0] as *const u8, y_stride as usize * h);
        let u = std::slice::from_raw_parts(
            frame.data[1] as *const u8,
            u_stride as usize * h / 2,
        );
        let v = std::slice::from_raw_parts(
            frame.data[2] as *const u8,
            v_stride as usize * h / 2,
        );
        let planes = repack_yuv420p_to_nv12(
            y,
            y_stride as usize,
            u,
            u_stride as usize,
            v,
            v_stride as usize,
            w,
            h,
        );
        Ok((planes, [w, w]))
    }
}

// ── Crop + orientation tests (headless) ───────────────────────────────────────

#[cfg(test)]
mod crop_rect_tests {
    use super::*;

    #[test]
    fn zero_crop_is_full_frame() {
        let c = CropRect::default();
        assert_eq!(c.rect(1920, 1088), Some((0, 0, 1920, 1088)));
    }

    #[test]
    fn h264_coded_1088_to_visible_1080() {
        // H.264 pads height to a 16-row multiple: 1080 lines visible plus
        // 8 cropped rows at the bottom (mpv `mp_image.c:1112-1115` shape).
        let c = CropRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 8,
        };
        assert_eq!(c.rect(1920, 1088), Some((0, 0, 1920, 1080)));
    }

    #[test]
    fn all_edges_shrink_rect() {
        let c = CropRect {
            left: 2,
            top: 4,
            right: 6,
            bottom: 8,
        };
        assert_eq!(c.rect(100, 80), Some((2, 4, 94, 72)));
    }

    #[test]
    fn incoherent_insets_yield_none() {
        // Right inset eats the whole width.
        let c = CropRect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 0,
        };
        assert_eq!(c.rect(100, 80), None);
        // Left meets the pulled-in right edge (empty rect).
        let c = CropRect {
            left: 94,
            top: 0,
            right: 6,
            bottom: 0,
        };
        assert_eq!(c.rect(100, 80), None);
        // Insets exceed the frame (underflow).
        let c = CropRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 81,
        };
        assert_eq!(c.rect(100, 80), None);
    }

    #[test]
    fn orientation_default_is_identity() {
        let o = FrameOrientation::default();
        assert_eq!(o.rotation_degrees, 0);
        assert!(!o.flip_vertical);
    }
}

// ── SAR + DAR math tests (headless, stub suite) ──────────────────────────────

#[cfg(test)]
mod sar_tests {
    use super::*;

    #[test]
    fn from_raw_reduces_positive_pairs() {
        // "Reduced ratio pair": 1920:1080 input stores as 16:9 (same DAR).
        assert_eq!(
            SampleAspectRatio::from_raw(1920, 1080),
            SampleAspectRatio { num: 16, den: 9 }
        );
        assert_eq!(
            SampleAspectRatio::from_raw(64, 48),
            SampleAspectRatio { num: 4, den: 3 }
        );
        assert_eq!(
            SampleAspectRatio::from_raw(1, 1),
            SampleAspectRatio { num: 1, den: 1 }
        );
    }

    #[test]
    fn from_raw_canonicalises_invalid_to_unspecified() {
        // Zero / negative components are unspecified (mpv-invalid → fail-safe
        // container dims), never stored verbatim.
        for (num, den) in [(0, 0), (0, 1), (1, 0), (-1, 1), (1, -1), (-4, -3)] {
            let sar = SampleAspectRatio::from_raw(num, den);
            assert_eq!(sar, SampleAspectRatio { num: 0, den: 0 }, "{num}:{den}");
            assert!(sar.is_unspecified());
        }
        assert!(SampleAspectRatio::default().is_unspecified());
        assert!(!SampleAspectRatio::from_raw(1, 1).is_unspecified());
    }

    #[test]
    fn display_size_matches_mpv_get_dsize() {
        // mpv `mp_image.c:791-794`: only the strictly-larger axis scales, and
        // only when the divisor is >= 1.
        let sq = SampleAspectRatio::from_raw(1, 1);
        assert_eq!(sq.display_size(1080, 1080), (1080, 1080));
        assert_eq!(sq.display_size(1920, 1080), (1920, 1080));
        // Wider pixels stretch the width (16:9 SAR on square storage → 16:9 DAR).
        let wide = SampleAspectRatio::from_raw(16, 9);
        assert_eq!(wide.display_size(1080, 1080), (1920, 1080));
        // Taller pixels stretch the height.
        let tall = SampleAspectRatio::from_raw(9, 16);
        assert_eq!(tall.display_size(1080, 1080), (1080, 1920));
        // Unspecified / invalid → container dims fail-safe.
        let unspec = SampleAspectRatio::default();
        assert_eq!(unspec.display_size(1080, 1080), (1080, 1080));
        assert_eq!(unspec.display_size(640, 480), (640, 480));
    }

    #[test]
    fn fit_rect_square_content_in_square_box_is_full_frame() {
        // 1:1 behaviour golden vector: no bars, no shift — the present path
        // must behave byte-identically to before for 1:1 content.
        assert_eq!(fit_content_rect(1080, 1080, 1080, 1080), (0, 0, 1080, 1080));
        assert_eq!(fit_content_rect(1920, 1080, 1920, 1080), (0, 0, 1920, 1080));
    }

    #[test]
    fn fit_rect_16x9_display_in_square_box_pillarbars() {
        // The box case: 1080x1080 storage at 16:9 SAR displays as 1920x1080;
        // in a 1080x1080 backbuffer the width fits and the height bars.
        // h = 1080*1080/1920 = 607 (floor); y0 = (1080-607)/2 = 236 (floor);
        // the odd remainder pixel lands on the bottom (843 → 1080 = 237).
        assert_eq!(
            fit_content_rect(1920, 1080, 1080, 1080),
            (0, 236, 1080, 843)
        );
    }

    #[test]
    fn fit_rect_4x3_content_in_16x9_box_pillarbars() {
        // 640x480 in 1920x1080: w = 640*1080/480 = 1440; x0 = (1920-1440)/2.
        assert_eq!(fit_content_rect(640, 480, 1920, 1080), (240, 0, 1680, 1080));
    }

    #[test]
    fn fit_rect_16x9_content_in_4x3_box_letterbars() {
        // 1920x1080 in 640x480: h = 1080*640/1920 = 360; y0 = (480-360)/2.
        assert_eq!(fit_content_rect(1920, 1080, 640, 480), (0, 60, 640, 420));
    }

    #[test]
    fn fit_rect_degenerate_inputs_fail_safe() {
        // Zero content dims → full backbuffer (never divide by zero).
        assert_eq!(fit_content_rect(0, 1080, 1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(fit_content_rect(1920, 0, 1920, 1080), (0, 0, 1920, 1080));
        // Zero backbuffer clamps to 1x1 (mpv MPMAX(1, window) parity).
        assert_eq!(fit_content_rect(1920, 1080, 0, 0), (0, 0, 1, 1));
    }

    #[test]
    fn sar_chain_end_to_end_vectors() {
        // Full chain a present site runs: SAR → display size → fit rect.
        // 1:1 chain is the identity (unchanged golden vector).
        let one = SampleAspectRatio::from_raw(1, 1);
        let (dw, dh) = one.display_size(1280, 720);
        assert_eq!((dw, dh), (1280, 720));
        assert_eq!(fit_content_rect(dw, dh, 1280, 720), (0, 0, 1280, 720));
        // Anamorphic chain: 720x480 storage, 32:27 SAR (NTSC 16:9 DAR).
        let ntsc = SampleAspectRatio::from_raw(32, 27);
        let (dw, dh) = ntsc.display_size(720, 480);
        assert_eq!((dw, dh), (853, 480)); // 720*32/27 = 853 (floor)
        // Into a 720x480 backbuffer: h = 480*720/853 = 405 (floor),
        // y0 = (480-405)/2 = 37 (floor), bottom bar takes the remainder.
        assert_eq!(fit_content_rect(dw, dh, 720, 480), (0, 37, 720, 442));
    }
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
        CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [12, 12],
            ColorMetadata::default(),
            1234,
        )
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
            let err = CpuFrame::new(8, 4, pix_fmt, planes, [8, 8], ColorMetadata::default(), 0)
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
        assert!(CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [7, 8],
            ColorMetadata::default(),
            0
        )
        .is_err());
        // Plane buffer not exactly stride * rows.
        let planes = [patterned(8 * 4 - 1), patterned(8 * 2)];
        assert!(CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [8, 8],
            ColorMetadata::default(),
            0
        )
        .is_err());
        // Zero dimensions.
        let planes = [Vec::new(), Vec::new()];
        assert!(CpuFrame::new(
            0,
            4,
            CpuFrame::PIX_FMT_NV12,
            planes,
            [8, 8],
            ColorMetadata::default(),
            0
        )
        .is_err());
    }

    /// The literal format constants must match the FFmpeg headers (drift guard
    /// for the stub-build literals).
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn pix_fmt_consts_match_ffmpeg() {
        use ffmpeg_sys_next::AVPixelFormat;
        assert_eq!(
            CpuFrame::PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_NV12 as i32
        );
        // LE is every target this engine supports; the `AV_PIX_FMT_P010`
        // endian-alias macro itself is not bound by ffmpeg-sys-next
        // (function-like macros don't survive bindgen), so assert the LE
        // spelling the engine actually compares against.
        assert_eq!(
            CpuFrame::PIX_FMT_P010,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32
        );
        assert_eq!(
            CpuFrame::PIX_FMT_YUV420P,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32
        );
    }
}

// ── YUV420P → NV12 repack tests (Tier-2 MPEG-4 arm) ───────────────────────────
//
// Pure-Rust vectors over [`repack_yuv420p_to_nv12`]: no FFmpeg, no GPU, so
// these run in the stub suite (`cargo test --workspace --no-default-features`).
// Expected bytes are hand-computed below; the chroma-order vectors reuse the
// BT.601 full-range primaries so a U/V swap fails loudly, not silently.

#[cfg(test)]
mod yuv420p_repack_tests {
    use super::*;

    /// BT.601 full-range luma/chroma for the sRGB primaries (hand-computed):
    /// Y = 0.299R + 0.587G + 0.114B, U = -0.16874R - 0.33126G + 0.5B + 128,
    /// V = 0.5R - 0.41869G - 0.08131B + 128, rounded and clamped to 8 bits.
    /// Pure red (255,0,0) → (76, 85, 255); pure blue (0,0,255) → (29, 255, 107).
    /// The kernel only shuffles bytes — these patterns pin the routing: a
    /// U/V swap would emit [255, 85] for red instead of [85, 255].
    const RED_YUV: (u8, u8, u8) = (76, 85, 255);
    const BLUE_YUV: (u8, u8, u8) = (29, 255, 107);

    #[test]
    fn neutral_gray_repacks_verbatim() {
        // 4x2 mid-gray: every sample 0x80, tight strides.
        let y = vec![0x80u8; 4 * 2];
        let u = vec![0x80u8; 2];
        let v = vec![0x80u8; 2];
        let [luma, chroma] = repack_yuv420p_to_nv12(&y, 4, &u, 2, &v, 2, 4, 2);
        assert_eq!(luma, vec![0x80u8; 8]);
        assert_eq!(chroma, vec![0x80u8; 4]);
    }

    #[test]
    fn pure_red_routes_chroma_in_order() {
        // 2x2 pure red: Y=76 everywhere, one U/V pair (85, 255).
        let (ry, ru, rv) = RED_YUV;
        let [luma, chroma] =
            repack_yuv420p_to_nv12(&vec![ry; 4], 2, &[ru], 1, &[rv], 1, 2, 2);
        assert_eq!(luma, vec![ry; 4]);
        // Interleaved U,V — NOT swapped (cf. `nv21_splits_uv_swapped`).
        assert_eq!(chroma, vec![ru, rv]);
    }

    #[test]
    fn pure_blue_routes_chroma_in_order() {
        // 2x2 pure blue: Y=29 everywhere, one U/V pair (255, 107).
        let (by, bu, bv) = BLUE_YUV;
        let [luma, chroma] =
            repack_yuv420p_to_nv12(&vec![by; 4], 2, &[bu], 1, &[bv], 1, 2, 2);
        assert_eq!(luma, vec![by; 4]);
        assert_eq!(chroma, vec![bu, bv]);
    }

    #[test]
    fn multi_pair_rows_keep_positional_pairing() {
        // 4x2 with distinct pairs per position: U=[10, 20], V=[30, 40] must
        // interleave positionally to [10, 30, 20, 40], never [10, 20, 30, 40].
        let y: Vec<u8> = (1u8..=8).collect();
        let [luma, chroma] =
            repack_yuv420p_to_nv12(&y, 4, &[10, 20], 2, &[30, 40], 2, 4, 2);
        assert_eq!(luma, y);
        assert_eq!(chroma, vec![10, 30, 20, 40]);
    }

    #[test]
    fn stride_padded_input_compacts_to_width() {
        // 4x2 with padded source strides (y_stride 8 > 4, uv_stride 4 > 2):
        // padding bytes (0xAA) must not leak into the compact output.
        let mut y = vec![0xAAu8; 8 * 2];
        y[0..4].copy_from_slice(&[1, 2, 3, 4]);
        y[8..12].copy_from_slice(&[5, 6, 7, 8]);
        let mut u = vec![0xAAu8; 4];
        let mut v = vec![0xAAu8; 4];
        u[0..2].copy_from_slice(&[11, 12]);
        v[0..2].copy_from_slice(&[13, 14]);
        let [luma, chroma] = repack_yuv420p_to_nv12(&y, 8, &u, 4, &v, 4, 4, 2);
        assert_eq!(luma, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(chroma, vec![11, 13, 12, 14]);
    }
}

