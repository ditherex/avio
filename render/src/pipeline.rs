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

#[cfg(has_libplacebo)]
use crate::ffi;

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

        let PlaceboInner { vk_ptr, rr_ptr, .. } = &self.inner;
        let vk  = *vk_ptr;
        let rr  = *rr_ptr;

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
                input.width  as i32,
                input.height as i32,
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
            src_w = input.width, src_h = input.height,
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
}

// The pl_context is thread-affine but the rendered output image can be sent
// to the presentation thread.
unsafe impl Send for RenderPipeline {}
