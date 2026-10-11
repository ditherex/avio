/**
 * engine_placebo_shim.c
 *
 * Thin C wrapper over libplacebo, callable from Rust via extern "C".
 * All libplacebo struct construction lives here so Rust never has to
 * replicate the fragile nested struct layouts.
 *
 * Build: compiled by engine-render's build.rs when the `libplacebo`
 * Cargo feature is enabled; linked into the Rust crate via `cc`.
 *
 * Colour-mapping strategy
 * -----------------------
 * We use libplacebo's own <libplacebo/utils/libav.h> conversion functions
 * (pl_primaries_from_av, pl_transfer_from_av, pl_system_from_av,
 * pl_levels_from_av, pl_chroma_from_av) instead of hand-rolling switch
 * tables.  This matches how mpv itself populates pl_frame / pl_color_space /
 * pl_color_repr (see mpv's video/mp_image.c:color_metadata_from_av_frame
 * and video/out/vo_gpu_next.c:map_frame).
 *
 * Target: libplacebo v5+ (written against 7.349). HDR brightness lives in
 * pl_color_space.hdr (struct pl_hdr_metadata) in ABSOLUTE cd/m² — the v3
 * flat sig_peak/sig_avg (relative to PL_COLOR_SDR_WHITE) no longer exists.
 *
 * libav.h is a "static inline implementation" header — it compiles its
 * function bodies directly into this translation unit when included without
 * a prior PL_LIBAV_IMPLEMENTATION definition.  We suppress the
 * -Wunused-function diagnostic that fires for helpers we don't call.
 */

#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <vulkan/vulkan.h>
#include <libplacebo/config.h>
/* NOTE: libplacebo v6+ removed context.h — the context lives in log.h
 * (pl_context is a compat alias for pl_log). */
#include <libplacebo/log.h>
#include <libplacebo/gpu.h>
#include <libplacebo/vulkan.h>
#include <libplacebo/renderer.h>
#include <libplacebo/colorspace.h>

/*
 * libav.h includes <libavformat/avformat.h>, <libavutil/frame.h>,
 * <libavutil/mastering_display_metadata.h>, etc., which give us the
 * AVColorPrimaries / AVColorTransferCharacteristic / AVColorSpace /
 * AVColorRange / AVChromaLocation enum types needed by the pl_*_from_av()
 * functions.
 */
#include <libplacebo/utils/libav.h>

/* Bring in the typedefs (EnginePlCtx, EnginePlVk, etc.) declared in our own
 * header.  The struct bodies are defined below, which is valid C — a typedef
 * for a struct type can precede the full definition. */
#include "engine_placebo.h"

/* --------------------------------------------------------------------------
 * Log callback — forward WARN+ to stderr, discard noisy DEBUG/TRACE
 * -------------------------------------------------------------------------- */

static void engine_pl_log_cb(void *priv,
                               enum pl_log_level level,
                               const char *msg)
{
    (void)priv;
    if (level <= PL_LOG_WARN) {
        const char *prefix =
            (level == PL_LOG_FATAL) ? "FATAL" :
            (level == PL_LOG_ERR)   ? "ERROR" :
                                      "WARN ";
        fprintf(stderr, "[placebo:%s] %s\n", prefix, msg);
    }
}

/* --------------------------------------------------------------------------
 * Opaque wrappers
 * -------------------------------------------------------------------------- */

struct EnginePlCtx {
    /* libplacebo v6+ folded the context into the logger: the old
     * pl_context_create(api_ver, &params) is gone, replaced by
     * pl_log_create(api_ver, &params). `pl_context` is only a compat alias
     * for `pl_log`, so store the pl_log handle directly. */
    pl_log ctx;
};

struct EnginePlVk {
    pl_vulkan             vk;
    struct EnginePlCtx   *pl_ctx; /* borrowed; NOT owned */
};

struct EnginePlRenderer {
    pl_renderer rr;
};

struct EnginePlTex {
    pl_tex tex;
};

/* --------------------------------------------------------------------------
 * Context
 * -------------------------------------------------------------------------- */

