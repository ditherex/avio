//! Render pipeline: drives libplacebo (v1) for colour management, scaling,
//! and HDR tone-mapping.
//!
//! # Lifecycle
//!
//! ```text
//! RenderPipeline::create(&device)          // once at startup
//!   └── input  = wrap_input_frame(frame)   // per-frame
//!   └── output = create_output_tex(w, h)   // per-frame (or reuse)
//!   └── render(input, output, params)
//!   └── hold_output_for_blit()             // → VkImage for the presenter
//!   └── release_output()                   // after blit
//! ```
//!
//! # Thread safety
//!
//! `RenderPipeline` is `!Send` + `!Sync` because `pl_context` and its
//! children are documented as single-threaded in libplacebo. The
//! orchestrator must drive the pipeline from one thread.

use crate::{RenderError, RenderParams};
use engine_decode::hw_frame::ColorMetadata;

#[cfg(has_libplacebo)]
use crate::ffi;
#[cfg(has_libplacebo)]
use std::ffi::c_void;

// ── Tier-1/Tier-2 CPU frame carrier + software-upload plan ───────────────────
// Design: `docs/14-tier1-fallback-design.md` §5 (carrier) + §6 (upload path).

/// Tier-1/Tier-2 CPU frame carrier: owned, self-describing CPU bytes.
///
/// Field-for-field mirror of the §5 spec. The canonical home of this type is
/// `engine_decode::hw_frame::CpuFrame` (step 1, decode crate); until that
/// lands, this identical mirror lets the upload entry point compile and lets
/// the headless upload-path tests (§10.2) run. When step 1 lands, delete this
/// struct and `use engine_decode::hw_frame::CpuFrame` instead — the field
/// names and types below match the spec exactly, so call sites carry over.
#[derive(Debug)]
pub struct CpuFrame {
    /// Frame width in pixels (must be non-zero and even: 4:2:0 chroma is
    /// half-width).
    pub width: u32,
    /// Frame height in pixels (must be non-zero and even: 4:2:0 chroma is
    /// half-height; odd heights are `UnsupportedFormat` per §5).
    pub height: u32,
    /// `AV_PIX_FMT_*` value (v1: NV12 and P010 only).
    pub pix_fmt: i32,
    /// Owned plane bytes: `[luma, chroma]` for NV12/P010.
    pub planes: [Vec<u8>; 2],
    /// Row stride in bytes per plane (may exceed `width * bytes_per_pixel`).
    pub strides: [usize; 2],
    /// Colour/HDR metadata — cloned through from the source `HwFrame`.
    pub color_metadata: ColorMetadata,
    /// Presentation timestamp in microseconds.
    pub pts_us: i64,
}

/// `AV_PIX_FMT_NV12` (`libavutil/pixfmt.h`): 8-bit 4:2:0, Y + interleaved UV.
pub const AV_PIX_FMT_NV12: i32 = 23;
/// Native-endian `AV_PIX_FMT_P010`: 10-bit-in-16 4:2:0, Y + interleaved UV
/// (P010LE = 163 on little-endian, P010BE = 164 on big-endian).
#[cfg(target_endian = "little")]
pub const AV_PIX_FMT_P010: i32 = 163;
/// Native-endian `AV_PIX_FMT_P010`: 10-bit-in-16 4:2:0, Y + interleaved UV
/// (P010LE = 163 on little-endian, P010BE = 164 on big-endian).
#[cfg(target_endian = "big")]
pub const AV_PIX_FMT_P010: i32 = 164;

/// `VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` — the NV12 2-plane YUV format.
///
/// Must equal `ash::vk::Format::G8_B8R8_2PLANE_420_UNORM.as_raw()` (see the
/// const assertion below): Tier 0 wraps DMA-BUF imports with this same value
/// (`interop/src/linux_vaapi_vulkan.rs`), so Tier 1 uploads sample identically.
pub const VK_FORMAT_NV12_2PLANE_420: u32 = 1000156003;
/// `VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` — the P010 2-plane
/// YUV format (same Tier-0-sharing rationale as [`VK_FORMAT_NV12_2PLANE_420`]).
pub const VK_FORMAT_P010_2PLANE_420: u32 = 1000156013;

