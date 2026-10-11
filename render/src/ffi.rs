//! Raw `extern "C"` bindings to the libplacebo C shim.
//!
//! These declarations mirror `include/engine_placebo.h` exactly. Any
//! divergence between the two is a bug. The C shim is compiled by
//! `build.rs` when the `libplacebo` Cargo feature is enabled.
//!
//! # Safety contract
//!
//! Every function here is `unsafe` because they cross an FFI boundary.
//! Callers are responsible for:
//! * Passing valid, non-null pointers (except where NULL is explicitly
//!   documented as acceptable).
//! * Maintaining the object lifetime rules described in `engine_placebo.h`.
//! * Not calling any `pl_tex_*` function on an image that is currently
//!   "held" by the user side (see `engine_pl_tex_release` /
//!   `engine_pl_tex_hold_for_blit`).

#![allow(non_camel_case_types)]

#[cfg(has_libplacebo)]
use std::ffi::c_void;

/// Opaque pl_context wrapper.
#[repr(C)]
pub struct EnginePlCtx {
    _opaque: [u8; 0],
}

/// Opaque pl_vulkan wrapper.
#[repr(C)]
pub struct EnginePlVk {
    _opaque: [u8; 0],
}

/// Opaque pl_renderer wrapper.
#[repr(C)]
pub struct EnginePlRenderer {
    _opaque: [u8; 0],
}

/// Opaque pl_tex wrapper.
#[repr(C)]
pub struct EnginePlTex {
    _opaque: [u8; 0],
}

#[cfg(has_libplacebo)]
unsafe extern "C" {
    // ── Context ──────────────────────────────────────────────────────────

    /// Create a pl_context.  Returns NULL on failure.
    pub fn engine_pl_ctx_create() -> *mut EnginePlCtx;

    /// Destroy a pl_context and zero the pointer.
    pub fn engine_pl_ctx_destroy(ctx: *mut *mut EnginePlCtx);

    // ── Vulkan device import ──────────────────────────────────────────────

    /// Import an existing VkDevice into libplacebo.
    pub fn engine_pl_vulkan_import(
        pl_ctx:          *mut EnginePlCtx,
        vk_instance:     u64,
        vk_phys_device:  u64,
        vk_device:       u64,
        gfx_family:      u32,
        gfx_count:       u32,
        compute_family:  u32,
        compute_count:   u32,
        xfer_family:     u32,
        xfer_count:      u32,
    ) -> *mut EnginePlVk;

    /// Destroy the pl_vulkan wrapper. The underlying VkDevice is NOT freed.
    pub fn engine_pl_vulkan_destroy(vk: *mut *mut EnginePlVk);

    // ── Renderer ─────────────────────────────────────────────────────────

    /// Create a pl_renderer.
    pub fn engine_pl_renderer_create(
        pl_ctx: *mut EnginePlCtx,
        vk:     *mut EnginePlVk,
    ) -> *mut EnginePlRenderer;

    /// Destroy a pl_renderer.
    pub fn engine_pl_renderer_destroy(rr: *mut *mut EnginePlRenderer);

    // ── Texture management ────────────────────────────────────────────────

    /// Wrap an existing VkImage as a pl_tex (image is initially "held").
    pub fn engine_pl_wrap_vkimage(
        vk:           *mut EnginePlVk,
        image_handle: u64,
        width:        i32,
        height:       i32,
        vk_format:    u32,
        vk_usage:     u32,
    ) -> *mut EnginePlTex;

    /// Create a new RGBA8 output texture owned by libplacebo.
    pub fn engine_pl_create_output_tex(
        vk:     *mut EnginePlVk,
        width:  i32,
        height: i32,
    ) -> *mut EnginePlTex;

    /// Create a host-writable planar pl_tex and upload CPU planes into it.
    ///
    /// Tier-1/Tier-2 software-upload entry point
    /// (`docs/14-tier1-fallback-design.md` §6). Mirrors
    /// `include/engine_placebo.h`; any divergence between the two is a bug.
    ///
    /// * `vk_format` — `VkFormat` value; only the two Tier-1 2-plane YUV
    ///   formats (`VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` for NV12,
    ///   `VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` for P010).
    /// * `planes` — pointer to 2 plane base pointers (`[Y, interleaved UV]`);
    ///   the shim copies the bytes during the call, so the caller's buffers
    ///   only need to outlive the call.
    /// * `strides` — pointer to 2 row pitches in bytes (may exceed
    ///   `width * bytes_per_pixel`).
    ///
    /// Returns NULL on failure. The caller destroys the wrapper with
    /// [`engine_pl_tex_destroy`](self::engine_pl_tex_destroy) after rendering.
    pub fn engine_pl_upload_sw_frame(
        vk:        *mut EnginePlVk,
        width:     i32,
        height:    i32,
        vk_format: u32,
        planes:    *const *const c_void,
        strides:   *const usize,
    ) -> *mut EnginePlTex;

    /// Destroy a pl_tex wrapper.
    pub fn engine_pl_tex_destroy(vk: *mut EnginePlVk, tex: *mut *mut EnginePlTex);

    // ── Frame synchronisation ─────────────────────────────────────────────

    /// Release a held image back to libplacebo.
    pub fn engine_pl_tex_release(
        vk:         *mut EnginePlVk,
        tex:        *mut EnginePlTex,
        vk_layout:  u32,
        vk_access:  u32,
        sem_in:     u64,
    );

    /// Hold an output texture and transition it to TRANSFER_SRC_OPTIMAL.
    /// Returns the raw VkImage handle, or 0 on failure.
    pub fn engine_pl_tex_hold_for_blit(
        vk:      *mut EnginePlVk,
        tex:     *mut EnginePlTex,
        sem_out: u64,
    ) -> u64;

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Render src → dst via libplacebo's colour/scale/HDR pipeline.
    ///
    /// Color metadata params are raw FFmpeg enum int values:
    ///   color_primaries  — AVColorPrimaries
    ///   color_trc        — AVColorTransferCharacteristic
    ///   colorspace       — AVColorSpace
    ///   color_range      — AVColorRange  (0=unspecified, 1=MPEG, 2=JPEG)
    ///   chroma_location  — AVChromaLocation (0=unspecified, 1=left, 2=center)
    ///
    /// HDR static metadata in cd/m² — pass 0 for any absent value:
    ///   hdr_max_luma    — mastering display peak luminance
    ///   hdr_min_luma    — mastering display min luminance (live since
    ///                     libplacebo v5 pl_hdr_metadata.min_luma)
    ///   hdr_max_cll     — MaxCLL (informational; ignored by libplacebo)
    ///   hdr_max_fall    — MaxFALL (informational; ignored by libplacebo)
    #[allow(clippy::too_many_arguments)]
    pub fn engine_pl_render_image(
        rr:               *mut EnginePlRenderer,
        vk:               *mut EnginePlVk,
        src:              *mut EnginePlTex,
        src_width:        i32,
        src_height:       i32,
        color_primaries:  i32,
        color_trc:        i32,
        colorspace:       i32,
        color_range:      i32,
        chroma_location:  i32,
        hdr_max_luma:     f32,
        hdr_min_luma:     f32,
        hdr_max_cll:      f32,
        hdr_max_fall:     f32,
        dst:              *mut EnginePlTex,
        hdr_tonemapping:  bool,
        deband:           bool,
    ) -> bool;
}