EnginePlCtx *engine_pl_ctx_create(void)
{
    EnginePlCtx *ctx = calloc(1, sizeof(EnginePlCtx));
    if (!ctx) return NULL;

    struct pl_log_params params = {
        .log_cb    = engine_pl_log_cb,
        .log_level = PL_LOG_DEBUG,
    };
    ctx->ctx = pl_log_create(PL_API_VER, &params);
    if (!ctx->ctx) {
        free(ctx);
        return NULL;
    }
    return ctx;
}

void engine_pl_ctx_destroy(EnginePlCtx **ctx_ptr)
{
    if (!ctx_ptr || !*ctx_ptr) return;
    EnginePlCtx *ctx = *ctx_ptr;
    pl_log_destroy(&ctx->ctx);
    free(ctx);
    *ctx_ptr = NULL;
}

/* --------------------------------------------------------------------------
 * Vulkan device import
 * -------------------------------------------------------------------------- */

EnginePlVk *engine_pl_vulkan_import(
    EnginePlCtx *pl_ctx,
    uint64_t     vk_instance,
    uint64_t     vk_phys_device,
    uint64_t     vk_device,
    uint32_t     gfx_family,
    uint32_t     gfx_count,
    uint32_t     compute_family,
    uint32_t     compute_count,
    uint32_t     xfer_family,
    uint32_t     xfer_count)
{
    if (!pl_ctx) return NULL;

    struct pl_vulkan_import_params params = {
        .instance    = (VkInstance)(uintptr_t)vk_instance,
        .phys_device = (VkPhysicalDevice)(uintptr_t)vk_phys_device,
        .device      = (VkDevice)(uintptr_t)vk_device,
        .queue_graphics = { .index = gfx_family,     .count = gfx_count     },
        .queue_compute  = { .index = compute_family, .count = compute_count },
        .queue_transfer = { .index = xfer_family,    .count = xfer_count    },
    };

    pl_vulkan vk = pl_vulkan_import(pl_ctx->ctx, &params);
    if (!vk) {
        fprintf(stderr, "[placebo:ERROR] pl_vulkan_import failed\n");
        return NULL;
    }

    EnginePlVk *out = calloc(1, sizeof(EnginePlVk));
    if (!out) {
        pl_vulkan_destroy(&vk);
        return NULL;
    }
    out->vk     = vk;
    out->pl_ctx = pl_ctx;
    return out;
}

void engine_pl_vulkan_destroy(EnginePlVk **vk_ptr)
{
    if (!vk_ptr || !*vk_ptr) return;
    EnginePlVk *v = *vk_ptr;
    pl_vulkan_destroy(&v->vk);
    free(v);
    *vk_ptr = NULL;
}

/* --------------------------------------------------------------------------
 * Renderer
 * -------------------------------------------------------------------------- */

EnginePlRenderer *engine_pl_renderer_create(EnginePlCtx *pl_ctx,
                                             EnginePlVk  *vk)
{
    if (!pl_ctx || !vk) return NULL;

    pl_renderer rr = pl_renderer_create(pl_ctx->ctx, vk->vk->gpu);
    if (!rr) {
        fprintf(stderr, "[placebo:ERROR] pl_renderer_create failed\n");
        return NULL;
    }

    EnginePlRenderer *out = calloc(1, sizeof(EnginePlRenderer));
    if (!out) {
        pl_renderer_destroy(&rr);
        return NULL;
    }
    out->rr = rr;
    return out;
}

void engine_pl_renderer_destroy(EnginePlRenderer **rr_ptr)
{
    if (!rr_ptr || !*rr_ptr) return;
    EnginePlRenderer *r = *rr_ptr;
    pl_renderer_destroy(&r->rr);
    free(r);
    *rr_ptr = NULL;
}

/* --------------------------------------------------------------------------
 * Texture management
 * -------------------------------------------------------------------------- */