// The `libplacebo` feature enables `ash`, so the raw Vulkan format values
// above can be pinned against the real enum. If this fails, the constants
// drifted from the Tier-0 wrap path and uploads would misdescribe texels.
#[cfg(has_libplacebo)]
const _: () = {
    assert!(
        VK_FORMAT_NV12_2PLANE_420
            == ash::vk::Format::G8_B8R8_2PLANE_420_UNORM.as_raw() as u32
    );
    assert!(
        VK_FORMAT_P010_2PLANE_420
            == ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
                .as_raw() as u32
    );
};

/// Validated software-upload plan: everything [`RenderPipeline::render_software_upload`]
/// needs besides the raw plane bytes.
///
/// A pure function of the [`CpuFrame`]; constructible and testable without a
/// Vulkan device or libplacebo (§10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SoftwareUploadPlan {
    /// Vulkan 2-plane YUV format value to hand the shim.
    pub vk_format: u32,
    /// Bytes per sample component (1 for NV12, 2 for P010).
    pub bytes_per_sample: usize,
    /// Validated row pitches in bytes, per plane.
    pub row_pitches: [usize; 2],
    /// Minimum valid buffer lengths in bytes, per plane
    /// (`stride * plane_height`; plane 1 is half-height).
    pub plane_lengths: [usize; 2],
}

/// Validate a [`CpuFrame`] for software upload and compute the shim arguments.
///
/// Checks (§10.2):
/// * `pix_fmt` is NV12 or P010, else [`RenderError::UnsupportedFormat`];
/// * dimensions are non-zero and even (4:2:0 chroma is half width *and*
///   height), else `UnsupportedFormat`;
/// * each stride covers at least `width * bytes_per_sample`, and each plane
///   buffer holds at least `stride * plane_height` bytes, else
///   `UnsupportedFormat`.
///
/// The uploader never assumes `stride == width * bytes_per_pixel`.
pub(crate) fn software_upload_plan(
    frame: &CpuFrame,
) -> Result<SoftwareUploadPlan, RenderError> {
    let bytes_per_sample = match frame.pix_fmt {
        AV_PIX_FMT_NV12 => 1usize,
        AV_PIX_FMT_P010 => 2usize,
        other => {
            return Err(RenderError::UnsupportedFormat(format!(
                "software upload: unsupported pix_fmt {other} (only NV12/P010)"
            )));
        }
    };
    let vk_format = if frame.pix_fmt == AV_PIX_FMT_NV12 {
        VK_FORMAT_NV12_2PLANE_420
    } else {
        VK_FORMAT_P010_2PLANE_420
    };

    if frame.width == 0 || frame.height == 0 {
        return Err(RenderError::UnsupportedFormat(format!(
            "software upload: zero dimensions {}x{}",
            frame.width, frame.height
        )));
    }
    // §5 gates odd heights; odd widths are rejected on the same grounds —
    // the UV plane would need a fractional chroma pixel.
    if frame.width % 2 != 0 || frame.height % 2 != 0 {
        return Err(RenderError::UnsupportedFormat(format!(
            "software upload: odd dimensions {}x{} (4:2:0 needs even)",
            frame.width, frame.height
        )));
    }

    let w = frame.width as usize;
    let h = frame.height as usize;
    let min_row_bytes = w * bytes_per_sample;
    let plane_heights = [h, h / 2];
    let mut row_pitches = [0usize; 2];
    let mut plane_lengths = [0usize; 2];
    for p in 0..2 {
        if frame.strides[p] < min_row_bytes {
            return Err(RenderError::UnsupportedFormat(format!(
                "software upload: plane {p} stride {} < row width {min_row_bytes}",
                frame.strides[p]
            )));
        }
        let need = frame.strides[p] * plane_heights[p];
        if frame.planes[p].len() < need {
            return Err(RenderError::UnsupportedFormat(format!(
                "software upload: plane {p} buffer {} < {} needed (stride {} x height {})",
                frame.planes[p].len(),
                need,
                frame.strides[p],
                plane_heights[p]
            )));
        }
        row_pitches[p] = frame.strides[p];
        plane_lengths[p] = need;
    }

    Ok(SoftwareUploadPlan {
        vk_format,
        bytes_per_sample,
        row_pitches,
        plane_lengths,
    })
}

