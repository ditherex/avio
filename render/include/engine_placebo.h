/**
 * engine_placebo.h — C shim interface over libplacebo.
 *
 * This header defines the thin C API that Rust (engine-render/pipeline.rs)
 * calls into. All libplacebo struct construction happens on the C side; Rust
 * only sees flat scalar arguments and opaque pointer types, which avoids the
 * fragile struct-layout problem that would arise from replicating libplacebo's
 * nested structs in Rust FFI declarations.
 *
 * Calling convention: every function returns NULL / false / 0 on failure.
 * Failures are printed to stderr by the embedded pl_context log callback.
 *
 * Lifetime rules:
 *   - EnginePlCtx must outlive all objects derived from it.
 *   - EnginePlVk must outlive all EnginePlTex and EnginePlRenderer objects.
 *   - Destroy in reverse creation order.
 */

#ifndef ENGINE_PLACEBO_H_
#define ENGINE_PLACEBO_H_

#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Opaque wrappers ---------------------------------------------------------- */

typedef struct EnginePlCtx      EnginePlCtx;
typedef struct EnginePlVk       EnginePlVk;
typedef struct EnginePlRenderer EnginePlRenderer;
typedef struct EnginePlTex      EnginePlTex;

/* Context ------------------------------------------------------------------ */

/** Create a pl_context with a stderr log callback at DEBUG level. */
EnginePlCtx *engine_pl_ctx_create(void);

/** Destroy a pl_context and zero-out the pointer. */
void engine_pl_ctx_destroy(EnginePlCtx **ctx);

/* Vulkan device import ----------------------------------------------------- */

/**
 * Wrap an existing VkDevice (and its associated VkInstance / VkPhysicalDevice)
 * into a pl_vulkan context.
 *
 * Phase 1 note: only pass the graphics queue; leave compute/transfer as
 * {0, 0} if you want a single-queue import (avoids CONCURRENT sharing
 * requirements on the DMA-BUF-imported VkImages).
 *
 * @param vk_instance      raw VkInstance handle (uint64 on 64-bit Linux)
 * @param vk_phys_device   raw VkPhysicalDevice handle
 * @param vk_device        raw VkDevice handle
 * @param gfx_family       graphics queue family index
 * @param gfx_count        graphics queue family count
 * @param compute_family   compute queue family index  (0 if same as gfx)
 * @param compute_count    compute queue count         (0 if same as gfx)
 * @param xfer_family      transfer queue family index (0 if same as gfx)
 * @param xfer_count       transfer queue count        (0 if same as gfx)
 */
EnginePlVk *engine_pl_vulkan_import(
    EnginePlCtx *pl_ctx,
    uint64_t vk_instance,
    uint64_t vk_phys_device,
    uint64_t vk_device,
    uint32_t gfx_family,
    uint32_t gfx_count,
    uint32_t compute_family,
    uint32_t compute_count,
    uint32_t xfer_family,
    uint32_t xfer_count
);

/** Destroy the pl_vulkan wrapper. The underlying VkDevice is NOT destroyed. */
void engine_pl_vulkan_destroy(EnginePlVk **vk);

/* Renderer ----------------------------------------------------------------- */

/** Create a pl_renderer backed by the given pl_vulkan context. */
EnginePlRenderer *engine_pl_renderer_create(EnginePlCtx *pl_ctx,
                                             EnginePlVk  *vk);

/** Destroy a pl_renderer. */
void engine_pl_renderer_destroy(EnginePlRenderer **rr);

/* Texture management ------------------------------------------------------- */

/**
 * Wrap an externally-created VkImage (e.g. DMA-BUF imported) as a pl_tex.
 *
 * The image is initially considered "held" by the caller. Call
 * engine_pl_tex_release() before passing it to engine_pl_render_image().
 *
 * The VkImage is NOT destroyed when the returned EnginePlTex is destroyed.
 *
 * @param image_handle  raw VkImage handle (u64)
 * @param vk_format     VkFormat value (e.g. VK_FORMAT_G8_B8R8_2PLANE_420_UNORM)
 * @param vk_usage      VkImageUsageFlags the image was created with
 */
EnginePlTex *engine_pl_wrap_vkimage(
    EnginePlVk *vk,
    uint64_t    image_handle,
    int         width,
    int         height,
    uint32_t    vk_format,
    uint32_t    vk_usage
);

/**
 * Create a new RGBA8 render target texture owned by libplacebo.
 * Suitable as the `dst` argument to engine_pl_render_image().
 */
EnginePlTex *engine_pl_create_output_tex(
    EnginePlVk *vk,
    int         width,
    int         height
);

/** Destroy an EnginePlTex. Wrapped images have their VkImage left intact. */
void engine_pl_tex_destroy(EnginePlVk *vk, EnginePlTex **tex);

/* Software upload (Tier-1/Tier-2) ------------------------------------------------ */