EnginePlTex *engine_pl_wrap_vkimage(
    EnginePlVk *vk,
    uint64_t    image_handle,
    int         width,
    int         height,
    uint32_t    vk_format,
    uint32_t    vk_usage)
{
    if (!vk || !image_handle) return NULL;

    struct pl_vulkan_wrap_params params = {
        .image  = (VkImage)(uintptr_t)image_handle,
        .width  = width,
        .height = height,
        .depth  = 0, /* 2-D */
        .format = (VkFormat)vk_format,
        .usage  = (VkImageUsageFlags)vk_usage,
    };

    pl_tex tex = pl_vulkan_wrap(vk->vk->gpu, &params);
    if (!tex) {
        fprintf(stderr,
                "[placebo:ERROR] pl_vulkan_wrap failed "
                "(format=0x%x, %dx%d)\n",
                vk_format, width, height);
        return NULL;
    }

    EnginePlTex *out = calloc(1, sizeof(EnginePlTex));
    if (!out) {
        pl_tex_destroy(vk->vk->gpu, &tex);
        return NULL;
    }
    out->tex = tex;
    return out;
}

EnginePlTex *engine_pl_create_output_tex(
    EnginePlVk *vk,
    int         width,
    int         height)
{
    if (!vk) return NULL;

    /* Find a renderable + sampleable RGBA8 format */
    pl_fmt fmt = pl_find_fmt(
        vk->vk->gpu,
        PL_FMT_UNORM,
        4,     /* 4 components (RGBA) */
        8,     /* min depth per component */
        8,     /* host bits per component */
        PL_FMT_CAP_RENDERABLE | PL_FMT_CAP_SAMPLEABLE | PL_FMT_CAP_BLITTABLE);

    if (!fmt) {
        /* fall back to 3-component RGB8 — less likely but try */
        fmt = pl_find_fmt(vk->vk->gpu, PL_FMT_UNORM, 3, 8, 8,
                          PL_FMT_CAP_RENDERABLE | PL_FMT_CAP_SAMPLEABLE);
    }
    if (!fmt) {
        fprintf(stderr,
                "[placebo:ERROR] no suitable RGBA8 format found for output texture\n");
        return NULL;
    }

    struct pl_tex_params params = {
        .w          = width,
        .h          = height,
        .format     = fmt,
        .renderable = true,
        .sampleable = true,
        .storable   = true,
        .blit_src   = true,
        .blit_dst   = true,
    };

    pl_tex tex = pl_tex_create(vk->vk->gpu, &params);
    if (!tex) {
        fprintf(stderr,
                "[placebo:ERROR] pl_tex_create for output %dx%d failed\n",
                width, height);
        return NULL;
    }

    EnginePlTex *out = calloc(1, sizeof(EnginePlTex));
    if (!out) {
        pl_tex_destroy(vk->vk->gpu, &tex);
        return NULL;
    }
    out->tex = tex;
    return out;
}

void engine_pl_tex_destroy(EnginePlVk *vk, EnginePlTex **tex_ptr)
{
    if (!vk || !tex_ptr || !*tex_ptr) return;
    EnginePlTex *t = *tex_ptr;
    pl_tex_destroy(vk->vk->gpu, &t->tex);
    free(t);
    *tex_ptr = NULL;
}

/* --------------------------------------------------------------------------
 * Tier-1/Tier-2 software upload
 *
 * CPU bytes (NV12/P010, explicit per-plane row pitches) -> planar pl_tex.
 *
 * Modelled on mpv's OSD upload (video/out/vo_gpu_next.c:330-358: a
 * host-writable tex plus pl_tex_upload with pl_tex_transfer_params
 * {ptr, row_pitch}). mpv's multi-plane video-frame path
 * (upload_planes_sw, vo_gpu_next.c:926+, via pl_upload_plane) yields one tex
 * per plane; here the design converges on a single planar pl_tex instead so
 * the downstream render_image path is identical to the Tier-0 DMA-BUF wrap
 * (one multi-plane tex sampled as Y=comp0, Cb=comp1, Cr=comp2). The bridge
 * is pl_tex.planes[]: a texture created with a planar pl_fmt exposes its
 * sub-plane textures, and each sub-plane is uploaded with the same
 * {ptr, row_pitch} transfer shape mpv uses.
 * -------------------------------------------------------------------------- */

/* DRM fourcc values naming the two Tier-1 layouts (see drm_fourcc.h;
 * hardcoded so the shim does not need libdrm headers — same values as
 * interop/src/linux_vaapi_vulkan.rs). */
#define ENGINE_FOURCC_NV12 0x3231564eU /* 'N','V','1','2' little-endian */
#define ENGINE_FOURCC_P010 0x30313050U /* 'P','0','1','0' little-endian */