/// The `(ptr, row_pitch)` pairs handed to the shim, in plane order.
///
/// Pure borrow of `frame`: pointer `i` is `planes[i]`'s base, pitch `i` is
/// `strides[i]`. Tested headlessly (§10.2), including stride-independent row
/// extraction from padded buffers.
pub(crate) fn software_upload_ptrs(frame: &CpuFrame) -> [(*const u8, usize); 2] {
    [
        (frame.planes[0].as_ptr(), frame.strides[0]),
        (frame.planes[1].as_ptr(), frame.strides[1]),
    ]
}

/// A libplacebo render pipeline tied to a Vulkan device.
///
/// Wraps `pl_context`, `pl_vulkan` (import), and `pl_renderer` lifetime
/// management.
pub struct RenderPipeline {
    #[cfg(has_libplacebo)]
    inner: PlaceboInner,

    #[cfg(not(has_libplacebo))]
    _private: (),
}

/// A per-frame output texture produced by `RenderPipeline::render`.
///
/// Must be held alive until the presenter has finished blitting; drop it
/// afterwards to return the underlying pl_tex to libplacebo's pool.
pub struct RenderOutput {
    /// Raw VkImage handle (u64 non-dispatchable handle).
    pub vk_image: u64,
    /// Width of the rendered frame in pixels.
    pub width: u32,
    /// Height of the rendered frame in pixels.
    pub height: u32,

    #[cfg(has_libplacebo)]
    drop_state: RenderOutputDrop,
}

#[cfg(has_libplacebo)]
struct RenderOutputDrop {
    /// Pointer to the pl_vulkan wrapper — needed for tex destruction.
    vk_ptr: *mut ffi::EnginePlVk,
    /// The output pl_tex. Held (in TRANSFER_SRC layout) while this struct
    /// is alive; released back to libplacebo on drop.
    output_tex: *mut ffi::EnginePlTex,
}

#[cfg(has_libplacebo)]
impl Drop for RenderOutputDrop {
    fn drop(&mut self) {
        // Release the output texture back to libplacebo (TRANSFER_SRC_OPTIMAL).
        unsafe {
            ffi::engine_pl_tex_release(
                self.vk_ptr,
                self.output_tex,
                /* VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL */ 6,
                /* VK_ACCESS_TRANSFER_READ_BIT         */ 0x0000_0800,
                /* sem_in: none                        */ 0,
            );
            let mut tex_ptr = self.output_tex;
            ffi::engine_pl_tex_destroy(self.vk_ptr, &mut tex_ptr);
        }
    }
}

// RenderOutput must not be Send/Sync because pl_context is single-threaded.
#[cfg(has_libplacebo)]
unsafe impl Send for RenderOutput {}

#[cfg(has_libplacebo)]
struct PlaceboInner {
    ctx_ptr: *mut ffi::EnginePlCtx,
    vk_ptr:  *mut ffi::EnginePlVk,
    rr_ptr:  *mut ffi::EnginePlRenderer,
}

#[cfg(has_libplacebo)]
impl Drop for PlaceboInner {
    fn drop(&mut self) {
        unsafe {
            ffi::engine_pl_renderer_destroy(&mut self.rr_ptr);
            ffi::engine_pl_vulkan_destroy(&mut self.vk_ptr);
            ffi::engine_pl_ctx_destroy(&mut self.ctx_ptr);
        }
    }
}

impl RenderPipeline {
    /// Create a new pipeline on top of an existing Vulkan device.
    ///
    /// The libplacebo context, vulkan import, and renderer are all
    /// initialised here; subsequent `render()` calls are fast.
    ///
    /// Requires the `libplacebo` Cargo feature to be enabled; without it
    /// this always returns [`RenderError::NotBuilt`].
    pub fn create(
        device: &engine_gpu_vulkan::VulkanDevice,
    ) -> Result<Self, RenderError> {
        #[cfg(not(feature = "libplacebo"))]
        {
            let _ = device;
            return Err(RenderError::NotBuilt);
        }

        #[cfg(feature = "libplacebo")]
        {
            Self::create_placebo(device)
        }
    }