/**
 * Create a host-writable planar pl_tex of (width,height,vk_format) and upload
 * CPU planes into it (Tier-1/Tier-2 software-upload entry point).
 *
 * Modelled on mpv's OSD upload (video/out/vo_gpu_next.c:330-358:
 * host-writable tex + pl_tex_upload with {ptr, row_pitch}).
 *
 * The texture is created fresh on every call (no reuse slot); the caller
 * owns the returned wrapper and destroys it with engine_pl_tex_destroy()
 * after rendering (same discipline as the Tier-0 wrap path).
 *
 * @param vk_format  VkFormat value; only the two Tier-1 2-plane YUV formats:
 *                   VK_FORMAT_G8_B8R8_2PLANE_420_UNORM (NV12) and
 *                   VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 (P010).
 * @param planes     CPU plane pointers: planes[0]=Y, planes[1]=interleaved UV.
 *                   Copied during the call; may be released on return.
 * @param strides    row pitch in bytes per plane (may exceed width * bpp).
 *
 * Returns NULL on any failure (null args, unsupported format, no planar GPU
 * format, tex creation or plane upload failure). Failures are printed to
 * stderr by the embedded pl_context log callback.
 */
EnginePlTex *engine_pl_upload_sw_frame(
    EnginePlVk  *vk,
    int          width,
    int          height,
    uint32_t     vk_format,
    const void  *planes[2],
    const size_t strides[2]
);

/* Frame synchronisation ---------------------------------------------------- */

/**
 * Release a previously-held wrapped image back to libplacebo, supplying its
 * current Vulkan layout and access mask.
 *
 * Must be called after engine_pl_wrap_vkimage() (which creates it in the
 * "held" state) and before engine_pl_render_image().
 *
 * For a newly DMA-BUF–imported image in UNDEFINED layout use:
 *   layout = VK_IMAGE_LAYOUT_UNDEFINED (0)
 *   access = 0
 *   sem_in = 0
 */
void engine_pl_tex_release(
    EnginePlVk  *vk,
    EnginePlTex *tex,
    uint32_t     vk_layout,  /* VkImageLayout */
    uint32_t     vk_access,  /* VkAccessFlags */
    uint64_t     sem_in      /* VkSemaphore (0 = none) */
);

/**
 * Hold an output texture and transition it to TRANSFER_SRC_OPTIMAL so the
 * Vulkan blit path can copy it to the swapchain.
 *
 * Returns the raw VkImage handle, or 0 on failure.
 * Call engine_pl_tex_release() once the blit is done.
 *
 * @param sem_out  VkSemaphore to signal when the transition completes (0 = none)
 */
uint64_t engine_pl_tex_hold_for_blit(
    EnginePlVk  *vk,
    EnginePlTex *tex,
    uint64_t     sem_out
);

/* Rendering ---------------------------------------------------------------- */

/**
 * Render src → dst through libplacebo's colour/scale/HDR pipeline.
 *
 * Before calling: src must NOT be held (call engine_pl_tex_release() first).
 * After calling: dst is still owned by libplacebo; call
 *                engine_pl_tex_hold_for_blit() to obtain the VkImage for
 *                presentation, then engine_pl_tex_release() when done.
 *
 * Color metadata parameters match FFmpeg's enum values:
 *   color_primaries  — AVColorPrimaries
 *   color_trc        — AVColorTransferCharacteristic
 *   colorspace       — AVColorSpace (YCbCr matrix)
 *   color_range      — AVColorRange (0=unspecified, 1=MPEG/limited, 2=JPEG/full)
 *   chroma_location  — AVChromaLocation (0=unspecified, 1=left, 2=center, …)
 *
 * HDR metadata (all in cd/m², set to 0 if not present):
 *   hdr_max_luma   — mastering display peak luminance (cd/m²)
 *   hdr_min_luma   — mastering display min luminance (cd/m²); live since
 *                    libplacebo v5 (pl_hdr_metadata.min_luma). Pass 0 if absent.
 *   hdr_max_cll    — content MaxCLL (informational; ignored by libplacebo)
 *   hdr_max_fall   — content MaxFALL (informational; ignored by libplacebo)
 *
 * @param hdr_tonemapping  enable HDR→SDR tone-mapping (set false for SDR content)
 * @param deband           enable debanding filter
 */
bool engine_pl_render_image(
    EnginePlRenderer *rr,
    EnginePlVk       *vk,
    EnginePlTex      *src,
    int               src_width,
    int               src_height,
    int               color_primaries,   /* AVColorPrimaries */
    int               color_trc,         /* AVColorTransferCharacteristic */
    int               colorspace,        /* AVColorSpace */
    int               color_range,       /* AVColorRange */
    int               chroma_location,   /* AVChromaLocation */
    float             hdr_max_luma,      /* mastering display peak (cd/m²), 0=absent */
    float             hdr_min_luma,      /* mastering display min  (cd/m²), 0=absent */
    float             hdr_max_cll,       /* MaxCLL  (cd/m²), 0=absent */
    float             hdr_max_fall,      /* MaxFALL (cd/m²), 0=absent */
    EnginePlTex      *dst,
    bool              hdr_tonemapping,
    bool              deband
);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* ENGINE_PLACEBO_H_ */
