//! Negotiation: which pixel format wins (`get_format` arms, offer scan,
//! HW-format fail-closed gate, callback map). Split out of
//! `decoder/mod.rs` verbatim — mpv refs live in the section comments.

#[cfg(feature = "ffmpeg")]
use super::GetFormatCtx;
#[cfg(feature = "ffmpeg")]
use std::sync::atomic::AtomicBool;
#[cfg(feature = "ffmpeg")]
use std::sync::Arc;
#[cfg(feature = "ffmpeg")]
use crate::{DecodeError, HwAccelKind};
#[cfg(feature = "ffmpeg")]
use super::{
    d3d11_needs_shader_resource, d3d11_pool_size, hw_frames_pool_size, D3D11_MAX_EMBEDDER_HELD,
    D3D11_OUTPUT_QUEUE_DEPTH, D3D11_RENDER_QUEUE_DEPTH,
};

// ── get_format callback ───────────────────────────────────────────────────────

/// Called by FFmpeg when the decoder needs to choose a pixel format for its
/// output frames.
///
/// Modelled on `vd_lavc.c:get_format_hwdec` + `init_generic_hwaccel`:
///   1. Walk `pix_fmts` looking for `AV_PIX_FMT_VAAPI`.
///   2. If found, call `avcodec_get_hw_frames_parameters` to ask FFmpeg for
///      the required pool size, then `av_hwframe_ctx_init` to allocate surfaces.
///   3. Set `avctx->hw_frames_ctx` and return `AV_PIX_FMT_VAAPI`.
///   4. If VAAPI is not offered, fall back to `avcodec_default_get_format`.
#[cfg(feature = "ffmpeg")]
pub(crate) unsafe extern "C" fn get_format_vaapi(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    // Walk the offered format list.
    let mut p = pix_fmts;
    while unsafe { *p } != AVPixelFormat::AV_PIX_FMT_NONE {
        if unsafe { *p } == AVPixelFormat::AV_PIX_FMT_VAAPI {
            let avctx_r = unsafe { &mut *avctx };

            // Recover the hw_device_ctx pointer stored in opaque.
            if !avctx_r.opaque.is_null() {
                let gfc = unsafe { &*(avctx_r.opaque as *const GetFormatCtx) };

                if !gfc.hw_device_ctx.is_null() {
                    let mut frames_ctx: *mut AVBufferRef = std::ptr::null_mut();

                    // Ask libavcodec how many surfaces the codec needs.
                    let ret = unsafe {
                        avcodec_get_hw_frames_parameters(
                            avctx,
                            gfc.hw_device_ctx,
                            AVPixelFormat::AV_PIX_FMT_VAAPI,
                            &mut frames_ctx,
                        )
                    };

                    if ret >= 0 && !frames_ctx.is_null() {
                        // Add extra surfaces for the pipeline (render + present).
                        // Mirrors mpv's hwdec_get_extra_frames() logic.
                        let fctx = unsafe { &mut *((*frames_ctx).data as *mut AVHWFramesContext) };
                        if fctx.initial_pool_size > 0 {
                            fctx.initial_pool_size += 5; // HWDEC_EXTRA_FRAMES equivalent
                        }

                        let init_ret = unsafe { av_hwframe_ctx_init(frames_ctx) };
                        if init_ret >= 0 {
                            // Transfer ownership to avctx (avctx->hw_frames_ctx starts null).
                            avctx_r.hw_frames_ctx = frames_ctx;
                            tracing::debug!(
                                pool_size = fctx.initial_pool_size,
                                "VAAPI hw_frames_ctx initialised"
                            );
                            return AVPixelFormat::AV_PIX_FMT_VAAPI;
                        } else {
                            tracing::warn!(ret = init_ret, "av_hwframe_ctx_init failed");
                            unsafe { av_buffer_unref(&mut frames_ctx) };
                        }
                    } else {
                        tracing::warn!(
                            ret,
                            "avcodec_get_hw_frames_parameters failed, returning VAAPI anyway"
                        );
                        // Still return VAAPI; some drivers handle pool allocation
                        // internally without needing hw_frames_ctx.
                        return AVPixelFormat::AV_PIX_FMT_VAAPI;
                    }
                }
            }
            return AVPixelFormat::AV_PIX_FMT_VAAPI;
        }
        p = unsafe { p.add(1) };
    }

    // VAAPI not offered; fall back to FFmpeg's default software selection.
    tracing::debug!("VAAPI not offered by decoder; falling back to software");
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// Called by FFmpeg when a D3D11VA decoder needs its output format.
///
/// Modelled on mpv `vd_lavc.c:get_format_hwdec` + `init_generic_hwaccel`
/// (`:953-1088`) restricted to `AV_PIX_FMT_D3D11`:
///   1. Linear scan of `pix_fmts` for `AV_PIX_FMT_D3D11` (`:1075-1082`).
///   2. `avcodec_get_hw_frames_parameters` → pool formula
///      ([`d3d11_pool_size`]: codec + channel + render + output + held,
///      floored at 6; 0 means dynamic, left alone) → refine `BindFlags |= SHADER_RESOURCE` unless
///      `sw_format == YUV420P` (mpv `video/d3d.c:144-156`) →
///      `av_hwframe_ctx_init`.
///   3. Success → return `AV_PIX_FMT_D3D11`. Any failure → record
///      `hwdec_failed` and fall back to `avcodec_default_get_format`
///      (software). The fallback is LOUD (warn log + flag readable via
///      [`VideoDecoder::hwdec_failed`]), never silent — the flag feeds the
///      Tier-1 prober (docs/14 steps 3–4).
#[cfg(feature = "ffmpeg")]
unsafe extern "C" fn get_format_d3d11(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    // Resolve the failure flag first so every exit path can record.
    // mpv resets `hwdec_failed` at each `get_format` entry (`:1071-1072`).
    let failed_flag: *const AtomicBool = if !avctx.is_null() {
        let opaque = unsafe { (*avctx).opaque };
        if opaque.is_null() {
            std::ptr::null()
        } else {
            &unsafe { &*(opaque as *const GetFormatCtx) }.hwdec_failed
        }
    } else {
        std::ptr::null()
    };
    let set_failed = |v: bool| {
        if !failed_flag.is_null() {
            unsafe { &*failed_flag }.store(v, std::sync::atomic::Ordering::SeqCst);
        }
    };
    set_failed(false);

    // Linear scan for the offered D3D11 format (mpv `:1075-1082`).
    let mut offered = false;
    let mut p = pix_fmts;
    while unsafe { *p } != AVPixelFormat::AV_PIX_FMT_NONE {
        if unsafe { *p } == AVPixelFormat::AV_PIX_FMT_D3D11 {
            offered = true;
            // SAFETY: `avctx` is the live codec context FFmpeg called us with.
            match unsafe { setup_d3d11_frames(avctx) } {
                Ok(()) => return AVPixelFormat::AV_PIX_FMT_D3D11,
                Err(msg) => {
                    tracing::warn!(
                        msg,
                        "D3D11VA frames-context setup failed; falling back to software"
                    );
                    break;
                }
            }
        }
        p = unsafe { p.add(1) };
    }

    // `select == NONE` in mpv (`:1085-1086`): record `hwdec_failed`. Loud, not
    // silent: warn + flag, so a missing D3D11 offer (wrong driver, missing
    // device) can never masquerade as working hardware decode.
    set_failed(true);
    if offered {
        tracing::warn!("D3D11 offered but unusable; software fallback (hwdec_failed)");
    } else {
        tracing::warn!("AV_PIX_FMT_D3D11 not offered by decoder; software fallback (hwdec_failed)");
    }
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// Set up `avctx->hw_frames_ctx` for D3D11VA decode (mpv `init_generic_hwaccel`,
/// `vd_lavc.c:975-1050`, D3D11VA path).
///
/// On success the frames context is initialised, owned by `avctx`, and the
/// pool is sized for decoder reference frames plus frames in flight; returns
/// `Err` (with `frames_ctx` already released) on any failure.
#[cfg(feature = "ffmpeg")]
unsafe fn setup_d3d11_frames(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
) -> Result<(), &'static str> {
    use crate::hw_accel::{AvD3D11VAFramesContext, D3D11_BIND_SHADER_RESOURCE_U32};
    use ffmpeg_sys_next::*;

    // SAFETY: called only from `get_format_d3d11` with FFmpeg's live `avctx`.
    let avctx_r = unsafe { &mut *avctx };
    if avctx_r.opaque.is_null() {
        return Err("GetFormatCtx missing (opaque is null)");
    }
    let gfc = unsafe { &*(avctx_r.opaque as *const GetFormatCtx) };
    if gfc.hw_device_ctx.is_null() {
        return Err("hw device context is null");
    }

    let mut frames_ctx: *mut AVBufferRef = std::ptr::null_mut();
    let ret = unsafe {
        avcodec_get_hw_frames_parameters(
            avctx,
            gfc.hw_device_ctx,
            AVPixelFormat::AV_PIX_FMT_D3D11,
            &mut frames_ctx,
        )
    };
    if ret < 0 || frames_ctx.is_null() {
        return Err("avcodec_get_hw_frames_parameters(D3D11) failed");
    }

    // SAFETY: `frames_ctx` is a freshly allocated frames context owned by us
    // until it is handed to `avctx` (or released on error) below.
    unsafe {
        let fctx = &mut *((*frames_ctx).data as *mut AVHWFramesContext);

        // Pool formula (Blocker A): holding a frame pins a decoder surface
        // until release, so size for decoder refs + output queue + held
        // frames, or the decoder starves while the embedder holds frames.
        if fctx.initial_pool_size > 0 {
            let pool = d3d11_pool_size(
                fctx.initial_pool_size as u32,
                D3D11_OUTPUT_QUEUE_DEPTH,
                D3D11_RENDER_QUEUE_DEPTH,
                D3D11_MAX_EMBEDDER_HELD,
            );
            fctx.initial_pool_size = pool as i32;
        }

        // Refine (mpv `video/d3d.c:144-156`): yuv420p means
        // `DXGI_FORMAT_420_OPAQUE`, which has no shader support — every other
        // `sw_format` needs `BIND_SHADER_RESOURCE` or import fails closed.
        if fctx.format == AVPixelFormat::AV_PIX_FMT_D3D11
            && d3d11_needs_shader_resource(fctx.sw_format as i32)
        {
            if fctx.hwctx.is_null() {
                av_buffer_unref(&mut frames_ctx);
                return Err("frames hwctx is null before BindFlags refine");
            }
            let d3d = &mut *(fctx.hwctx as *mut AvD3D11VAFramesContext);
            d3d.bind_flags |= D3D11_BIND_SHADER_RESOURCE_U32;
            tracing::debug!(bind_flags = d3d.bind_flags, "refined D3D11VA BindFlags");
        }

        let init_ret = av_hwframe_ctx_init(frames_ctx);
        if init_ret < 0 {
            av_buffer_unref(&mut frames_ctx);
            return Err("av_hwframe_ctx_init(D3D11) failed");
        }

        // Transfer ownership to avctx (`hw_frames_ctx` starts null).
        avctx_r.hw_frames_ctx = frames_ctx;
        tracing::debug!(
            pool_size = fctx.initial_pool_size,
            "D3D11VA hw_frames_ctx initialised"
        );
        Ok(())
    }
}

// ── Shared negotiation helpers (CUDA + VideoToolbox arms) ───────────────────
//
// mpv negotiates every hwaccel through one `get_format_hwdec` scan
// (`vd_lavc.c:1052-1089`) plus one `init_generic_hwaccel`
// (`vd_lavc.c:975-1050`). The VAAPI and D3D11VA arms above predate this
// shape; the CUDA and VideoToolbox arms below share it exactly: pure offer
// scan, generic frames-context setup (no per-hwctx refine — mpv registers
// none for CUDA/VideoToolbox), loud fallback via `hwdec_failed`.

/// True when `wanted` appears in the `get_format` offer list.
///
/// Pure walk to `AV_PIX_FMT_NONE` (mpv `vd_lavc.c:1075-1082` scan shape). A
/// null list reads as "not offered", never as a trap. Headless-testable:
/// every negotiation arm gates on this before touching device state.
#[cfg(feature = "ffmpeg")]
pub(crate) fn offer_contains(
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
    wanted: ffmpeg_sys_next::AVPixelFormat,
) -> bool {
    if pix_fmts.is_null() {
        return false;
    }
    // SAFETY: FFmpeg guarantees a `AV_PIX_FMT_NONE`-terminated list; the
    // caller guarantees it outlives this scan. Reads only.
    unsafe {
        let mut p = pix_fmts;
        while *p != ffmpeg_sys_next::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == wanted {
                return true;
            }
            p = p.add(1);
        }
    }
    false
}