    #[cfg(feature = "libplacebo")]
    fn create_placebo(
        device: &engine_gpu_vulkan::VulkanDevice,
    ) -> Result<Self, RenderError> {
        use ash::vk::Handle;

        // ── 1. libplacebo context ─────────────────────────────────────────
        let ctx_ptr = unsafe { ffi::engine_pl_ctx_create() };
        if ctx_ptr.is_null() {
            return Err(RenderError::Placebo(
                "engine_pl_ctx_create returned NULL".into(),
            ));
        }

        // ── 2. Import the Vulkan device into libplacebo ───────────────────
        //
        // Phase 1: import with graphics queue only (single-queue import).
        // This guarantees `pl_vulkan->num_queues == 1`, which means wrapped
        // DMA-BUF images do NOT need VK_SHARING_MODE_CONCURRENT.
        let gfx_family = device.graphics_queue_family();

        let vk_ptr = unsafe {
            ffi::engine_pl_vulkan_import(
                ctx_ptr,
                /* vk_instance    */ device.vk_instance().as_raw(),
                /* vk_phys_device */ device.physical_device().as_raw(),
                /* vk_device      */ device.raw().handle().as_raw(),
                /* gfx_family     */ gfx_family,
                /* gfx_count      */ 1,
                /* compute_family */ gfx_family, /* same queue for Phase 1 */
                /* compute_count  */ 0,
                /* xfer_family    */ gfx_family,
                /* xfer_count     */ 0,
            )
        };

        if vk_ptr.is_null() {
            unsafe { ffi::engine_pl_ctx_destroy(&mut (ctx_ptr as *mut _)) };
            return Err(RenderError::Placebo(
                "engine_pl_vulkan_import returned NULL".into(),
            ));
        }

        // ── 3. Renderer ───────────────────────────────────────────────────
        let rr_ptr = unsafe { ffi::engine_pl_renderer_create(ctx_ptr, vk_ptr) };
        if rr_ptr.is_null() {
            let mut vk = vk_ptr;
            let mut ctx = ctx_ptr;
            unsafe {
                ffi::engine_pl_vulkan_destroy(&mut vk);
                ffi::engine_pl_ctx_destroy(&mut ctx);
            }
            return Err(RenderError::Placebo(
                "engine_pl_renderer_create returned NULL".into(),
            ));
        }

        tracing::info!("libplacebo render pipeline created");

        Ok(Self {
            inner: PlaceboInner { ctx_ptr, vk_ptr, rr_ptr },
        })
    }

    /// Render a decoded Vulkan frame through the libplacebo pipeline.
    ///
    /// * `input`   — the VkImage produced by `engine-interop` (DMA-BUF import).
    ///   Its layout at entry should be `UNDEFINED` (fresh DMA-BUF import).
    /// * `params`  — per-frame colour/scaling parameters.
    ///
    /// Returns a [`RenderOutput`] that holds the processed RGBA VkImage in
    /// `TRANSFER_SRC_OPTIMAL` layout, ready for the presenter to blit.
    ///
    /// Dropping `RenderOutput` releases the underlying pl_tex back to
    /// libplacebo.
    pub fn render(
        &self,
        input: &engine_gpu_vulkan::VulkanFrame,
        params: &RenderParams,
    ) -> Result<RenderOutput, RenderError> {
        #[cfg(not(has_libplacebo))]
        {
            let _ = (input, params);
            return Err(RenderError::NotBuilt);
        }

        #[cfg(has_libplacebo)]
        {
            self.render_placebo(input, params)
        }
    }

    #[cfg(has_libplacebo)]
    fn render_placebo(
        &self,
        input: &engine_gpu_vulkan::VulkanFrame,
        params: &RenderParams,
    ) -> Result<RenderOutput, RenderError> {
        #[allow(unused_imports)]
        use ash::vk::Handle;

        let PlaceboInner { vk_ptr, .. } = &self.inner;
        let vk  = *vk_ptr;

        let out_w = if params.output_width  == 0 { input.width  } else { params.output_width  };
        let out_h = if params.output_height == 0 { input.height } else { params.output_height };

        // ── Wrap the input VkImage ────────────────────────────────────────
        //
        // `vk_image_handle()` returns the u64 raw handle.
        // `format` is stored as a u32 VkFormat value.
        // Usage: the DMA-BUF imported image was created with
        //   SAMPLED | TRANSFER_SRC (see linux_vaapi_vulkan.rs).
        let vk_sampled_transfer_src: u32 = 0x0001 | 0x0040; // VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT

        let src_tex = unsafe {
            ffi::engine_pl_wrap_vkimage(
                vk,
                input.vk_image_handle(),
                input.width  as i32,
                input.height as i32,
                input.format,
                vk_sampled_transfer_src,
            )
        };

        if src_tex.is_null() {
            return Err(RenderError::Placebo(
                "engine_pl_wrap_vkimage failed for input frame".into(),
            ));
        }

        // Release the wrapped image to libplacebo: currently UNDEFINED layout,
        // no pending semaphore.  libplacebo will transition it as needed.
        unsafe {
            ffi::engine_pl_tex_release(
                vk,
                src_tex,
                /* VK_IMAGE_LAYOUT_UNDEFINED */ 0,
                /* access: none              */ 0,
                /* sem_in: none              */ 0,
            );
        }

        self.render_tail(
            src_tex,
            input.width  as i32,
            input.height as i32,
            params,
            out_w,
            out_h,
        )
    }

