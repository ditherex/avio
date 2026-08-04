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
#include <libplacebo/context.h>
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
    struct pl_context *ctx;
};

struct EnginePlVk {
    const struct pl_vulkan *vk;
    struct EnginePlCtx     *pl_ctx; /* borrowed; NOT owned */
};

struct EnginePlRenderer {
    struct pl_renderer *rr;
};

struct EnginePlTex {
    const struct pl_tex *tex;
};

/* --------------------------------------------------------------------------
 * Context
 * -------------------------------------------------------------------------- */

EnginePlCtx *engine_pl_ctx_create(void)
{
    EnginePlCtx *ctx = calloc(1, sizeof(EnginePlCtx));
    if (!ctx) return NULL;

    struct pl_context_params params = {
        .log_cb    = engine_pl_log_cb,
        .log_level = PL_LOG_DEBUG,
    };
    ctx->ctx = pl_context_create(PL_API_VER, &params);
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
    pl_context_destroy(&ctx->ctx);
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

    const struct pl_vulkan *vk = pl_vulkan_import(pl_ctx->ctx, &params);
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

    struct pl_renderer *rr = pl_renderer_create(pl_ctx->ctx, vk->vk->gpu);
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

    const struct pl_tex *tex = pl_vulkan_wrap(vk->vk->gpu, &params);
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
    const struct pl_fmt *fmt = pl_find_fmt(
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

    const struct pl_tex *tex = pl_tex_create(vk->vk->gpu, &params);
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
    pl_vulkan_release(
        vk->vk->gpu,
        tex->tex,
        (VkImageLayout)vk_layout,
        (VkAccessFlags)vk_access,
        (VkSemaphore)(uintptr_t)sem_in);
}

uint64_t engine_pl_tex_hold_for_blit(
    EnginePlVk  *vk,
    EnginePlTex *tex,
    uint64_t     sem_out)
{
    if (!vk || !tex) return 0;

    bool ok = pl_vulkan_hold(
        vk->vk->gpu,
        tex->tex,
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_ACCESS_TRANSFER_READ_BIT,
        (VkSemaphore)(uintptr_t)sem_out);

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
 *   sig_peak/sig_avg filled from MaxCLL/MaxFALL + mastering display metadata,
 *     where mastering max_luminance overrides MaxCLL when both are present
 *     (matches libplacebo v3 pl_frame_from_avframe, libav_internal.h:505-520)
 *   sig_peak/sig_avg explicitly zeroed for non-HDR content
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

    /* hdr_min_luma is reserved: libplacebo v3's pl_color_space has no
     * min-luma field (only sig_peak/sig_avg). It is forwarded through the
     * ABI for future libplacebo v5+ where pl_hdr_metadata.min_luma exists. */
    (void)hdr_min_luma;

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
     * HDR static metadata — fill pl_color_space.sig_peak / sig_avg.
     *
     * libplacebo v3 encodes HDR brightness as values relative to the SDR
     * reference white (PL_COLOR_SDR_WHITE = 203 nits).
     *
     * This mirrors libplacebo's own pl_frame_from_avframe() logic in
     * libav_internal.h (lines ~505-520):
     *
     *   1. sig_peak = clm->MaxCLL / PL_COLOR_SDR_WHITE   (content light)
     *      sig_avg  = clm->MaxFALL / PL_COLOR_SDR_WHITE
     *   2. mastering-display peak luminance OVERRIDES MaxCLL when both are
     *      present — libav_internal.h:512-516:
     *      "This overrides the CLL values above, if both are present"
     *      sig_peak = av_q2d(mdm->max_luminance) / PL_COLOR_SDR_WHITE
     *   3. sanity check: sig_peak < 1.0 || > 50.0 → 0.0
     *
     * The priority in step 2 is deliberate and matches the reference
     * implementation exactly; do not "improve" it back to preferring MaxCLL.
     *
     * Only run this for HDR transfers; non-HDR content is explicitly zeroed
     * below so libplacebo's tone-mapping logic is never triggered for SDR.
     */
    if (pl_color_transfer_is_hdr(image.color.transfer)) {
        float sig_peak = 0.0f, sig_avg = 0.0f;

        /* 1. Content light levels (MaxCLL / MaxFALL). */
        if (hdr_max_cll > 0.0f) {
            sig_peak = hdr_max_cll / PL_COLOR_SDR_WHITE;
            sig_avg  = (hdr_max_fall > 0.0f)
                       ? hdr_max_fall / PL_COLOR_SDR_WHITE
                       : 0.0f;
        }

        /* 2. Mastering-display peak luminance overrides MaxCLL, matching
         *    libplacebo v3 pl_frame_from_avframe() priority. */
        if (hdr_max_luma > 0.0f)
            sig_peak = hdr_max_luma / PL_COLOR_SDR_WHITE;

        /* 3. libplacebo rejects out-of-range peaks. */
        if (sig_peak < 1.0f || sig_peak > 50.0f)
            sig_peak = 0.0f;

        image.color.sig_peak = sig_peak;
        image.color.sig_avg  = sig_avg;
    } else {
        /* Non-HDR content: zero explicitly (mpv does the same for non-HDR
         * frames, mp_image.c). Do not rely solely on the memset above. */
        image.color.sig_peak = 0.0f;
        image.color.sig_avg  = 0.0f;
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