EnginePlTex *engine_pl_upload_sw_frame(
    EnginePlVk  *vk,
    int          width,
    int          height,
    uint32_t     vk_format,
    const void  *planes[2],
    const size_t strides[2])
{
    if (!vk || !vk->vk || width <= 0 || height <= 0)
        return NULL;
    if (!planes || !strides || !planes[0] || !planes[1])
        return NULL;
    if (strides[0] == 0 || strides[1] == 0)
        return NULL;

    /* Map the caller's VkFormat to the DRM fourcc naming the same 2-plane
     * YUV layout, then resolve the GPU's planar pl_fmt for it. Only the two
     * Tier-1 formats exist here; anything else is rejected so the caller
     * falls back instead of uploading garbage. */
    uint32_t fourcc = 0;
    switch ((VkFormat)vk_format) {
    case VK_FORMAT_G8_B8R8_2PLANE_420_UNORM:
        fourcc = ENGINE_FOURCC_NV12;
        break;
    case VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16:
        fourcc = ENGINE_FOURCC_P010;
        break;
    default:
        fprintf(stderr,
                "[placebo:ERROR] engine_pl_upload_sw_frame: "
                "unsupported VkFormat 0x%x (only NV12/P010 2-plane YUV)\n",
                vk_format);
        return NULL;
    }

    pl_gpu gpu = vk->vk->gpu;
    pl_fmt fmt = pl_find_fourcc(gpu, fourcc);
    if (!fmt || fmt->num_planes != 2) {
        fprintf(stderr,
                "[placebo:ERROR] engine_pl_upload_sw_frame: "
                "no 2-plane GPU format for fourcc 0x%08x\n",
                fourcc);
        return NULL;
    }

    /* Fresh texture per frame (cf. the per-frame wrap in the Tier-0 path):
     * pl_tex_recreate would need a persistent pl_tex slot, which this API
     * deliberately does not keep — the caller destroys the returned wrapper
     * after rendering, exactly like the wrapped input image. */
    struct pl_tex_params params = {
        .w             = width,
        .h             = height,
        .format        = fmt,
        .sampleable    = true,
        .host_writable = true,
    };

    pl_tex tex = pl_tex_create(gpu, &params);
    if (!tex || !tex->planes[0] || !tex->planes[1]) {
        fprintf(stderr,
                "[placebo:ERROR] pl_tex_create for %dx%d upload failed\n",
                width, height);
        if (tex)
            pl_tex_destroy(gpu, &tex);
        return NULL;
    }

    /* Upload each CPU plane into its sub-plane texture. Without a callback
     * the ptr data is memcpy'd during the call, so the caller's buffers may
     * be released as soon as this function returns. rc defaults to the full
     * sub-plane (already half width+height for the UV plane); row_pitch is
     * explicit because VAAPI/D3D11/CVPixelBuffer pitches over-allocate. */
    for (int p = 0; p < 2; p++) {
        struct pl_tex_transfer_params upload = {
            .tex       = tex->planes[p],
            .row_pitch = strides[p],
            .ptr       = (void *)planes[p],
        };
        if (!pl_tex_upload(gpu, &upload)) {
            fprintf(stderr,
                    "[placebo:ERROR] pl_tex_upload of plane %d failed\n", p);
            pl_tex_destroy(gpu, &tex);
            return NULL;
        }
    }

    EnginePlTex *out = calloc(1, sizeof(EnginePlTex));
    if (!out) {
        pl_tex_destroy(gpu, &tex);
        return NULL;
    }
    out->tex = tex;
    return out;
}

/* --------------------------------------------------------------------------
 * Frame synchronisation
 * -------------------------------------------------------------------------- */

void engine_pl_tex_release(
    EnginePlVk  *vk,
    EnginePlTex *tex,
    uint32_t     vk_layout,
    uint32_t     vk_access,
    uint64_t     sem_in)
{
    if (!vk || !tex) return;

    /* libplacebo v6+ replaced pl_vulkan_release() with pl_vulkan_release_ex()
     * taking a params struct; the VkAccessFlags argument is gone and the queue
     * family to transition to is explicit (IGNORED = single-queue import, no
     * family change — matches mpv's hwdec_vulkan.c usage). */
    (void)vk_access;

    pl_vulkan_release_ex(
        vk->vk->gpu,
        pl_vulkan_release_params(
            .tex    = tex->tex,
            .layout = (VkImageLayout)vk_layout,
            .qf     = VK_QUEUE_FAMILY_IGNORED,
            .semaphore = (pl_vulkan_sem) {
                .sem   = (VkSemaphore)(uintptr_t)sem_in,
                .value = 0, /* binary semaphore */
            },
        ));
}