    /// Shared render tail (§6): output texture → `render_image` with the
    /// `ColorMetadata`→cd/m² conversion → hold for blit.
    ///
    /// Both entry points converge here so colour/render logic cannot diverge:
    /// [`RenderPipeline::render`] (Tier-0 wraps) and
    /// [`RenderPipeline::render_software_upload`] (Tier-1/Tier-2 uploads).
    /// Takes over `src_tex` on all paths: the wrapper is destroyed after
    /// `render_image` (the underlying image is never destroyed — it is owned
    /// by the interop import or by libplacebo's planar tex), and the output
    /// tex is destroyed on failure paths.
    ///
    /// The caller must have released `src_tex` to libplacebo already
    /// (UNDEFINED layout + no semaphore, matching the Tier-0 wrap contract).
    #[cfg(has_libplacebo)]
    fn render_tail(
        &self,
        src_tex: *mut ffi::EnginePlTex,
        src_width: i32,
        src_height: i32,
        params: &RenderParams,
        out_w: u32,
        out_h: u32,
    ) -> Result<RenderOutput, RenderError> {
        let PlaceboInner { vk_ptr, rr_ptr, .. } = &self.inner;
        let vk  = *vk_ptr;
        let rr  = *rr_ptr;

        // ── Create the output texture ─────────────────────────────────────
        let dst_tex = unsafe {
            ffi::engine_pl_create_output_tex(vk, out_w as i32, out_h as i32)
        };

        if dst_tex.is_null() {
            // Clean up the wrapped src before returning the error.
            let mut s = src_tex;
            unsafe { ffi::engine_pl_tex_destroy(vk, &mut s) };
            return Err(RenderError::Placebo(
                "engine_pl_create_output_tex failed".into(),
            ));
        }

        // ── Extract HDR metadata ──────────────────────────────────────────
        //
        // Convert from the scaled integer representation in Hdr10Metadata to
        // the float cd/m² values that libplacebo expects:
        //   max_luminance / min_luminance are stored ×10000 (u32)
        //   max_content_light_level / max_frame_average_light_level are in
        //   cd/m² directly (u16)
        //
        // Priority in the shim (matches libplacebo v5+ pl_map_hdr_metadata):
        // max_luma/min_luma = mastering display luminance; max_cll/max_fall
        // are informational only. All values are absolute cd/m².
        // hdr_min_luma is now live (v5+ pl_hdr_metadata.min_luma).
        let color = &params.color;
        let (hdr_max_luma, hdr_min_luma, hdr_max_cll, hdr_max_fall) =
            if let Some(ref h) = color.hdr10 {
                (
                    h.max_luminance as f32 / 10_000.0,
                    h.min_luminance as f32 / 10_000.0,
                    h.max_content_light_level as f32,
                    h.max_frame_average_light_level as f32,
                )
            } else {
                (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32)
            };

        // ── Render ────────────────────────────────────────────────────────
        //
        // chroma_location: AVCHROMA_LOC_UNSPECIFIED (0) if not stored on the
        // frame — libplacebo's pl_chroma_from_av maps 0 to PL_CHROMA_UNKNOWN,
        // which lets the renderer apply the correct default per colour system.
        let chroma_location = color.chroma_location;

        let ok = unsafe {
            ffi::engine_pl_render_image(
                rr, vk, src_tex,
                src_width,
                src_height,
                color.color_primaries,
                color.color_trc,
                color.colorspace,
                color.color_range,
                chroma_location,
                hdr_max_luma,
                hdr_min_luma,
                hdr_max_cll,
                hdr_max_fall,
                dst_tex,
                params.hdr_tonemapping,
                params.deband,
            )
        };

        // Destroy the input wrapper (does NOT destroy the underlying VkImage).
        let mut s = src_tex;
        unsafe { ffi::engine_pl_tex_destroy(vk, &mut s) };

        if !ok {
            let mut d = dst_tex;
            unsafe { ffi::engine_pl_tex_destroy(vk, &mut d) };
            return Err(RenderError::Placebo(
                "engine_pl_render_image failed".into(),
            ));
        }

        // ── Hold the output for the presenter ─────────────────────────────
        let vk_image = unsafe {
            ffi::engine_pl_tex_hold_for_blit(vk, dst_tex, /* sem_out */ 0)
        };

        if vk_image == 0 {
            let mut d = dst_tex;
            unsafe { ffi::engine_pl_tex_destroy(vk, &mut d) };
            return Err(RenderError::Placebo(
                "engine_pl_tex_hold_for_blit returned 0".into(),
            ));
        }

        tracing::trace!(
            src_w = src_width, src_h = src_height,
            dst_w = out_w, dst_h = out_h,
            vk_image,
            "libplacebo render complete"
        );

        Ok(RenderOutput {
            vk_image,
            width:  out_w,
            height: out_h,
            drop_state: RenderOutputDrop {
                vk_ptr: vk,
                output_tex: dst_tex,
            },
        })
    }