/// Read the `hwdec_failed` flag slot through `avctx->opaque`.
///
/// Returns null when the context or its `GetFormatCtx` is missing; the
/// setter below stores nothing then (the fallback path still warns).
#[cfg(feature = "ffmpeg")]
fn hwdec_failed_slot(avctx: *mut ffmpeg_sys_next::AVCodecContext) -> *const AtomicBool {
    if avctx.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `opaque` is either null or a live `GetFormatCtx` (pinned by
    // `VideoDecoder` for the codec lifetime). Reads only.
    unsafe {
        let opaque = (*avctx).opaque;
        if opaque.is_null() {
            std::ptr::null()
        } else {
            &(*(opaque as *const GetFormatCtx)).hwdec_failed
        }
    }
}

/// Record a negotiation outcome in the `hwdec_failed` slot, if reachable.
#[cfg(feature = "ffmpeg")]
fn set_hwdec_failed(avctx: *mut ffmpeg_sys_next::AVCodecContext, failed: bool) {
    let slot = hwdec_failed_slot(avctx);
    if !slot.is_null() {
        // SAFETY: non-null means a live `AtomicBool` (see above).
        unsafe { &*slot }.store(failed, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Set up `avctx->hw_frames_ctx` for a generic hwaccel format (CUDA,
/// VideoToolbox): the mpv `init_generic_hwaccel` (`vd_lavc.c:975-1050`)
/// shape with no per-hwctx refine step.
///
/// On success the frames context is initialised, owned by `avctx`, with the
/// shared pool formula ([`hw_frames_pool_size`]); returns `Err` (with
/// `frames_ctx` already released) on any failure.
#[cfg(feature = "ffmpeg")]
unsafe fn setup_generic_hw_frames(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    hw_fmt: ffmpeg_sys_next::AVPixelFormat,
) -> Result<(), &'static str> {
    use ffmpeg_sys_next::*;

    // SAFETY: called only from the `get_format_*` arms with FFmpeg's live
    // `avctx`. Every pointer is null-checked before dereference.
    unsafe {
        if avctx.is_null() {
            return Err("avctx is null");
        }
        let avctx_r = &mut *avctx;
        if avctx_r.opaque.is_null() {
            return Err("GetFormatCtx missing (opaque is null)");
        }
        let gfc = &*(avctx_r.opaque as *const GetFormatCtx);
        if gfc.hw_device_ctx.is_null() {
            return Err("hw device context is null");
        }

        let mut frames_ctx: *mut AVBufferRef = std::ptr::null_mut();
        let ret =
            avcodec_get_hw_frames_parameters(avctx, gfc.hw_device_ctx, hw_fmt, &mut frames_ctx);
        if ret < 0 || frames_ctx.is_null() {
            return Err("avcodec_get_hw_frames_parameters failed");
        }

        let fctx = &mut *((*frames_ctx).data as *mut AVHWFramesContext);
        if fctx.initial_pool_size > 0 {
            let pool = hw_frames_pool_size(
                fctx.initial_pool_size as u32,
                D3D11_OUTPUT_QUEUE_DEPTH,
                D3D11_RENDER_QUEUE_DEPTH,
                D3D11_MAX_EMBEDDER_HELD,
            );
            fctx.initial_pool_size = pool as i32;
        }

        let init_ret = av_hwframe_ctx_init(frames_ctx);
        if init_ret < 0 {
            av_buffer_unref(&mut frames_ctx);
            return Err("av_hwframe_ctx_init failed");
        }

        // Transfer ownership to avctx (`hw_frames_ctx` starts null).
        avctx_r.hw_frames_ctx = frames_ctx;
        tracing::debug!(
            pool_size = fctx.initial_pool_size,
            "hw_frames_ctx initialised"
        );
        Ok(())
    }
}

/// Called by FFmpeg when a CUDA/NVDEC decoder needs its output format.
///
/// Same contract as [`get_format_d3d11`] for `AV_PIX_FMT_CUDA`: scan, set
/// up, return the HW format on success, else record `hwdec_failed` and fall
/// back LOUD to `avcodec_default_get_format`. mpv oracle:
/// `vd_lavc.c:get_format_hwdec` + `init_generic_hwaccel`.
#[cfg(feature = "ffmpeg")]
pub(crate) unsafe extern "C" fn get_format_cuda(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    // mpv resets `hwdec_failed` at each `get_format` entry (`:1071-1072`).
    set_hwdec_failed(avctx, false);

    let offered = offer_contains(pix_fmts, AVPixelFormat::AV_PIX_FMT_CUDA);
    if offered {
        // SAFETY: `avctx` is the live codec context FFmpeg called us with.
        match unsafe { setup_generic_hw_frames(avctx, AVPixelFormat::AV_PIX_FMT_CUDA) } {
            Ok(()) => return AVPixelFormat::AV_PIX_FMT_CUDA,
            Err(msg) => {
                tracing::warn!(
                    msg,
                    "CUDA frames-context setup failed; falling back to software"
                );
            }
        }
    }

    set_hwdec_failed(avctx, true);
    if offered {
        tracing::warn!("CUDA offered but unusable; software fallback (hwdec_failed)");
    } else {
        tracing::warn!("AV_PIX_FMT_CUDA not offered by decoder; software fallback (hwdec_failed)");
    }
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// Called by FFmpeg when a VideoToolbox decoder needs its output format.
///
/// Same contract as [`get_format_cuda`] for `AV_PIX_FMT_VIDEOTOOLBOX`.
#[cfg(feature = "ffmpeg")]
unsafe extern "C" fn get_format_videotoolbox(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    set_hwdec_failed(avctx, false);

    let offered = offer_contains(pix_fmts, AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX);
    if offered {
        // SAFETY: `avctx` is the live codec context FFmpeg called us with.
        match unsafe { setup_generic_hw_frames(avctx, AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX) } {
            Ok(()) => return AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX,
            Err(msg) => {
                tracing::warn!(
                    msg,
                    "VideoToolbox frames-context setup failed; falling back to software"
                );
            }
        }
    }

    set_hwdec_failed(avctx, true);
    if offered {
        tracing::warn!("VideoToolbox offered but unusable; software fallback (hwdec_failed)");
    } else {
        tracing::warn!(
            "AV_PIX_FMT_VIDEOTOOLBOX not offered by decoder; software fallback (hwdec_failed)"
        );
    }
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// Called by FFmpeg when a MediaCodec decoder needs its output format
/// (Android Phase 7 decode-shape slice).
///
/// Same contract as [`get_format_cuda`] for `AV_PIX_FMT_MEDIACODEC`
/// (`libavutil/pixfmt.h:316`): scan, set up, return the HW format on success,
/// else record `hwdec_failed` and fall back LOUD to
/// `avcodec_default_get_format`. mpv oracle: `vd_lavc.c:get_format_hwdec` +
/// `init_generic_hwaccel`, with the autoprobe contrast that direct
/// `mediacodec` is `HWDEC_FLAG_AUTO` but NOT whitelisted (`vd_lavc.c:280`)
/// while `mediacodec-copy` is (`:289`) — the copy/readback variant is the
/// `--hwdec=auto`-eligible one, which is why the probe order below leads
/// with readback (Tier-1-readback-first, docs/31 §2a).
///
/// No NDK calls here: the setup path is the generic FFmpeg frames-context
/// sequence (mpv registers no per-hwctx refine for MediaCodec). On this box
/// the device gate in [`HwDeviceCtx::create`][crate::hw_accel::HwDeviceCtx]
/// fails closed first (no app surface), so the offered-without-device test
/// below pins the loud fallback, never a silent one.
#[cfg(feature = "ffmpeg")]
pub(crate) unsafe extern "C" fn get_format_mediacodec(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    set_hwdec_failed(avctx, false);

    let offered = offer_contains(pix_fmts, AVPixelFormat::AV_PIX_FMT_MEDIACODEC);
    if offered {
        // SAFETY: `avctx` is the live codec context FFmpeg called us with.
        match unsafe { setup_generic_hw_frames(avctx, AVPixelFormat::AV_PIX_FMT_MEDIACODEC) } {
            Ok(()) => return AVPixelFormat::AV_PIX_FMT_MEDIACODEC,
            Err(msg) => {
                tracing::warn!(
                    msg,
                    "MediaCodec frames-context setup failed; falling back to software"
                );
            }
        }
    }

    set_hwdec_failed(avctx, true);
    if offered {
        tracing::warn!("MediaCodec offered but unusable; software fallback (hwdec_failed)");
    } else {
        tracing::warn!(
            "AV_PIX_FMT_MEDIACODEC not offered by decoder; software fallback (hwdec_failed)"
        );
    }
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// Called by FFmpeg when a VDPAU decoder needs its output format
/// (VDPAU readback-first arm).
///
/// Same contract as [`get_format_cuda`] for `AV_PIX_FMT_VDPAU`
/// (`libavutil/pixfmt.h:194`): scan, set up, return the HW format on success,
/// else record `hwdec_failed` and fall back LOUD to
/// `avcodec_default_get_format`. mpv oracle: `vd_lavc.c:get_format_hwdec` +
/// `init_generic_hwaccel`, with the autoprobe contrast that direct `vdpau`
/// is `HWDEC_FLAG_AUTO` but NOT whitelisted (`vd_lavc.c:278`) while
/// `vdpau-copy` is (`:287`) — the copy/readback variant is the
/// `--hwdec=auto`-eligible one, which is why the probe order below leads
/// with readback (readback-first verdict, docs/04-decisions.md 2026-10-13
/// VDPAU entry).
///
/// No VDPAU or X11 calls here: the setup path is the generic FFmpeg
/// frames-context sequence (mpv registers no per-hwctx refine for VDPAU;
/// `AVHWFramesContext.hwctx` is unused for VDPAU,
/// `libavutil/hwcontext_vdpau.h:41`). On this box the device gate in
/// [`HwDeviceCtx::create`][crate::hw_accel::HwDeviceCtx] fails closed first
/// (no X11 display), so the offered-without-device test below pins the loud
/// fallback, never a silent one.
#[cfg(feature = "ffmpeg")]
pub(crate) unsafe extern "C" fn get_format_vdpau(
    avctx: *mut ffmpeg_sys_next::AVCodecContext,
    pix_fmts: *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    use ffmpeg_sys_next::*;

    set_hwdec_failed(avctx, false);

    let offered = offer_contains(pix_fmts, AVPixelFormat::AV_PIX_FMT_VDPAU);
    if offered {
        // SAFETY: `avctx` is the live codec context FFmpeg called us with.
        match unsafe { setup_generic_hw_frames(avctx, AVPixelFormat::AV_PIX_FMT_VDPAU) } {
            Ok(()) => return AVPixelFormat::AV_PIX_FMT_VDPAU,
            Err(msg) => {
                tracing::warn!(
                    msg,
                    "VDPAU frames-context setup failed; falling back to software"
                );
            }
        }
    }

    set_hwdec_failed(avctx, true);
    if offered {
        tracing::warn!("VDPAU offered but unusable; software fallback (hwdec_failed)");
    } else {
        tracing::warn!("AV_PIX_FMT_VDPAU not offered by decoder; software fallback (hwdec_failed)");
    }
    unsafe { avcodec_default_get_format(avctx, pix_fmts) }
}

/// The `get_format` callback for an [`HwAccelKind`].
///
/// Headless-pinned: decoding on real hardware needs a GPU, but this mapping
/// is pure. A new HW kind must extend this match or decode silently falls
/// back to software (no error, no crash).
#[cfg(feature = "ffmpeg")]
pub(crate) fn get_format_callback_for(
    hw_kind: HwAccelKind,
) -> unsafe extern "C" fn(
    *mut ffmpeg_sys_next::AVCodecContext,
    *const ffmpeg_sys_next::AVPixelFormat,
) -> ffmpeg_sys_next::AVPixelFormat {
    match hw_kind {
        HwAccelKind::D3d11va => get_format_d3d11,
        HwAccelKind::Nvdec => get_format_cuda,
        HwAccelKind::VideoToolbox => get_format_videotoolbox,
        HwAccelKind::MediaCodec => get_format_mediacodec,
        HwAccelKind::Vdpau => get_format_vdpau,
        HwAccelKind::Vaapi | HwAccelKind::Software => get_format_vaapi,
    }
}

// ── Hardware-format gate ──────────────────────────────────────────────────────
//
// True when `fmt` carries FFmpeg's `AV_PIX_FMT_FLAG_HWACCEL` descriptor flag.
// `extract_surface_handle` rejects flagged formats no arm claimed, so device
// memory never reaches the software plane reader. Negative or undescribed
// formats read as not-hardware (the tail error below names them).

/// Report whether a numeric pixel format is a hardware format.
#[cfg(feature = "ffmpeg")]
pub(crate) fn hwaccel_format_flagged(fmt: i32) -> bool {
    if fmt < 0 {
        return false;
    }
    // SAFETY: `av_pix_fmt_desc_get` only reads the static descriptor table
    // (null for unknown ids). The transmute restores the enum spelling the
    // binding expects; out-of-range ids yield null, never a trap.
    unsafe {
        let desc = ffmpeg_sys_next::av_pix_fmt_desc_get(std::mem::transmute(fmt));
        if desc.is_null() {
            return false;
        }
        (*desc).flags & (ffmpeg_sys_next::AV_PIX_FMT_FLAG_HWACCEL as u64) != 0
    }
}

// ── Negotiation-arm tests (CUDA + VideoToolbox) ─────────────────────────────
// Headless: offer scans, callback mapping, and gate behavior run without a
// GPU. Only the offered-plus-working-device path needs real hardware (CUDA
// device / VideoToolbox session) and stays a box-gated proof.

/// All tests in this module need the `ffmpeg` feature (FFmpeg types).
#[cfg(all(test, feature = "ffmpeg"))]
mod negotiation_tests {
    use super::*;
    use crate::decoder::VideoDecoder;
    use crate::hw_frame::HwSurfaceHandle;
    use crate::hw_frame::ColorMetadata;
    use ffmpeg_sys_next::AVPixelFormat;

    /// Offer list ending in `AV_PIX_FMT_NONE`, as FFmpeg passes it.
    fn offered(formats: &[AVPixelFormat]) -> Vec<AVPixelFormat> {
        let mut v = formats.to_vec();
        v.push(AVPixelFormat::AV_PIX_FMT_NONE);
        v
    }

    #[test]
    fn offer_scan_matrix() {
        let cuda_only = offered(&[AVPixelFormat::AV_PIX_FMT_CUDA]);
        assert!(offer_contains(
            cuda_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));
        assert!(!offer_contains(
            cuda_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX
        ));

        // Wanted format mid-list still matches (scan walks to NONE).
        let mixed = offered(&[
            AVPixelFormat::AV_PIX_FMT_YUV420P,
            AVPixelFormat::AV_PIX_FMT_CUDA,
            AVPixelFormat::AV_PIX_FMT_NV12,
        ]);
        assert!(offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));
        assert!(!offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VAAPI
        ));

        // Empty list and null list never match, never trap.
        let empty = offered(&[]);
        assert!(!offer_contains(
            empty.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));
        assert!(!offer_contains(
            std::ptr::null(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));
    }

    #[test]
    fn callback_mapping_pins_each_hw_kind() {
        // A new HW kind must extend `get_format_callback_for` or decode
        // silently falls back to software. Function-pointer equality pins
        // the wiring without a GPU.
        fn addr(
            f: unsafe extern "C" fn(
                *mut ffmpeg_sys_next::AVCodecContext,
                *const AVPixelFormat,
            ) -> AVPixelFormat,
        ) -> usize {
            f as usize
        }
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::Nvdec)),
            addr(get_format_cuda)
        );
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::VideoToolbox)),
            addr(get_format_videotoolbox)
        );
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::D3d11va)),
            addr(get_format_d3d11)
        );
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::Vaapi)),
            addr(get_format_vaapi)
        );
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::Software)),
            addr(get_format_vaapi)
        );
    }

    /// Live `AVCodecContext` with a pinned `GetFormatCtx` whose device is
    /// null (no GPU on this box). Negotiation must fall back LOUD: software
    /// default plus `hwdec_failed`. The context carries a real codec, like
    /// production: `get_format` only ever runs inside `avcodec_open2` after
    /// the codec is assigned, and `avcodec_default_get_format` reads the
    /// codec when the offer list holds hardware formats.
    struct GateHarness {
        ctx: *mut ffmpeg_sys_next::AVCodecContext,
        gfc: Box<GetFormatCtx>,
    }

    impl GateHarness {
        fn new() -> Self {
            // SAFETY: fresh context owned by this harness; freed in Drop.
            unsafe {
                use ffmpeg_sys_next::*;
                let codec = avcodec_find_decoder(AVCodecID::AV_CODEC_ID_H264);
                assert!(!codec.is_null(), "H.264 decoder missing from linked FFmpeg");
                let ctx = avcodec_alloc_context3(codec);
                assert!(!ctx.is_null(), "avcodec_alloc_context3 failed (OOM)");
                let gfc = Box::new(GetFormatCtx {
                    hw_device_ctx: std::ptr::null_mut(),
                    hwdec_failed: AtomicBool::new(false),
                });
                (*ctx).opaque = &*gfc as *const GetFormatCtx as *mut std::ffi::c_void;
                Self { ctx, gfc }
            }
        }

        fn failed(&self) -> bool {
            self.gfc
                .hwdec_failed
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Drop for GateHarness {
        fn drop(&mut self) {
            // SAFETY: context owned by this harness; Drop runs once.
            unsafe {
                ffmpeg_sys_next::avcodec_free_context(&mut self.ctx);
            }
        }
    }

    #[test]
    fn cuda_not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_cuda(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "missing CUDA offer must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn cuda_offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_CUDA,
        ]);
        // SAFETY: live context + NONE-terminated list. `avctx` is non-null
        // so `avcodec_default_get_format` returns the first offer.
        let ret = unsafe { get_format_cuda(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "unusable CUDA device must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn videotoolbox_not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_videotoolbox(h.ctx, list.as_ptr()) };
        assert!(
            h.failed(),
            "missing VideoToolbox offer must set hwdec_failed"
        );
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn videotoolbox_offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX,
        ]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_videotoolbox(h.ctx, list.as_ptr()) };
        assert!(
            h.failed(),
            "unusable VideoToolbox device must set hwdec_failed"
        );
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn failed_slot_setter_tolerates_null_ctx() {
        // Null context records nothing and traps nothing.
        set_hwdec_failed(std::ptr::null_mut(), true);
        assert!(hwdec_failed_slot(std::ptr::null_mut()).is_null());
    }

    #[test]
    fn hwaccel_flag_marks_hw_formats_only() {
        // Claimed-by-arm formats stay flagged (the gate must not reject
        // what the arms select).
        assert!(hwaccel_format_flagged(
            AVPixelFormat::AV_PIX_FMT_CUDA as i32
        ));
        assert!(hwaccel_format_flagged(
            AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX as i32
        ));
        assert!(hwaccel_format_flagged(
            AVPixelFormat::AV_PIX_FMT_VAAPI as i32
        ));
        // Software formats pass through to the software arm.
        assert!(!hwaccel_format_flagged(
            AVPixelFormat::AV_PIX_FMT_NV12 as i32
        ));
        assert!(!hwaccel_format_flagged(
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32
        ));
        assert!(!hwaccel_format_flagged(-1));
    }

    /// Extraction gate through a real (software) decoder: unclaimed HW
    /// formats fail closed, software formats still extract. Needs the
    /// `ffmpeg` CLI for the fixture (same skip rule as the materialise
    /// tests); the gate itself needs no GPU.
    #[test]
    fn unclaimed_hw_formats_fail_closed_on_live_decoder() {
        use std::process::Command;

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("negot_fixtures_{}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("sw.mkv");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-pix_fmt", "nv12", "-c:v", "rawvideo"])
            .arg(&clip)
            .status();
        match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => assert!(s.success(), "ffmpeg fixture encode failed"),
        }

        let interrupt = Arc::new(AtomicBool::new(false));
        let dec = match VideoDecoder::open(
            clip.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        ) {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_file(&clip);
                panic!("software decoder open failed: {e}");
            }
        };

        // A synthetic frame header carrying an unclaimed HW format fails
        // closed (no arm, no consumer). `data` stays null: the gate
        // rejects before any plane is touched.
        //
        // D3D11 is NOT in this list: since the D3D11VA import arm landed it
        // IS a claimed kind on Windows, so it returns its own specific
        // fail-closed error rather than the generic "no extraction arm".
        // It is asserted separately, per platform, below.
        for (fmt, want) in [(
            AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX as i32,
            "VideoToolbox",
        )] {
            // SAFETY: zeroed bindgen struct, never passed to FFmpeg. Only
            // `format` is read before the gate rejects.
            let frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
            let mut frame = frame;
            frame.format = fmt;
            let err = dec
                .extract_surface_handle(&frame, fmt)
                .expect_err("unclaimed HW format must fail closed");
            assert!(
                err.to_string().contains(want),
                "fmt={fmt}: unexpected error: {err}"
            );
        }

        // D3D11 fails closed too, but with a platform-shaped message: on
        // Windows the D3D11VA arm is live and rejects the null texture
        // pointer specifically; elsewhere no arm claims the format at all.
        {
            // SAFETY: zeroed bindgen struct, never passed to FFmpeg.
            let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
            let fmt = AVPixelFormat::AV_PIX_FMT_D3D11 as i32;
            frame.format = fmt;
            let err = dec
                .extract_surface_handle(&frame, fmt)
                .expect_err("D3D11 with no texture must fail closed");
            let msg = err.to_string();
            let want = if cfg!(target_os = "windows") {
                "null texture pointer"
            } else {
                "no extraction arm"
            };
            assert!(msg.contains(want), "fmt={fmt}: unexpected error: {msg}");
        }

        // A real software frame still extracts as software (the gate does
        // not over-reject). Drain one frame from the live decoder.
        let mut dec = dec;
        let mut saw_software = false;
        while let Ok(Some(frame)) = dec.decode_one_frame() {
            match &frame.handle {
                HwSurfaceHandle::Software { .. } => saw_software = true,
                _ => panic!("expected Software handle, got {:?}", frame.handle),
            }
            // Geometry wiring: uncropped testsrc reports identity.
            assert_eq!(frame.crop, crate::hw_frame::CropRect::default());
            assert_eq!(
                frame.orientation,
                crate::hw_frame::FrameOrientation::default()
            );
            break;
        }
        assert!(saw_software, "fixture produced no frames");
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
    }
}