uint64_t engine_pl_tex_hold_for_blit(
    EnginePlVk  *vk,
    EnginePlTex *tex,
    uint64_t     sem_out)
{
    if (!vk || !tex) return 0;

    bool ok = pl_vulkan_hold_ex(
        vk->vk->gpu,
        pl_vulkan_hold_params(
            .tex    = tex->tex,
            .layout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            .qf     = VK_QUEUE_FAMILY_IGNORED,
            .semaphore = (pl_vulkan_sem) {
                .sem   = (VkSemaphore)(uintptr_t)sem_out,
                .value = 0, /* binary semaphore */
            },
        ));

    if (!ok) {
        fprintf(stderr,
                "[placebo:ERROR] pl_vulkan_hold (TRANSFER_SRC) failed\n");
        return 0;
    }

    VkFormat           fmt;
    VkImageUsageFlags  usage;
    VkImage img = pl_vulkan_unwrap(vk->vk->gpu, tex->tex, &fmt, &usage);
    return (uint64_t)(uintptr_t)img;
}

/* --------------------------------------------------------------------------
 * Rendering
 *
 * Colour-space mapping follows mpv's reference implementation in
 * video/mp_image.c (color_metadata_from_av_frame) and
 * video/out/vo_gpu_next.c (map_frame):
 *
 *   repr.sys    = pl_system_from_av(colorspace)
 *   repr.levels = pl_levels_from_av(color_range)
 *   color.primaries = pl_primaries_from_av(color_primaries)
 *   color.transfer  = pl_transfer_from_av(color_trc)
 *   chroma location = pl_chroma_from_av(chroma_location)
 *
 * HDR metadata follows libplacebo v7 pl_map_hdr_metadata()
 * (utils/libav_internal.h):
 *   hdr.max_luma / hdr.min_luma = mastering display max/min luminance
 *   hdr.max_cll  / hdr.max_fall = content light levels (MaxCLL/MaxFALL)
 * with the same sanity check (max_luma < 5.0 || min_luma >= max_luma → 0).
 * Values are ABSOLUTE cd/m²; there is no longer a v3-style SDR-relative
 * sig_peak/sig_avg, and max_cll is explicitly ignored by libplacebo for
 * tone-mapping (kept as informational metadata only).
 * -------------------------------------------------------------------------- */