    /// Tier-1/Tier-2 entry point: upload CPU planes into a `pl_tex`, then run
    /// the standard render tail (output tex → render image → hold for blit).
    ///
    /// Design: `docs/14-tier1-fallback-design.md` §6. `frame` carries owned
    /// NV12/P010 bytes with explicit strides (see [`CpuFrame`]); colour
    /// metadata flows unchanged through all tiers, and the downstream path is
    /// the shared [`RenderPipeline::render_tail`] — no duplicated
    /// colour/render logic. Tier 1 and Tier 2 differ only in *where the bytes
    /// came from*.
    ///
    /// Without the `libplacebo` feature this validates the frame (so
    /// malformed input still reports [`RenderError::UnsupportedFormat`]) and
    /// then returns [`RenderError::NotBuilt`].
    pub fn render_software_upload(
        &self,
        frame: &CpuFrame,
        params: &RenderParams,
    ) -> Result<RenderOutput, RenderError> {
        #[cfg(not(has_libplacebo))]
        {
            // Validate first so malformed frames report UnsupportedFormat
            // even in stub builds (§10.2); well-formed frames report NotBuilt.
            let _ = software_upload_plan(frame)?;
            let _ = (self, params);
            return Err(RenderError::NotBuilt);
        }

        #[cfg(has_libplacebo)]
        {
            self.render_software_upload_placebo(frame, params)
        }
    }

    /// `libplacebo`-backed implementation of [`RenderPipeline::render_software_upload`].
    #[cfg(has_libplacebo)]
    fn render_software_upload_placebo(
        &self,
        frame: &CpuFrame,
        params: &RenderParams,
    ) -> Result<RenderOutput, RenderError> {
        let plan = software_upload_plan(frame)?;

        let PlaceboInner { vk_ptr, .. } = &self.inner;
        let vk = *vk_ptr;

        let out_w = if params.output_width  == 0 { frame.width  } else { params.output_width  };
        let out_h = if params.output_height == 0 { frame.height } else { params.output_height };

        // Plane pointers borrow the CpuFrame; the shim copies them during the
        // call (no async callback), so they are dead immediately after return
        // and the frame may drop on any thread afterwards (§8).
        let (ptr0, _) = software_upload_ptrs(frame)[0];
        let (ptr1, _) = software_upload_ptrs(frame)[1];
        let plane_ptrs = [ptr0 as *const c_void, ptr1 as *const c_void];

        // Usage flags stay SAMPLED | TRANSFER_SRC, matching the Tier-0 wrap
        // path: the planar tex is created sampleable + host-writable, and the
        // release below uses the identical UNDEFINED + no-semaphore contract
        // (`pipeline.rs` wrap path; §8) so libplacebo transitions layouts
        // internally from here.
        let src_tex = unsafe {
            ffi::engine_pl_upload_sw_frame(
                vk,
                frame.width  as i32,
                frame.height as i32,
                plan.vk_format,
                plane_ptrs.as_ptr(),
                plan.row_pitches.as_ptr(),
            )
        };

        if src_tex.is_null() {
            return Err(RenderError::Placebo(
                "engine_pl_upload_sw_frame failed for CPU frame".into(),
            ));
        }

        unsafe {
            ffi::engine_pl_tex_release(
                vk,
                src_tex,
                /* VK_IMAGE_LAYOUT_UNDEFINED */ 0,
                /* access: none              */ 0,
                /* sem_in: none              */ 0,
            );
        }

        self.render_tail(
            src_tex,
            frame.width  as i32,
            frame.height as i32,
            params,
            out_w,
            out_h,
        )
    }
}

// The pl_context is thread-affine but the rendered output image can be sent
// to the presentation thread.
unsafe impl Send for RenderPipeline {}

#[cfg(test)]
mod tests {
    //! Headless upload-path tests (`docs/14-tier1-fallback-design.md` §10.2).
    //!
    //! Everything here runs without a Vulkan device or libplacebo: stride /
    //! format validation, rejection edges, and the `(ptr, row_pitch)` pairs
    //! handed to the shim. The lavapipe-gated items (§10.6 full Tier-1 loop,
    //! §10.7 tail-shared assertion) need a real `pl_gpu` and are left unproven
    //! (see step 8).

    use super::*;

    /// Synthetic NV12 frame, `w`×`h`, with `pad` extra bytes per row and a
    /// marker byte per row (`first w bytes of row r == r`, padding `0xFF`).
    fn nv12_frame(w: u32, h: u32, pad: usize) -> CpuFrame {
        let uw = w as usize;
        let uh = h as usize;
        let stride0 = uw + pad;
        let stride1 = uw + pad;
        let mut y = vec![0xFFu8; stride0 * uh];
        for r in 0..uh {
            for c in 0..uw {
                y[r * stride0 + c] = r as u8;
            }
        }
        let mut uv = vec![0xFFu8; stride1 * uh / 2];
        for r in 0..uh / 2 {
            for c in 0..uw {
                uv[r * stride1 + c] = (0x80 + r) as u8;
            }
        }
        CpuFrame {
            width: w,
            height: h,
            pix_fmt: AV_PIX_FMT_NV12,
            planes: [y, uv],
            strides: [stride0, stride1],
            color_metadata: ColorMetadata::default(),
            pts_us: 0,
        }
    }

    /// Synthetic P010 frame, `w`×`h`, 2 bytes per sample, padded rows.
    fn p010_frame(w: u32, h: u32, pad: usize) -> CpuFrame {
        let row_bytes = w as usize * 2;
        let stride = row_bytes + pad;
        let uh = h as usize;
        CpuFrame {
            width: w,
            height: h,
            pix_fmt: AV_PIX_FMT_P010,
            planes: [
                vec![0xABu8; stride * uh],
                vec![0xCDu8; stride * uh / 2],
            ],
            strides: [stride, stride],
            color_metadata: ColorMetadata::default(),
            pts_us: 0,
        }
    }

    #[test]
    fn upload_plan_nv12_tight_strides() {
        let f = nv12_frame(8, 4, 0);
        let plan = software_upload_plan(&f).expect("tight NV12 must validate");
        assert_eq!(plan.vk_format, VK_FORMAT_NV12_2PLANE_420);
        assert_eq!(plan.bytes_per_sample, 1);
        assert_eq!(plan.row_pitches, [8, 8]);
        // Plane 1 is half-height: 8*4 and 8*2.
        assert_eq!(plan.plane_lengths, [32, 16]);
    }

    #[test]
    fn upload_plan_p010_padded_strides() {
        let f = p010_frame(6, 4, 4);
        let plan = software_upload_plan(&f).expect("padded P010 must validate");
        assert_eq!(plan.vk_format, VK_FORMAT_P010_2PLANE_420);
        assert_eq!(plan.bytes_per_sample, 2);
        assert_eq!(plan.row_pitches, [16, 16]);
        assert_eq!(plan.plane_lengths, [64, 32]);
    }