bool engine_pl_render_image(
    EnginePlRenderer *rr,
    EnginePlVk       *vk,
    EnginePlTex      *src,
    int               src_width,
    int               src_height,
    int               color_primaries,
    int               color_trc,
    int               colorspace,
    int               color_range,
    int               chroma_location,
    float             hdr_max_luma,
    float             hdr_min_luma,
    float             hdr_max_cll,
    float             hdr_max_fall,
    EnginePlTex      *dst,
    bool              hdr_tonemapping,
    bool              deband)
{
    if (!rr || !vk || !src || !dst) return false;

    /* ── Input frame ───────────────────────────────────────────────────── */
    struct pl_frame image;
    memset(&image, 0, sizeof(image));

    image.num_planes           = 1;
    image.planes[0].texture    = src->tex;
    /* NV12 wrapped as a multi-plane texture: Y=comp0, Cb=comp1, Cr=comp2 */
    image.planes[0].components           = 3;
    image.planes[0].component_mapping[0] = 0;  /* Y  */
    image.planes[0].component_mapping[1] = 1;  /* Cb */
    image.planes[0].component_mapping[2] = 2;  /* Cr */
    image.planes[0].component_mapping[3] = -1;

    /*
     * Colour system and range — use libplacebo's own AV→PL converters so we
     * match the exact same mapping that mpv uses (no hand-rolled switch tables).
     */
    image.repr.sys    = pl_system_from_av((enum AVColorSpace)colorspace);
    image.repr.levels = pl_levels_from_av((enum AVColorRange)color_range);

    image.color.primaries = pl_primaries_from_av(
                                (enum AVColorPrimaries)color_primaries);
    image.color.transfer  = pl_transfer_from_av(
                                (enum AVColorTransferCharacteristic)color_trc);

    /*
     * HDR static metadata — fill pl_color_space.hdr.
     *
     * libplacebo v5+ encodes HDR brightness in pl_hdr_metadata as ABSOLUTE
     * cd/m² (min_luma/max_luma/max_cll/max_fall); the v3 flat sig_peak/sig_avg
     * fields (relative to PL_COLOR_SDR_WHITE) no longer exist. The ABI's
     * hdr_min_luma parameter, previously reserved, is now live.
     *
     * This mirrors libplacebo v7's own pl_map_hdr_metadata() in
     * utils/libav_internal.h:
     *
     *   1. max_luma/min_luma = mastering-display max/min luminance (cd/m²)
     *   2. sanity check (mirrors the reference exactly):
     *      "if (max_luma < 5.0 || min_luma >= max_luma) max_luma = min_luma = 0"
     *   3. max_cll/max_fall = content light levels (informational only;
     *      libplacebo ignores them for tone-mapping).
     *
     * Do not "improve" this — the priority and sanity check match the
     * reference implementation deliberately. Only run this for HDR transfers;
     * non-HDR content is left zeroed (memset above) so libplacebo's
     * tone-mapping logic is never triggered for SDR.
     */
    if (pl_color_transfer_is_hdr(image.color.transfer)) {
        float max_luma = hdr_max_luma;
        float min_luma = hdr_min_luma;

        if (max_luma < 5.0f || (min_luma > 0.0f && min_luma >= max_luma))
            max_luma = min_luma = 0.0f;

        image.color.hdr.max_luma = max_luma;
        image.color.hdr.min_luma = min_luma;
        image.color.hdr.max_cll  = hdr_max_cll;
        image.color.hdr.max_fall = hdr_max_fall;
    }

    /*
     * Chroma location — mpv calls pl_frame_set_chroma_location(frame, loc)
     * after plane setup, using the per-frame chroma location from the decoder.
     * BT.601 content is AVCHROMA_LOC_LEFT (1, MPEG convention); BT.709 is
     * usually AVCHROMA_LOC_CENTER (2).  We pass the raw AVChromaLocation
     * value and let libplacebo convert it correctly.
     */
    pl_frame_set_chroma_location(&image,
        pl_chroma_from_av((enum AVChromaLocation)chroma_location));

    /* Fill crop from src dimensions */
    image.crop.x0 = 0.0f;
    image.crop.y0 = 0.0f;
    image.crop.x1 = (float)src_width;
    image.crop.y1 = (float)src_height;

    /* ── Output frame ──────────────────────────────────────────────────── */
    struct pl_frame target;
    memset(&target, 0, sizeof(target));

    target.num_planes                     = 1;
    target.planes[0].texture              = dst->tex;
    target.planes[0].components           = 4;
    target.planes[0].component_mapping[0] = 0;  /* R */
    target.planes[0].component_mapping[1] = 1;  /* G */
    target.planes[0].component_mapping[2] = 2;  /* B */
    target.planes[0].component_mapping[3] = 3;  /* A */
    target.repr  = pl_color_repr_rgb;
    target.color = pl_color_space_srgb;

    int dst_w = dst->tex->params.w;
    int dst_h = dst->tex->params.h;
    target.crop.x0 = 0.0f;
    target.crop.y0 = 0.0f;
    target.crop.x1 = (float)dst_w;
    target.crop.y1 = (float)dst_h;

    /* ── Render params ─────────────────────────────────────────────────── */
    struct pl_render_params params = pl_render_default_params;
    if (!hdr_tonemapping) {
        params.color_map_params = NULL;
    }
    if (!deband) {
        params.deband_params = NULL;
    }

    bool ok = pl_render_image(rr->rr, &image, &target, &params);
    if (!ok) {
        fprintf(stderr, "[placebo:ERROR] pl_render_image failed\n");
    }
    return ok;
}