    #[test]
    fn upload_plan_rejects_unknown_pix_fmt() {
        let mut f = nv12_frame(8, 4, 0);
        // YUV420P (3-plane) is outside the v1 allowlist, as is garbage.
        for bad in [0, 24, -1, 999] {
            f.pix_fmt = bad;
            assert!(
                matches!(
                    software_upload_plan(&f),
                    Err(RenderError::UnsupportedFormat(_))
                ),
                "pix_fmt {bad} must be rejected"
            );
        }
    }

    #[test]
    fn upload_plan_rejects_odd_or_zero_dimensions() {
        for (w, h) in [(8, 5), (7, 4), (7, 5), (0, 4), (8, 0), (0, 0)] {
            // Bypass the marker helper (it assumes even dims for UV sizing).
            let stride = (w as usize).max(2);
            let uh = (h as usize).max(2);
            let f = CpuFrame {
                width: w,
                height: h,
                pix_fmt: AV_PIX_FMT_NV12,
                planes: [vec![0u8; stride * uh], vec![0u8; stride * uh / 2]],
                strides: [stride, stride],
                color_metadata: ColorMetadata::default(),
                pts_us: 0,
            };
            assert!(
                matches!(
                    software_upload_plan(&f),
                    Err(RenderError::UnsupportedFormat(_))
                ),
                "{w}x{h} must be rejected"
            );
        }
    }

    #[test]
    fn upload_plan_rejects_short_stride_and_short_buffer() {
        // Stride narrower than the row.
        let mut f = nv12_frame(8, 4, 0);
        f.strides = [7, 8];
        assert!(matches!(
            software_upload_plan(&f),
            Err(RenderError::UnsupportedFormat(_))
        ));

        // Buffer shorter than stride * plane height.
        let mut f = nv12_frame(8, 4, 0);
        f.planes[1].truncate(15);
        assert!(matches!(
            software_upload_plan(&f),
            Err(RenderError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn upload_ptrs_match_plane_offsets_with_padding() {
        // The (ptr, row_pitch) pairs handed to the shim must equal the
        // expected plane offsets even with padded strides.
        let f = nv12_frame(8, 4, 4);
        let [(p0, pitch0), (p1, pitch1)] = software_upload_ptrs(&f);
        assert_eq!(p0, f.planes[0].as_ptr());
        assert_eq!(p1, f.planes[1].as_ptr());
        assert_eq!((pitch0, pitch1), (12, 12));

        // Stride-independent row extraction through the shim-shaped pairs.
        unsafe {
            for r in 0..4usize {
                let row = std::slice::from_raw_parts(p0.add(r * pitch0), 8);
                assert!(row.iter().all(|&b| b == r as u8), "Y row {r}");
                // Padding between rows is untouched (stride honoured).
                assert_eq!(*p0.add(r * pitch0 + 8), 0xFF);
            }
            for r in 0..2usize {
                let row = std::slice::from_raw_parts(p1.add(r * pitch1), 8);
                assert!(row.iter().all(|&b| b == (0x80 + r) as u8), "UV row {r}");
            }
        }
    }

    /// Stub builds have no shim to call: a valid frame must report `NotBuilt`
    /// (validation passed, backend missing), while a malformed frame must
    /// report `UnsupportedFormat` (validation runs first). §10.2 item 2.
    #[cfg(not(has_libplacebo))]
    #[test]
    fn stub_upload_validates_before_notbuilt() {
        let pipe = RenderPipeline { _private: () };
        let params = RenderParams::default();

        let ok = nv12_frame(8, 4, 0);
        assert!(matches!(
            pipe.render_software_upload(&ok, &params),
            Err(RenderError::NotBuilt)
        ));

        let mut bad = nv12_frame(8, 4, 0);
        bad.pix_fmt = 0;
        assert!(matches!(
            pipe.render_software_upload(&bad, &params),
            Err(RenderError::UnsupportedFormat(_))
        ));

        let mut bad = nv12_frame(8, 4, 0);
        bad.height = 5;
        // Rebuild buffers to match the odd height so the failure is the
        // dimension gate, not a short buffer.
        bad.planes = [vec![0u8; 8 * 5], vec![0u8; 8 * 2]];
        assert!(matches!(
            pipe.render_software_upload(&bad, &params),
            Err(RenderError::UnsupportedFormat(_))
        ));
    }
}
