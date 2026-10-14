//! Video decoder: ties the demuxer, HW device context, and AVCodecContext
//! together into a single "give me the next frame" interface.
//!
//! # Phase 0 scope
//!
//! * Opens a file via [`Demuxer`].
//! * Creates a VAAPI (or software) hardware device context via [`HwDeviceCtx`].
//! * Opens the video codec with `avcodec_open2`, setting `hw_device_ctx`.
//! * Runs the send-packet / receive-frame loop.
//! * Returns [`HwFrame`]s with `VASurfaceID` handles (or software pixel data).
//!
//! The `get_format` callback (see [`get_format_vaapi`]) selects
//! `AV_PIX_FMT_VAAPI` when the decoder offers it, and sets up
//! `hw_frames_ctx` via `avcodec_get_hw_frames_parameters` exactly the way
//! mpv's `vd_lavc.c:init_generic_hwaccel` does.
//!
//! # References (mpv source)
//!
//! * `video/decode/vd_lavc.c` — `init_avctx`, `init_generic_hwaccel`,
//!   `get_format_hwdec`, `filter_output_func`
//! * `video/vaapi.c` — `va_initialize`, `va_get_colorspace_flag`

#[cfg(feature = "ffmpeg")]
use crate::hw_frame::color_metadata_from_av_frame;
#[cfg(feature = "ffmpeg")]
use crate::hw_frame::CpuFrame;
#[cfg(feature = "ffmpeg")]
use crate::hw_frame::{crop_from_av_frame, orientation_from_av_frame, sar_from_av_frame};
use crate::{
    demux::Demuxer,
    hw_accel::HwDeviceCtx,
    hw_frame::{HwFrame, HwSurfaceHandle, NvdecFrameLayout},
    DecodeError, HwAccelKind,
};
use engine_core::protocols::ByteSource;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

// ── AVERROR helpers ──────────────────────────────────────────────────────────

/// `AVERROR(EAGAIN)` — the decoder needs more input before it can produce
/// a frame. Not an error; the caller should send another packet.
// errno EAGAIN differs per OS (Linux/Windows: 11; macOS: 35) — a single
// hardcoded value miscompares on the other platforms.
#[cfg(target_os = "macos")]
const AVERROR_EAGAIN: i32 = -35;
#[cfg(not(target_os = "macos"))]
const AVERROR_EAGAIN: i32 = -11;

// ── D3D11VA pool sizing + refine gate (Blocker A, docs/22 §4 step 4) ─────────
//
// Pure functions over plain integers (no FFmpeg types) so the headless suite
// pins them without a GPU or the `ffmpeg` feature. Unconditional (not
// `ffmpeg`-gated): `engine-ffi` imports the constants to tie its queue depths
// to this formula (Mode-A sync contract, docs/24 §2.4), so gating them would
// break every stub build of the FFI crate.
//
// * Pool formula: `codec_refs + queue + max_held`, floored at mpv's
//   `HWDEC_EXTRA_FRAMES` (6); input 0 (dynamic pool) passes through.
//   (docs/19 §1d acceptance; mpv `video/decode/vd_lavc.c:953-1004`.)
// * Refine gate: `sw_format != YUV420P` needs `BIND_SHADER_RESOURCE`
//   (mpv `video/d3d.c:144-156`; yuv420p means `420_OPAQUE`, no shader support).

/// mpv `video/decode/vd_lavc.c:73`: default extra surfaces beyond the one
/// libavcodec already includes in `initial_pool_size`.
pub const D3D11_MIN_EXTRA_FRAMES: u32 = 6;

/// Frames the decode→render channel may hold: must equal
/// `engine-ffi`'s `FRAME_CHANNEL_DEPTH` (`ffi/src/playback.rs` builds the
/// frame channel as `bounded(FRAME_CHANNEL_DEPTH)`). A named constant — not
/// an inlined literal — on both sides, plus a headless test asserting
/// equality, so changing the queue forces this formula to be re-examined
/// (docs/19 §1d).
pub const D3D11_OUTPUT_QUEUE_DEPTH: u32 = 8;

/// Frames the embedder may hold past acquire: `engine_acquire_frame` hands
/// the newest ready frame one at a time (docs/19 §6.3); 2 is headroom for one
/// presented plus one in handoff. Mirrors mpv's `vo_get_num_frame_refs`
/// default of 2 (`video/decode/vd_lavc.c:971`).
pub const D3D11_MAX_EMBEDDER_HELD: u32 = 2;

/// Frames the render thread holds across `pace_frame` (sleep until PTS):
/// exactly one — the frame being paced pins its decoder surface for the
/// whole sleep. mpv has no equivalent holder (its VO thread sleeps with the
/// frame already mapped); ours must be budgeted explicitly.
pub const D3D11_RENDER_HELD: u32 = 1;

/// Transient headroom for in-flight handoffs the queue bounds cannot see:
/// a decode thread blocked in channel send while holding its frame, plus
/// released frames that land in the recycle channel inside a pace sleep
/// (drained deterministically at the next iteration, but nonzero between
/// drain and use). mpv budgets the same class flat as
/// `HWDEC_EXTRA_INFLIGHT_FRAMES` (3); ours names its two transients
/// (`docs/36-mpv-retention-census.md` unpriced-risk item, now priced).
pub const D3D11_TRANSIENT_HEADROOM: u32 = 2;

/// Frames the render→caller output queue may hold: must equal
/// `engine-ffi`'s `OUTPUT_QUEUE_DEPTH` (`ffi/src/playback.rs` builds the
/// output queue with it). A named constant — not an inlined literal — on
/// both sides, plus a headless test asserting equality, so evict-oldest
/// growth forces this formula to be re-examined (same tie as the channel
/// depth above).
pub const D3D11_RENDER_QUEUE_DEPTH: u32 = 3;

/// Numeric `AV_PIX_FMT_YUV420P` (0 — the first real format in `pixfmt.h`).
/// Drift-pinned against the real binding by `yuv420p_const_matches_ffmpeg`.
pub const AV_PIX_FMT_YUV420P_I32: i32 = 0;

/// Extra surfaces beyond libavcodec's included one, floored at mpv's default.
///
/// mpv `hwdec_get_extra_frames` (`vd_lavc.c:955-973`): `extra =
/// HWDEC_EXTRA_FRAMES`, raised to `vo_refs + HWDEC_EXTRA_INFLIGHT_FRAMES(3)`
/// for native (non-copying) backends. avio's analog counts every stage that
/// pins a surface past decode: the decode→render channel, the frame the
/// render thread holds across `pace_frame`, the render→caller output queue,
/// embedder-held frames, and handoff transients, plus the 1 already
/// included — hence `+ 1`.
/// Deliberately larger than mpv's 5: our decode-ahead channel (8) plus paced
/// output (3) retain more than mpv's VO (2 refs + 3 inflight) by design, so
/// budgeting mpv's number would starve the pool while frames are legitimately
/// in flight. Generic across HW kinds (mpv uses one formula for every
/// hwaccel); [`d3d11_extra_frames`] keeps the D3D11VA name for its existing
/// importers.
pub fn hw_extra_frames(
    decode_channel_depth: u32,
    output_queue_depth: u32,
    max_embedder_held: u32,
) -> u32 {
    core::cmp::max(
        D3D11_MIN_EXTRA_FRAMES,
        decode_channel_depth
            + D3D11_RENDER_HELD
            + output_queue_depth
            + max_embedder_held
            + D3D11_TRANSIENT_HEADROOM
            + 1,
    )
}

/// Final `initial_pool_size` for a hardware frames context.
///
/// `codec_initial` is what `avcodec_get_hw_frames_parameters` computed
/// (includes 1 in-use surface). mpv (`vd_lavc.c:997-999`): `if
/// (initial_pool_size) initial_pool_size += extra - 1` — 0 means the hwaccel
/// supports dynamic allocation and must be left alone. Generic across HW
/// kinds; [`d3d11_pool_size`] keeps the D3D11VA name for its importers.
pub fn hw_frames_pool_size(
    codec_initial: u32,
    decode_channel_depth: u32,
    output_queue_depth: u32,
    max_embedder_held: u32,
) -> u32 {
    if codec_initial == 0 {
        return 0;
    }
    codec_initial + hw_extra_frames(decode_channel_depth, output_queue_depth, max_embedder_held) - 1
}

/// Extra surfaces beyond libavcodec's included one, floored at mpv's default.
///
/// D3D11VA-named alias of [`hw_extra_frames`] (same engine queue depths feed
/// every HW pool). Kept so existing importers keep compiling.
pub fn d3d11_extra_frames(
    decode_channel_depth: u32,
    output_queue_depth: u32,
    max_embedder_held: u32,
) -> u32 {
    hw_extra_frames(decode_channel_depth, output_queue_depth, max_embedder_held)
}

/// Final `initial_pool_size` for a D3D11VA frames context.
///
/// D3D11VA-named alias of [`hw_frames_pool_size`]. Kept so existing
/// importers (`ffi/src/playback.rs`) keep compiling.
pub fn d3d11_pool_size(
    codec_initial: u32,
    decode_channel_depth: u32,
    output_queue_depth: u32,
    max_embedder_held: u32,
) -> u32 {
    hw_frames_pool_size(
        codec_initial,
        decode_channel_depth,
        output_queue_depth,
        max_embedder_held,
    )
}

/// Refine gate (mpv `video/d3d.c:144-156`): `true` unless the frames
/// context's `sw_format` is planar YUV420P, which maps to
/// `DXGI_FORMAT_420_OPAQUE` with no shader support.
pub fn d3d11_needs_shader_resource(sw_format: i32) -> bool {
    sw_format != AV_PIX_FMT_YUV420P_I32
}

// ── GetFormatCtx ─────────────────────────────────────────────────────────────

/// Context passed through `AVCodecContext::opaque` to the `get_format`
/// callback so it can access the hw device context and set up `hw_frames_ctx`.
///
/// This struct is `Box`-allocated (pinned) before `avcodec_open2` is called.
/// Its address is stored in `avctx->opaque` and must remain stable for the
/// codec's lifetime.
#[cfg(feature = "ffmpeg")]
struct GetFormatCtx {
    /// Non-owning pointer into the `HwDeviceCtx`'s `AVBufferRef *`.
    /// Valid for the entire lifetime of `VideoDecoder` (which owns `HwDeviceCtx`).
    hw_device_ctx: *mut ffmpeg_sys_next::AVBufferRef,
    /// Set by the `get_format` callback when HW was requested but could not
    /// be set up (mpv `hwdec_failed`, `vd_lavc.c:1075-1086`): the HW pixfmt
    /// was not offered, or frames-context setup failed. Read via
    /// [`VideoDecoder::hwdec_failed`]. Reset at each `get_format` entry, so
    /// it reflects the latest negotiation — never a stale failure.
    hwdec_failed: AtomicBool,
}

// SAFETY: The pointer is only ever read (not written) from the callback, which
// runs on the decode thread. `VideoDecoder` owns both `GetFormatCtx` and
// `HwDeviceCtx`, ensuring the pointer remains valid.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for GetFormatCtx {}

// ── AvFrameGuard ─────────────────────────────────────────────────────────────

/// Keeps a decoded `AVFrame` clone alive until the `HwFrame` is dropped.
///
/// The clone holds a reference on the underlying `AVBufferRef`s (including the
/// VAAPI surface, if any), so the decoder's surface-pool slot stays busy while
/// the interop + render pipeline processes the frame. Dropping the guard unrefs
/// and frees the clone, returning the surface to the pool.
#[cfg(feature = "ffmpeg")]
struct AvFrameGuard {
    frame: *mut ffmpeg_sys_next::AVFrame,
}

#[cfg(feature = "ffmpeg")]
impl Drop for AvFrameGuard {
    fn drop(&mut self) {
        // SAFETY: `frame` is a heap-allocated AVFrame created by `av_frame_clone`
        // in `extract_frame` and owned exclusively by this guard.
        unsafe {
            ffmpeg_sys_next::av_frame_unref(self.frame);
            ffmpeg_sys_next::av_frame_free(&mut self.frame);
        }
    }
}

// SAFETY: the pointer is owned exclusively by this guard; drop is the only
// mutation, and it runs at most once when the Arc refcount reaches zero.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for AvFrameGuard {}
#[cfg(feature = "ffmpeg")]
unsafe impl Sync for AvFrameGuard {}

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
unsafe extern "C" fn get_format_vaapi(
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
fn offer_contains(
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
unsafe extern "C" fn get_format_cuda(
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
unsafe extern "C" fn get_format_mediacodec(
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
unsafe extern "C" fn get_format_vdpau(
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
fn get_format_callback_for(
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

// ── MediaCodec tier-probe order (Android Phase 7 decode-shape slice) ─────────
//
// Decode-side hook so MediaCodec participates in the Tier 0→1→2 ladder with
// Tier-1-readback-first (docs/31 §2a, §3a, M2–M4). The future Android open
// path trials these in order; each trial decodes with [`decode_kind`][MediacodecProbeTier#method.decode_kind]
// and presents through the named tier's vehicle.
//
// Deliberately NOT filtered headlessly: whether the box-gated tier may run
// is a device-proof property (docs/31 §7.5 closes it), not a build property.
// The NDK-wave consumer skips gated tiers until their proofs land. Nothing
// here claims on-device behavior — §7 stays box-gated.

/// Decode-side trial tier for one MediaCodec probe attempt.
///
/// Mirrors the `DecodeTier` vocabulary in `ffi/src/lib.rs` (`Tier0` = HW
/// decode + zero-copy import, `Tier1` = HW decode + readback upload,
/// `Tier2` = SW decode + upload) without depending on the FFI crate
/// (dependency direction is `ffi → decode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediacodecProbeTier {
    /// HW decode + zero-copy `AHardwareBuffer` → `VkImage` import.
    /// BOX-GATED: the import sequence has NO mpv oracle (mpv Android import
    /// ends at EGLImage, which the no-GLES rule forbids — docs/31 §3a), so
    /// it needs its own validation-layers + profiler proof (docs/31 M4, §7.5).
    ZeroCopy,
    /// HW decode + CPU readback upload. FIRST probe: pixel-compare against
    /// Tier-2 within tolerance is the M3 proof (docs/31 §3a), and mpv's own
    /// autoprobe makes the copy variant (`mediacodec-copy`,
    /// `vd_lavc.c:289`) the `--hwdec=auto`-eligible one while direct
    /// `mediacodec` (`:280`) is probed but not eligible.
    Readback,
    /// Software decode + upload. Always available; proves the surface, the
    /// swapchain, the harness contract, and the clock before any import work
    /// (docs/31 §3b, M1). On Android the ladder ends here — a device without
    /// Vulkan present support is unsupported, not a Tier-3 (docs/31 §3c).
    Software,
}

impl MediacodecProbeTier {
    /// Trial order: readback first, zero-copy second (gated), software last.
    pub fn probe_order() -> [MediacodecProbeTier; 3] {
        use MediacodecProbeTier::*;
        [Readback, ZeroCopy, Software]
    }

    /// True while the tier needs an on-device proof before trials may run it.
    pub fn is_box_gated(self) -> bool {
        matches!(self, MediacodecProbeTier::ZeroCopy)
    }

    /// Why a gated tier is gated (informational; `None` when runnable).
    pub fn box_gate_reason(self) -> Option<&'static str> {
        match self {
            MediacodecProbeTier::ZeroCopy => Some(
                "AHardwareBuffer→VkImage import has no mpv oracle and no device \
                 proof (docs/31 M4, §7.5); Tier-1 readback leads until it lands",
            ),
            MediacodecProbeTier::Readback | MediacodecProbeTier::Software => None,
        }
    }

    /// The [`HwAccelKind`] a trial at this tier decodes with.
    pub fn decode_kind(self) -> HwAccelKind {
        match self {
            MediacodecProbeTier::ZeroCopy | MediacodecProbeTier::Readback => {
                HwAccelKind::MediaCodec
            }
            MediacodecProbeTier::Software => HwAccelKind::Software,
        }
    }
}

// ── VDPAU tier-probe order (readback-first arm) ───────────────────────────────
//
// Decode-side hook so VDPAU participates in the Tier 0→1→2 ladder with
// Tier-1-readback-FIRST (docs/04-decisions.md 2026-10-13 VDPAU entry). The
// future Linux open path trials these in order; each trial decodes with
// [`decode_kind`][VdpauProbeTier#method.decode_kind] and presents through
// the named tier's vehicle.
//
// There is deliberately NO `ZeroCopy` tier here — not even a gated one.
// mpv's only VDPAU mapper is the GL/X11-gated `vdpau-gl` driver
// (`video/out/opengl/hwdec_vdpau.c:239-242`, compiled only with
// `vdpau-gl-x11` per `meson.build:1544`), there is no Vulkan or dmabuf
// mapper anywhere in the tree, and the verdict keeps a zero-copy VDPAU→GL
// mapper OUT. The ladder is HW-decode+readback, then software.
//
// The readback tier is box-gated: it needs VDPAU-capable (Nouveau/NVIDIA)
// hardware plus a running X11 display, neither of which exists on this box
// (`ldconfig` shows no libvdpau and no libX11). The Nouveau-box consumer
// skips the gated tier until the ignored proofs below land. Nothing here
// claims on-device behavior.

/// Decode-side trial tier for one VDPAU probe attempt.
///
/// Mirrors the `DecodeTier` vocabulary in `ffi/src/lib.rs` (`Tier1` = HW
/// decode + readback upload, `Tier2` = SW decode + upload) without depending
/// on the FFI crate (dependency direction is `ffi → decode`). There is no
/// `Tier0`/zero-copy member: see the section note above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VdpauProbeTier {
    /// HW decode + `av_hwframe_transfer_data` readback upload. FIRST probe:
    /// pixel-compare against Tier-2 within tolerance is the box proof, and
    /// mpv's own autoprobe makes the copy variant (`vdpau-copy`,
    /// `vd_lavc.c:287`) the `--hwdec=auto`-eligible one while direct
    /// `vdpau` (`:278`) is probed but not eligible.
    /// BOX-GATED: needs VDPAU-capable hardware + X11 (see above).
    Readback,
    /// Software decode + upload. Always available; proves the surface, the
    /// swapchain, the harness contract, and the clock before any VDPAU work.
    /// A box with no VDPAU hardware ends here with no spurious warning.
    Software,
}

impl VdpauProbeTier {
    /// Trial order: readback first (gated), software last.
    pub fn probe_order() -> [VdpauProbeTier; 2] {
        use VdpauProbeTier::*;
        [Readback, Software]
    }

    /// True while the tier needs an on-device proof before trials may run it.
    pub fn is_box_gated(self) -> bool {
        matches!(self, VdpauProbeTier::Readback)
    }

    /// Why a gated tier is gated (informational; `None` when runnable).
    pub fn box_gate_reason(self) -> Option<&'static str> {
        match self {
            VdpauProbeTier::Readback => Some(
                "VDPAU readback needs VDPAU-capable (Nouveau/NVIDIA) hardware \
                 plus a running X11 display; this box has neither (no libvdpau, \
                 no libX11). Trial runs only on the Nouveau box after the \
                 hw_vdpau_* proofs land",
            ),
            VdpauProbeTier::Software => None,
        }
    }

    /// The [`HwAccelKind`] a trial at this tier decodes with.
    pub fn decode_kind(self) -> HwAccelKind {
        match self {
            VdpauProbeTier::Readback => HwAccelKind::Vdpau,
            VdpauProbeTier::Software => HwAccelKind::Software,
        }
    }
}

// ── VideoDecoder ─────────────────────────────────────────────────────────────

/// Video decoder: demuxer + hw device context + AVCodecContext.
///
/// Call [`decode_one_frame`][VideoDecoder::decode_one_frame] in a loop until
/// it returns `Ok(None)` (EOF).
pub struct VideoDecoder {
    demuxer: Demuxer,
    _hw_device: HwDeviceCtx,
    video_stream_idx: i32,
    frame_number: u64,
    flushing: bool, // true once EOF packet has been sent
    /// Packet the decoder refused with `EAGAIN` (input full), retried before
    /// any new read so no stream data is ever silently dropped.
    #[cfg(feature = "ffmpeg")]
    pending_packet: Option<crate::demux::EncodedPacket>,

    #[cfg(feature = "ffmpeg")]
    codec_ctx: *mut ffmpeg_sys_next::AVCodecContext,
    #[cfg(feature = "ffmpeg")]
    av_frame: *mut ffmpeg_sys_next::AVFrame,
    /// Timebase of the selected video stream (`AVStream::time_base`).
    #[cfg(feature = "ffmpeg")]
    time_base: ffmpeg_sys_next::AVRational,

    /// Pinned context for the get_format callback.
    #[cfg(feature = "ffmpeg")]
    _get_format_ctx: Box<GetFormatCtx>,
}

// SAFETY: all raw pointers are owned exclusively by this struct and not shared
// across threads. Moving `VideoDecoder` to a decode thread is safe.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for VideoDecoder {}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: Both allocations are owned by this struct; Drop runs exactly once.
        unsafe {
            if !self.av_frame.is_null() {
                ffmpeg_sys_next::av_frame_free(&mut self.av_frame);
            }
            if !self.codec_ctx.is_null() {
                ffmpeg_sys_next::avcodec_free_context(&mut self.codec_ctx);
            }
        }
    }
}

impl VideoDecoder {
    /// Open a video file and prepare the decoder for `hw_kind`.
    ///
    /// `device_path` — DRM render node for VAAPI (e.g. `"/dev/dri/renderD128"`).
    /// Pass `None` to use the default (`/dev/dri/renderD128` on Linux).
    ///
    /// `interrupt` is a shared cancellation flag installed on the demuxer's
    /// `AVIOInterruptCB`; set it to abort a decode thread blocked in I/O.
    pub fn open(
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, hw_kind, device_path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            // ── 1. Open the container ────────────────────────────────────────
            let demuxer = Demuxer::open(path, hw_kind, interrupt)?;
            return Self::from_demuxer(demuxer, path, hw_kind, device_path);
        }
    }

    /// Open a video file like [`VideoDecoder::open`], but decode on a
    /// caller-supplied GPU device (Blocker B wiring).
    ///
    /// `native_device` is forwarded to [`HwDeviceCtx::create`] — see its
    /// safety contract. With `HwAccelKind::D3d11va` + `Some(device)` the
    /// decoder wraps the engine's shared `ID3D11Device`; with `None` this is
    /// exactly [`VideoDecoder::open`].
    pub fn open_with_native_device(
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, hw_kind, device_path, native_device, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            let demuxer = Demuxer::open(path, hw_kind, interrupt)?;
            return Self::from_demuxer_with_native_device(
                demuxer,
                path,
                hw_kind,
                device_path,
                native_device,
            );
        }
    }

    /// Open a custom-protocol stream through a registered handler source
    /// (S12b demux entry point — see [`Demuxer::open_custom`]).
    ///
    /// `display_name` (usually the full URL) is metadata only; credentials
    /// must already be redacted (see `ffi::redact_url`).
    pub fn open_custom(
        display_name: &str,
        source: Box<dyn ByteSource>,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (display_name, source, hw_kind, device_path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            // ── 1. Open the container through the custom-IO bridge ──────────
            let demuxer = Demuxer::open_custom(display_name, source, interrupt)?;
            return Self::from_demuxer(demuxer, display_name, hw_kind, device_path);
        }
    }

    /// Open a custom-protocol stream like [`VideoDecoder::open_custom`], but
    /// decode on a caller-supplied GPU device (see
    /// [`VideoDecoder::open_with_native_device`]).
    pub fn open_custom_with_native_device(
        display_name: &str,
        source: Box<dyn ByteSource>,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (
                display_name,
                source,
                hw_kind,
                device_path,
                native_device,
                interrupt,
            );
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            let demuxer = Demuxer::open_custom(display_name, source, interrupt)?;
            return Self::from_demuxer_with_native_device(
                demuxer,
                display_name,
                hw_kind,
                device_path,
                native_device,
            );
        }
    }

    /// Steps 2–4 of [`VideoDecoder::open`], shared with [`VideoDecoder::open_custom`]:
    /// codec setup for the first video stream of an already-opened demuxer.
    ///
    /// Uses FFmpeg's own device for HW kinds (no shared device to wrap).
    #[cfg(feature = "ffmpeg")]
    fn from_demuxer(
        demuxer: Demuxer,
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
    ) -> Result<Self, DecodeError> {
        Self::from_demuxer_with_native_device(demuxer, path, hw_kind, device_path, None)
    }

    /// [`VideoDecoder::from_demuxer`] with a caller-supplied GPU device.
    ///
    /// `native_device` — e.g. a borrowed `ID3D11Device *` the caller has
    /// `AddRef`'d for FFmpeg (see [`HwDeviceCtx::create`]). `Some` with
    /// `HwAccelKind::D3d11va` takes the wrap path (Blocker B) so decode runs
    /// on the engine's shared device; `None` (or any other kind) lets FFmpeg
    /// create its own device as before.
    #[cfg(feature = "ffmpeg")]
    fn from_demuxer_with_native_device(
        demuxer: Demuxer,
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
    ) -> Result<Self, DecodeError> {
        {
            use ffmpeg_sys_next::*;

            // Find the first video stream.
            let (video_stream_idx, codec_id, time_base) = demuxer
                .streams()
                .iter()
                .find(|s| s.is_video)
                .map(|s| {
                    // Re-read stream to get time_base directly.
                    let fmt_ctx = demuxer.as_ptr();
                    let st = unsafe { *(*fmt_ctx).streams.add(s.index as usize) };
                    let tb = unsafe { (*st).time_base };
                    (s.index as i32, s.codec_id, tb)
                })
                .ok_or_else(|| DecodeError::NoVideoStream {
                    path: path.to_owned(),
                })?;

            // ── 2. Create the hardware device context ─────────────────────────
            // `native_device` selects the D3D11VA wrap path (Blocker B);
            // otherwise FFmpeg creates its own device as before.
            let hw_device = HwDeviceCtx::create(hw_kind, device_path, native_device)?;

            // ── 3. Open the codec ─────────────────────────────────────────────
            let codec =
                unsafe { avcodec_find_decoder(std::mem::transmute::<u32, AVCodecID>(codec_id)) };
            if codec.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("no decoder for codec_id={codec_id}"),
                });
            }

            let codec_ctx = unsafe { avcodec_alloc_context3(codec) };
            if codec_ctx.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: "avcodec_alloc_context3 failed (OOM)".into(),
                });
            }

            // Copy codec parameters from the stream.
            let fmt_ctx = demuxer.as_ptr();
            let codecpar =
                unsafe { (*(*(*fmt_ctx).streams.add(video_stream_idx as usize))).codecpar };
            let ret = unsafe { avcodec_parameters_to_context(codec_ctx, codecpar) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("avcodec_parameters_to_context failed (ret={ret})"),
                });
            }

            // Attach the hw device context — FFmpeg will allocate hw_frames_ctx
            // automatically if the decoder supports it, or the get_format
            // callback will do it explicitly.
            unsafe {
                (*codec_ctx).hw_device_ctx = hw_device.av_ref();
            }

            // Pin the GetFormatCtx on the heap so its address is stable.
            let get_format_ctx = Box::new(GetFormatCtx {
                hw_device_ctx: hw_device.as_ptr(),
                hwdec_failed: AtomicBool::new(false),
            });

            // Store a raw pointer to it in avctx->opaque for the callback.
            // Negotiation arm per HW kind (mpv `get_format_hwdec` shape):
            // D3D11VA/CUDA/VideoToolbox select their HW pixfmt or record
            // `hwdec_failed` and fall back LOUD; VAAPI/Software keep the
            // legacy arm, which falls back to the software default when
            // VAAPI is not offered.
            unsafe {
                (*codec_ctx).opaque =
                    &*get_format_ctx as *const GetFormatCtx as *mut std::ffi::c_void;
                (*codec_ctx).get_format = Some(get_format_callback_for(hw_kind));
            }

            // Use multiple threads for software decode; hw decode handles
            // threading internally.
            if hw_kind == HwAccelKind::Software {
                unsafe {
                    (*codec_ctx).thread_count = 0; // FFmpeg picks optimal count
                }
            }

            let ret = unsafe { avcodec_open2(codec_ctx, codec, std::ptr::null_mut()) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("avcodec_open2 failed (ret={ret})"),
                });
            }

            // ── 4. Allocate a reusable AVFrame ────────────────────────────────
            let av_frame = unsafe { av_frame_alloc() };
            if av_frame.is_null() {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: "av_frame_alloc failed (OOM)".into(),
                });
            }

            tracing::info!(
                path,
                codec_id,
                hw     = %hw_kind,
                stream = video_stream_idx,
                "decoder opened"
            );

            Ok(VideoDecoder {
                demuxer,
                _hw_device: hw_device,
                video_stream_idx,
                frame_number: 0,
                flushing: false,
                #[cfg(feature = "ffmpeg")]
                pending_packet: None,
                codec_ctx,
                av_frame,
                time_base,
                _get_format_ctx: get_format_ctx,
            })
        }
    }

    /// Decode and return the next available video frame.
    ///
    /// Returns `Ok(None)` when the stream is fully drained (EOF + decoder
    /// flushed). Returns `Err` on a hard decode error.
    ///
    /// The `HwFrame::handle` will be:
    /// * `HwSurfaceHandle::Vaapi` when hw_kind is `Vaapi` and the codec
    ///   offered `AV_PIX_FMT_VAAPI`.
    /// * `HwSurfaceHandle::Software` for software-decoded frames.
    pub fn decode_one_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            loop {
                // ── Try to pull a frame from the decoder first ─────────────
                let ret = unsafe { avcodec_receive_frame(self.codec_ctx, self.av_frame) };

                if ret == 0 {
                    // Got a decoded frame.
                    let frame = self.extract_frame()?;
                    return Ok(Some(frame));
                }

                if ret == AVERROR_EOF {
                    // Decoder fully drained.
                    return Ok(None);
                }

                if ret != AVERROR_EAGAIN {
                    return Err(DecodeError::ReceiveFrame(ret));
                }

                // AVERROR(EAGAIN) — decoder needs more input.

                if self.flushing {
                    // We already sent the EOF packet; keep draining until the
                    // decoder says AVERROR_EOF.
                    continue;
                }

                // A packet refused with EAGAIN is retried before any new
                // read: dropping it would lose stream data the decoder may
                // only report as corruption much later.
                let pkt = match self.pending_packet.take() {
                    Some(pkt) => Some(pkt),
                    None => self.demuxer.read_packet()?,
                };
                // ── Read the next packet from the demuxer ──────────────────
                match pkt {
                    None => {
                        // Container EOF — flush the decoder.
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, std::ptr::null()) };
                        if ret < 0 && ret != AVERROR_EAGAIN {
                            return Err(DecodeError::ReceiveFrame(ret));
                        }
                        self.flushing = true;
                    }
                    Some(pkt) => {
                        // Skip packets that belong to other streams (audio, subtitles…).
                        if pkt.stream_index as i32 != self.video_stream_idx {
                            continue;
                        }

                        let av_pkt = pkt.av_packet_ptr as *const AVPacket;
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, av_pkt) };
                        // AVERROR(EAGAIN) here means the internal queue is full;
                        // stash the packet and retry it after receiving a frame.
                        if ret == AVERROR_EAGAIN {
                            self.pending_packet = Some(pkt);
                            continue;
                        }
                        if ret < 0 {
                            return Err(DecodeError::ReceiveFrame(ret));
                        }
                    }
                }
            }
        }
    }

    /// Reference to the stream list from the underlying demuxer.
    pub fn streams(&self) -> &[crate::demux::StreamInfo] {
        self.demuxer.streams()
    }

    /// Whether the last `get_format` negotiation failed to set up hardware
    /// decode (mpv `hwdec_failed` semantics).
    ///
    /// `true` means HW was requested but the decoder fell back to software —
    /// the HW pixfmt was not offered or frames-context setup failed — and the
    /// frames coming out are *not* hardware surfaces. Without the `ffmpeg`
    /// feature this is always `false`.
    pub fn hwdec_failed(&self) -> bool {
        #[cfg(feature = "ffmpeg")]
        {
            self._get_format_ctx
                .hwdec_failed
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(feature = "ffmpeg"))]
        {
            false
        }
    }

    /// Seek to `target_us` microseconds from the start of the file.
    ///
    /// Snaps to the nearest preceding keyframe (via the demuxer), flushes the
    /// codec so the next [`decode_one_frame`](VideoDecoder::decode_one_frame)
    /// calls decode from the seek target, and resets the flushing state.
    pub fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            self.demuxer.seek(target_us)?;
            // SAFETY: codec_ctx is owned by this struct and is valid for its
            // lifetime; flush_buffers only resets internal decoder state.
            unsafe { ffmpeg_sys_next::avcodec_flush_buffers(self.codec_ctx) };
            self.flushing = false;
            self.pending_packet = None;
            Ok(())
        }
    }

    // ── Private helpers ──────────────────────────────────────────────────────

    /// Extract an [`HwFrame`] from the current `av_frame` contents and unref it.
    #[cfg(feature = "ffmpeg")]
    fn extract_frame(&mut self) -> Result<HwFrame, DecodeError> {
        use ffmpeg_sys_next::*;

        // SAFETY: self.av_frame was successfully filled by avcodec_receive_frame.
        let frame = unsafe { &*self.av_frame };
        let fmt = frame.format;

        let handle = self.extract_surface_handle(frame, fmt)?;

        let pts_us = if frame.pts != AV_NOPTS_VALUE {
            unsafe {
                av_rescale_q(
                    frame.pts,
                    self.time_base,
                    AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                )
            }
        } else {
            -1
        };

        let duration_us = if frame.duration > 0 {
            unsafe {
                av_rescale_q(
                    frame.duration,
                    self.time_base,
                    AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                )
            }
        } else {
            0
        };

        let color = color_metadata_from_av_frame(frame);
        let crop = crop_from_av_frame(frame);
        let orientation = orientation_from_av_frame(frame);
        // SAR precedence mirrors mpv `f_decoder_wrapper.c:640-677`: the
        // decoded frame's SAR wins when the decoder reports one ("Using
        // bitstream aspect ratio"); when the decoder leaves it unset (0:0 —
        // "unknown bitstream aspect ratio", exactly what SW VP9 vends here)
        // the container SAR applies ("Using container aspect ratio"). A final
        // all-unset state stays `(0, 0)`, whose display-size math is the
        // container dims — observably identical to mpv's "Assume square
        // pixels" 1:1 fill-in.
        let mut sar = sar_from_av_frame(frame);
        if sar.is_unspecified() {
            sar = self
                .demuxer
                .streams()
                .iter()
                .find(|s| s.index as i32 == self.video_stream_idx)
                .map(|s| s.sar)
                .unwrap_or_default();
        }
        let width = frame.width as u32;
        let height = frame.height as u32;
        let frame_number = self.frame_number;

        // Keep the backing surface (or software buffer) alive for the interop
        // layer by attaching a refcounted AVFrame clone to the HwFrame; then
        // unref the reusable AVFrame so the next avcodec_receive_frame can fill
        // it again. (The HwFrame's drop guard returns the surface to the pool.)
        let clone = unsafe { av_frame_clone(self.av_frame) };
        if clone.is_null() {
            return Err(DecodeError::SurfaceExtract(
                "av_frame_clone failed (OOM)".into(),
            ));
        }
        unsafe { av_frame_unref(self.av_frame) };
        self.frame_number += 1;

        let mut hw = HwFrame::new(
            handle,
            pts_us,
            duration_us,
            width,
            height,
            frame_number,
            color,
        );
        hw.crop = crop;
        hw.orientation = orientation;
        hw.sar = sar;
        Ok(hw.with_drop_guard(Arc::new(AvFrameGuard { frame: clone })))
    }

    /// Extract the platform-specific surface handle from a decoded `AVFrame`.
    #[cfg(feature = "ffmpeg")]
    fn extract_surface_handle(
        &self,
        frame: &ffmpeg_sys_next::AVFrame,
        fmt: i32,
    ) -> Result<HwSurfaceHandle, DecodeError> {
        use ffmpeg_sys_next::AVPixelFormat;

        #[cfg(target_os = "linux")]
        if fmt == AVPixelFormat::AV_PIX_FMT_VAAPI as i32 {
            // The VAAPI surface ID is stored in data[3] as a uintptr_t.
            // See FFmpeg's `hwcontext_vaapi.c:vaapi_transfer_data_from`.
            // mpv reference: `video/mp_image.c:mp_image_hw_upload` and
            //               `video/decode/vd_lavc.c:receive_frame`.
            let surface_id = frame.data[3] as usize as u32;
            // The DRM fd is owned by `_hw_device` and valid for the decoder's
            // lifetime.  The interop layer uses it (read-only) for
            // `vaGetDisplayDRM` + `vaExportSurfaceHandle`.
            return Ok(HwSurfaceHandle::Vaapi {
                surface_id,
                drm_device_fd: self._hw_device.drm_fd(),
            });
        }

        // Linux NVDEC/CUDA: data[i] hold `CUdeviceptr` values exactly as
        // system-memory frames hold plane pointers (FFmpeg
        // `libavutil/pixfmt.h:257-258`). mpv reads the same fields as
        // planes and strides (`video/mp_image.c:1105-1108`
        // `mp_image_from_av_frame`, `video/out/hwdec/hwdec_cuda.c:250-251`
        // `mapper_map`).
        //
        // The handle holds the luma pointer only. The chroma pointer,
        // pitches, format, and CUDA context travel in `NvdecFrameLayout`
        // (see `HwFrame::nvdec_layout`). A null luma pointer fails closed
        // here. It never falls through to the software arm below (that
        // would misread device pointers as CPU planes).
        #[cfg(target_os = "linux")]
        if fmt == AVPixelFormat::AV_PIX_FMT_CUDA as i32 {
            return nvdec_handle_from_frame(frame);
        }

        // Windows D3D11VA: data[0] is the `ID3D11Texture2D *`, data[1] the
        // array index as `intptr_t` (Blocker A extraction arm).
        //
        // FFmpeg 7.1 `libavutil/pixfmt.h:326-336`: "data[0] contains a
        // ID3D11Texture2D pointer, and data[1] contains the texture array
        // index of the frame as intptr_t". Same contract mpv's native mapper
        // reads (`video/out/d3d11/hwdec_d3d11va.c:247-252`); the array texture
        // is required (`hwcontext_d3d11va.h:26-28`). Dims/format come from
        // `GetDesc` at import, never from the `AVFrame` w/h.
        //
        // A null texture or an out-of-range index fails closed
        // (`SurfaceExtract`) — never a silent skip, and never a fallthrough
        // to the software arm below (that would copy HW bytes as CPU planes).
        #[cfg(target_os = "windows")]
        if fmt == AVPixelFormat::AV_PIX_FMT_D3D11 as i32 {
            let texture_ptr = frame.data[0] as *mut std::ffi::c_void;
            if texture_ptr.is_null() {
                return Err(DecodeError::SurfaceExtract(
                    "D3D11 frame with null texture pointer (data[0])".into(),
                ));
            }
            let subresource = u32::try_from(frame.data[1] as usize).map_err(|_| {
                DecodeError::SurfaceExtract(
                    "D3D11 subresource index (data[1]) out of u32 range".into(),
                )
            })?;
            return Ok(HwSurfaceHandle::D3d11va {
                texture_ptr,
                subresource,
            });
        }

        // VideoToolbox: `data[3]` holds the `CVPixelBufferRef` (mpv
        // `video/out/hwdec/hwdec_vt_pl.m:220` reads `planes[3]` and retains
        // it). The `AvFrameGuard` clone on the `HwFrame` keeps the owning
        // `AVFrame` alive, so the buffer outlives the handle. A null buffer
        // fails closed. Off macOS there is no `VideoToolbox` handle variant
        // and no consumer, so the format fails closed here too — it must
        // never reach the software arm below (that would misread a
        // `CVPixelBufferRef` as CPU planes).
        if fmt == AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX as i32 {
            #[cfg(target_os = "macos")]
            {
                let pixbuf = frame.data[3] as *mut std::ffi::c_void;
                if pixbuf.is_null() {
                    return Err(DecodeError::SurfaceExtract(
                        "VideoToolbox frame with null pixel buffer (data[3])".into(),
                    ));
                }
                return Ok(HwSurfaceHandle::VideoToolbox {
                    cv_pixel_buffer: pixbuf,
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(DecodeError::SurfaceExtract(
                    "VideoToolbox frame on a build without a CVPixelBuffer consumer".into(),
                ));
            }
        }

        // MediaCodec: `data[3]` holds the `AVMediaCodecBuffer *` (mpv
        // `video/out/hwdec/hwdec_aimagereader.c:343` reads `planes[3]` and
        // releases it with render set at `:346`). The `AvFrameGuard` clone on
        // the `HwFrame` keeps the owning `AVFrame` alive, so the buffer
        // outlives the handle. A null buffer fails closed. Off Android there
        // is no `MediaCodec` handle variant and no consumer (release +
        // `AImageReader` import land with the NDK wave, docs/31 M3–M4), so
        // the format fails closed here too — it must never reach the
        // software arm below (that would misread an opaque buffer pointer as
        // CPU planes) nor pass silent (that would fake device support).
        if fmt == AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32 {
            #[cfg(target_os = "android")]
            {
                let buffer = frame.data[3] as *mut std::ffi::c_void;
                if buffer.is_null() {
                    return Err(DecodeError::SurfaceExtract(
                        "MediaCodec frame with null output buffer (data[3])".into(),
                    ));
                }
                return Ok(HwSurfaceHandle::MediaCodec { buffer_ptr: buffer });
            }
            #[cfg(not(target_os = "android"))]
            {
                return Err(DecodeError::SurfaceExtract(
                    "MediaCodec frame on a build without an AImageReader consumer \
                     (Android NDK wave wires release + import per docs/31 M3-M4)"
                        .into(),
                ));
            }
        }

        // VDPAU: `data[3]` holds the `VdpVideoSurface` — the one HW payload
        // slot stated in FFmpeg header text (`libavutil/pixfmt.h:194`), which
        // reaches us verbatim (mpv copies `data[]` into planes verbatim,
        // `video/mp_image.c:1105-1108`). See [`vdpau_handle_from_frame`] for
        // the fail-closed gates (null slot, off-Linux builds): the surface
        // id must never reach the software arm below (that would misread a
        // surface id as CPU planes) nor pass silent (that would fake device
        // support).
        if fmt == AVPixelFormat::AV_PIX_FMT_VDPAU as i32 {
            return vdpau_handle_from_frame(frame);
        }

        // Fail closed for any other hardware format. FFmpeg marks every
        // hwaccel format with `AV_PIX_FMT_FLAG_HWACCEL`; a flagged format
        // that no arm above claimed means negotiation and extraction
        // disagree, and the software arm below would misread device memory
        // as CPU planes. This also pins CUDA/D3D11 formats on platforms
        // whose arms are compiled out.
        if hwaccel_format_flagged(fmt) {
            return Err(DecodeError::SurfaceExtract(format!(
                "hardware pixel format {fmt} has no extraction arm on this platform"
            )));
        }

        // Software / CPU frame — data[0] points to the luma plane.
        if fmt >= 0 {
            return Ok(HwSurfaceHandle::Software {
                width: frame.width as u32,
                height: frame.height as u32,
                pix_fmt: fmt,
            });
        }

        Err(DecodeError::SurfaceExtract(format!(
            "unknown pixel format {fmt} in decoded frame"
        )))
    }
}

// ── VDPAU handle reader (Linux) ───────────────────────────────────────────────
//
// The `Vdpau` handle variant keeps its single-field shape on purpose: the
// remaining decode-owned readback input (the frames-context device chain
// for `av_hwframe_transfer_data`) is read at download time by
// [`vdpau_transfer_to_cpu`], not stored. A null `data[3]` slot fails closed
// here. It never falls through to the software arm (that would misread a
// surface id as CPU planes).

/// Read the `VdpVideoSurface` id out of a live VDPAU `AVFrame`.
///
/// `data[3]` carries the surface (`libavutil/pixfmt.h:194`). The
/// `AvFrameGuard` clone on the owning `HwFrame` keeps the `AVFrame` alive,
/// so the surface outlives the handle. Off Linux there is no `Vdpau` handle
/// variant and no consumer (VDPAU is an X11/Linux-only stack; the only
/// upstream mapper is the GL-gated `vdpau-gl` driver which the verdict keeps
/// OUT — docs/04-decisions.md 2026-10-13 VDPAU entry), so the format fails
/// closed there too.
#[cfg(feature = "ffmpeg")]
pub(crate) fn vdpau_handle_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<HwSurfaceHandle, DecodeError> {
    #[cfg(target_os = "linux")]
    {
        if frame.data[3].is_null() {
            return Err(DecodeError::SurfaceExtract(
                "VDPAU frame with null surface id (data[3])".into(),
            ));
        }
        Ok(HwSurfaceHandle::Vdpau {
            surface: frame.data[3] as usize as u32,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = frame;
        Err(DecodeError::SurfaceExtract(
            "VDPAU frame on a non-Linux build without a readback consumer \
             (VDPAU is X11/Linux-only; the zero-copy GL mapper stays OUT \
             per the 2026-10-13 VDPAU verdict)"
                .into(),
        ))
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
fn hwaccel_format_flagged(fmt: i32) -> bool {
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

// ── NVDEC handle + layout readers (Linux/CUDA) ──────────────────────────────
//
// The `Nvdec` handle variant keeps its single-field shape on purpose:
// `interop/src/linux_nvdec_vulkan.rs` destructures `Nvdec { cu_device_ptr }`
// exactly, and that file is owned by a sibling arm. The remaining
// decode-owned readback inputs travel in `NvdecFrameLayout` instead, with
// the same field names the interop `NvdecReadbackLayout` documents.

/// Prefix of FFmpeg's `AVCUDADeviceContext`
/// (`libavutil/hwcontext_cuda.h`: `cuda_ctx`, `stream`, `internal`).
///
/// `ffmpeg-sys-next` binds no CUDA hwcontext struct, so only the first
/// field is named here. Same prefix-declaration pattern as the D3D11VA
/// structs in `hw_accel.rs`. Never constructed in Rust. It aliases
/// FFmpeg-owned device memory.
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvCudaDeviceContextPrefix {
    /// `CUcontext` handle FFmpeg decodes with.
    cuda_ctx: *mut std::ffi::c_void,
}

/// Build the `Nvdec` handle from a live CUDA `AVFrame`.
///
/// Reads the luma `CUdeviceptr` from `data[0]`. A null pointer fails
/// closed. It never guesses a pointer value.
#[cfg(target_os = "linux")]
#[cfg(feature = "ffmpeg")]
pub(crate) fn nvdec_handle_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<HwSurfaceHandle, DecodeError> {
    if frame.data[0].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "CUDA frame with null luma device pointer (data[0])".into(),
        ));
    }
    Ok(HwSurfaceHandle::Nvdec {
        cu_device_ptr: frame.data[0] as usize as u64,
    })
}

/// Build the decode-owned NVDEC readback layout from a live CUDA `AVFrame`.
///
/// Reads the chroma `CUdeviceptr` (`data[1]`), the device pitches
/// (`linesize[0..2]`), the plane format, and the decode CUDA context. Null
/// plane pointers and non-positive pitches fail closed. Width/pitch
/// coherence stays with the readback planner, which owns the format gate.
/// The context and plane format come from the frame's `hw_frames_ctx`
/// chain when reachable; else the layout reports no context and the frame
/// format. A missing context refuses the copy downstream. It never blocks
/// the layout build.
#[cfg(feature = "ffmpeg")]
pub(crate) fn nvdec_layout_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<NvdecFrameLayout, DecodeError> {
    if frame.data[1].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "CUDA frame with null chroma device pointer (data[1])".into(),
        ));
    }
    let mut src_pitches = [0usize; 2];
    for plane in 0..2 {
        let linesize = frame.linesize[plane];
        if linesize <= 0 {
            return Err(DecodeError::SurfaceExtract(format!(
                "CUDA frame reports invalid linesize {linesize} on plane {plane}"
            )));
        }
        src_pitches[plane] = linesize as usize;
    }
    let (pix_fmt, cuda_context) = nvdec_ctx_and_sw_format(frame);
    Ok(NvdecFrameLayout {
        pix_fmt,
        chroma_device_ptr: frame.data[1] as usize as u64,
        src_pitches,
        cuda_context,
    })
}

/// Read the plane format and decode CUDA context through the frame's
/// `hw_frames_ctx` chain.
///
/// Chain: `AVFrame.hw_frames_ctx` → `AVHWFramesContext` (`sw_format`,
/// `device_ctx`) → `AVHWDeviceContext.hwctx` → `AVCUDADeviceContext`
/// (`cuda_ctx` first field). Every link is null-checked. Unreachable links
/// yield the frame format and no context. They never trap.
#[cfg(feature = "ffmpeg")]
fn nvdec_ctx_and_sw_format(frame: &ffmpeg_sys_next::AVFrame) -> (i32, Option<u64>) {
    // SAFETY: every pointer is null-checked before dereference. The caller
    // guarantees the frame (and its referenced frames context) outlives
    // the call. Only reads occur. No writes occur.
    unsafe {
        let frames_ref = frame.hw_frames_ctx;
        if frames_ref.is_null() {
            return (frame.format, None);
        }
        let fctx = (*frames_ref).data as *mut ffmpeg_sys_next::AVHWFramesContext;
        if fctx.is_null() {
            return (frame.format, None);
        }
        // `fctx` aliases FFmpeg-owned frames-context memory. `sw_format`
        // is a plain enum field. Reading it cannot trap.
        let sw_format = (*fctx).sw_format as i32;
        let pix_fmt = if sw_format >= 0 {
            sw_format
        } else {
            frame.format
        };
        let dev = (*fctx).device_ctx;
        if dev.is_null() {
            return (pix_fmt, None);
        }
        let hwctx = (*dev).hwctx as *mut AvCudaDeviceContextPrefix;
        if hwctx.is_null() {
            return (pix_fmt, None);
        }
        let ctx = (*hwctx).cuda_ctx;
        if ctx.is_null() {
            return (pix_fmt, None);
        }
        (pix_fmt, Some(ctx as usize as u64))
    }
}

// ── Tier-2 materialise: HwFrame::Software → CpuFrame ──────────────────────────
//
// (Tier-1 design, §5 + §11 step 1.) The `Software` handle above carries only
// dimensions + format; the `AVFrame` bytes stay behind the decode crate wall,
// kept alive by `_drop_guard`. This method materialises an owned `CpuFrame`
// from the live `AVFrame` (data + linesize + format) while the drop guard is
// still attached, so the copy is always lifetime-safe: the guard (an
// `AvFrameGuard` holding a cloned `AVFrame`) lives in the same `HwFrame` and
// cannot drop before `&self` ends.
//
// Lazily copying here (rather than eagerly in `extract_frame`) avoids a
// per-frame memcpy for software frames that are never uploaded. HW-surface
// handles are rejected: their bytes come from the per-row Tier-1 readback
// arms (sibling steps), never from this path.

#[cfg(feature = "ffmpeg")]
impl HwFrame {
    /// Materialise an owned [`CpuFrame`] from a software-decoded frame.
    ///
    /// Copies the NV12/P010 planes (with their native strides) out of the
    /// live `AVFrame` behind `_drop_guard`; colour metadata and PTS are
    /// cloned through unchanged. Returns `DecodeError::SurfaceExtract` for
    /// HW-surface handles and for software formats outside NV12/P010.
    pub fn to_cpu_frame(&self) -> Result<CpuFrame, DecodeError> {
        use crate::hw_frame::copy_cpu_planes;

        let (width, height, _pix_fmt) = match &self.handle {
            HwSurfaceHandle::Software {
                width,
                height,
                pix_fmt,
            } => (*width, *height, *pix_fmt),
            _ => {
                return Err(DecodeError::SurfaceExtract(
                    "to_cpu_frame supports HwSurfaceHandle::Software only \
                     (HW surfaces use the per-row Tier-1 readback arms)"
                        .into(),
                ));
            }
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        let av_frame = unsafe { &*av_guard.frame };
        debug_assert_eq!(av_frame.width as u32, width);
        debug_assert_eq!(av_frame.height as u32, height);

        let (planes, strides) = copy_cpu_planes(av_frame)?;
        CpuFrame::new(
            width,
            height,
            av_frame.format,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }

    /// Materialise an owned [`CpuFrame`] from a software-decoded frame,
    /// accepting planar YUV420P via an NV12 repack (Tier-2 retry entry).
    ///
    /// Tier-2 MPEG-4 arm (docs/38 item 1): MPEG-4 software-decodes to planar
    /// YUV420P, which [`to_cpu_frame`][HwFrame#method.to_cpu_frame] rejects
    /// (NV12/P010 gate), so the Tier-2 D3D11 upload arm fell to passthrough
    /// with no video. This entry accepts exactly one more input — YUV420P —
    /// repacked to NV12 through
    /// [`copy_yuv420p_planes_as_nv12`][crate::hw_frame::copy_yuv420p_planes_as_nv12]
    /// (scalar inverse of the ported `split_semiplanar` kernel,
    /// `decode/tests/mpv_repack.rs`) into compact strides, with colour
    /// metadata and PTS cloned through unchanged. Every other input
    /// delegates to [`to_cpu_frame`][HwFrame#method.to_cpu_frame] verbatim,
    /// so NV12/P010 bytes and all rejects (non-software handles, missing
    /// guard, unsupported formats, bad dimensions) are identical to today —
    /// no behaviour change for already-working inputs.
    pub fn cpu_frame_from_software(&self) -> Result<CpuFrame, DecodeError> {
        use crate::hw_frame::copy_yuv420p_planes_as_nv12;

        let (width, height, _) = match &self.handle {
            HwSurfaceHandle::Software {
                width,
                height,
                pix_fmt,
            } => (*width, *height, *pix_fmt),
            _ => {
                return Err(DecodeError::SurfaceExtract(
                    "to_cpu_frame supports HwSurfaceHandle::Software only \
                     (HW surfaces use the per-row Tier-1 readback arms)"
                        .into(),
                ));
            }
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow) —
        // the same borrow `to_cpu_frame` takes.
        let av_frame = unsafe { &*av_guard.frame };
        if av_frame.format != CpuFrame::PIX_FMT_YUV420P {
            // NV12/P010 bytes and every other reject path: verbatim
            // delegation, so bytes and error strings match `to_cpu_frame`.
            return self.to_cpu_frame();
        }
        debug_assert_eq!(av_frame.width as u32, width);
        debug_assert_eq!(av_frame.height as u32, height);

        let (planes, strides) = copy_yuv420p_planes_as_nv12(av_frame)?;
        CpuFrame::new(
            width,
            height,
            CpuFrame::PIX_FMT_NV12,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }

    /// Build the decode-owned NVDEC readback layout for this frame.
    ///
    /// Reads the chroma device pointer, device pitches, plane format, and
    /// decode CUDA context out of the live `AVFrame` behind `_drop_guard`
    /// (see [`nvdec_layout_from_frame`]). The caller maps the result field
    /// by field onto the interop row's `NvdecReadbackLayout`
    /// (`interop/src/linux_nvdec_vulkan.rs`). Returns
    /// `DecodeError::SurfaceExtract` for non-`Nvdec` handles, for a missing
    /// guard, and for null planes or bad pitches.
    // Linux-only arm. `HwSurfaceHandle::Nvdec` is `#[cfg(target_os = "linux")]`
    // in hw_frame.rs, so this method needs the same axis. Gating only on
    // `feature = "ffmpeg"` broke `cargo check -p engine-decode --features ffmpeg`
    // on Windows (check 3 of scripts/windows/verify.ps1) with
    // "no variant named `Nvdec`". Platform and feature are separate gates.
    #[cfg(target_os = "linux")]
    pub fn nvdec_layout(&self) -> Result<NvdecFrameLayout, DecodeError> {
        let HwSurfaceHandle::Nvdec { .. } = &self.handle else {
            return Err(DecodeError::SurfaceExtract(
                "nvdec_layout supports HwSurfaceHandle::Nvdec only \
                 (HW surfaces use the per-row Tier-1 readback arms)"
                    .into(),
            ));
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        let av_frame = unsafe { &*av_guard.frame };
        nvdec_layout_from_frame(av_frame)
    }

    /// Download this frame's `VdpVideoSurface` to an owned [`CpuFrame`]
    /// (VDPAU readback-first arm, Tier 1).
    ///
    /// Runs the generic `av_hwframe_transfer_data` download against the live
    /// `AVFrame` behind `_drop_guard` (see [`vdpau_transfer_to_cpu`]), then
    /// converges on the shared carrier: colour metadata and PTS are cloned
    /// through unchanged, and the byte layout obeys the same `CpuFrame`
    /// contract the shared `render_software_upload` tail consumes. Returns
    /// `DecodeError::SurfaceExtract` for non-`Vdpau` handles, for a missing
    /// guard, and for every transfer failure (no VDPAU hardware here means
    /// every live-surface call fails closed — never faked green).
    // Linux-only arm, same reason as `nvdec_layout` above.
    #[cfg(target_os = "linux")]
    pub fn vdpau_readback(&self) -> Result<CpuFrame, DecodeError> {
        let HwSurfaceHandle::Vdpau { .. } = &self.handle else {
            return Err(DecodeError::SurfaceExtract(
                "vdpau_readback supports HwSurfaceHandle::Vdpau only \
                 (software frames use to_cpu_frame; other HW surfaces use \
                 their own per-row Tier-1 readback arms)"
                    .into(),
            ));
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        // This is the same lifetime constraint the VAAPI row documents:
        // the live frame stays behind the guard and decode is read-only
        // for this arm — the returned `Vec`s are independent copies.
        let av_frame = unsafe { &*av_guard.frame };
        let (pix_fmt, planes, strides) = vdpau_transfer_to_cpu(av_frame)?;
        CpuFrame::new(
            av_frame.width as u32,
            av_frame.height as u32,
            pix_fmt,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }
}

// ── Tier-1 download: VDPAU surface → CPU planes ──────────────────────────────
//
// (VDPAU readback-first arm, docs/04-decisions.md 2026-10-13 VDPAU entry.)
// Bytes leave the `VdpVideoSurface` through FFmpeg's generic HW→SW download
// `av_hwframe_transfer_data` (`libavutil/hwcontext.h:401`): allocate a
// destination `AVFrame` in a transfer-listed software format (NV12
// preferred, P010 second — the v1 `CpuFrame` gate), run the transfer with
// `flags = 0`, then copy the planes out with the existing
// `copy_cpu_planes` helper so the bytes converge on `CpuFrame` and the
// shared `render_software_upload` tail. No upload code is built here.
//
// `VdpVideoSurfaceGetBitsYCbCr` is the documented box-gated alternative:
// it needs the libvdpau link (a new system dependency this crate must not
// add — and `ldconfig` shows no libvdpau on this box), so it is recorded,
// never called. The generic transfer needs no VDPAU or X11 headers: only
// libavutil enums plus the two transfer functions, all bound by
// `ffmpeg-sys-next`.
//
// Lifetime: `src` is borrowed; the caller (`HwFrame::vdpau_readback`) holds
// the `AvFrameGuard` across the call, so the surface (and its frames
// context) outlives the transfer. The returned `Vec`s are independent
// copies. Every failure is `DecodeError::SurfaceExtract` with the FFmpeg
// return code or the missing link named.

/// Download a live VDPAU `AVFrame` to owned CPU planes.
///
/// Returns `(pix_fmt, planes, strides)` for the transfer-picked software
/// format; the caller builds the `CpuFrame` (supplying colour + PTS).
#[cfg(feature = "ffmpeg")]
pub(crate) fn vdpau_transfer_to_cpu(
    src: &ffmpeg_sys_next::AVFrame,
) -> Result<(i32, [Vec<u8>; 2], [usize; 2]), DecodeError> {
    use ffmpeg_sys_next::*;

    if src.format != AVPixelFormat::AV_PIX_FMT_VDPAU as i32 {
        return Err(DecodeError::SurfaceExtract(format!(
            "vdpau_transfer_to_cpu needs AV_PIX_FMT_VDPAU, got format {}",
            src.format,
        )));
    }
    if src.data[3].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "VDPAU download with null surface id (data[3])".into(),
        ));
    }
    if src.width <= 0 || src.height <= 0 {
        return Err(DecodeError::SurfaceExtract(format!(
            "VDPAU download with invalid dimensions {}x{}",
            src.width, src.height,
        )));
    }
    if src.hw_frames_ctx.is_null() {
        // Without the frames context there is no device chain for the
        // backend to download through. Fail closed before any FFmpeg call.
        return Err(DecodeError::SurfaceExtract(
            "VDPAU download with no hw_frames_ctx (device chain unreachable)".into(),
        ));
    }

    // SAFETY: every pointer below is null-checked before dereference; `src`
    // (and its referenced frames context) outlives this call by the
    // caller's guard. `dst` is owned by us and freed on every path.
    unsafe {
        // Pick the download format from the backend's transfer list
        // (`hwcontext.h:417-430`): NV12 first, P010 second (v1 CpuFrame
        // gate). Anything else fails closed as UnsupportedFormat.
        let mut formats: *mut AVPixelFormat = std::ptr::null_mut();
        let list_ret = av_hwframe_transfer_get_formats(
            src.hw_frames_ctx,
            AVHWFrameTransferDirection::AV_HWFRAME_TRANSFER_DIRECTION_FROM,
            &mut formats,
            0,
        );
        if list_ret < 0 || formats.is_null() {
            return Err(DecodeError::SurfaceExtract(format!(
                "av_hwframe_transfer_get_formats(VDPAU) failed (ret={list_ret})"
            )));
        }
        let mut picked: Option<AVPixelFormat> = None;
        let mut p = formats;
        while *p != AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == AVPixelFormat::AV_PIX_FMT_NV12 && picked.is_none() {
                picked = Some(*p);
                break; // NV12 preferred: stop at first sight.
            }
            if *p == AVPixelFormat::AV_PIX_FMT_P010LE && picked.is_none() {
                picked = Some(*p); // Keep scanning: NV12 may come later.
            }
            p = p.add(1);
        }
        av_free(formats as *mut std::ffi::c_void);
        let dst_fmt = picked.ok_or_else(|| {
            DecodeError::SurfaceExtract(
                "VDPAU transfer lists no NV12/P010 download format (v1 CpuFrame gate)".into(),
            )
        })?;

        let dst = av_frame_alloc();
        if dst.is_null() {
            return Err(DecodeError::SurfaceExtract(
                "av_frame_alloc failed for VDPAU download destination (OOM)".into(),
            ));
        }
        // From here every failure path frees `dst`.
        let result: Result<(i32, [Vec<u8>; 2], [usize; 2]), DecodeError> = (|| {
            (*dst).format = dst_fmt as i32;
            (*dst).width = src.width;
            (*dst).height = src.height;
            let ret = av_hwframe_transfer_data(dst, src as *const AVFrame, 0);
            if ret < 0 {
                return Err(DecodeError::SurfaceExtract(format!(
                    "av_hwframe_transfer_data(VDPAU→{}) failed (ret={ret})",
                    dst_fmt as i32,
                )));
            }
            let (planes, strides) = crate::hw_frame::copy_cpu_planes(&*dst)?;
            Ok((dst_fmt as i32, planes, strides))
        })();
        av_frame_free(&mut (dst as *mut AVFrame));
        result
    }
}

// ── AVCodecID transmute helper ───────────────────────────────────────────────

// We store codec_id as u32 in StreamInfo; transmuting back to AVCodecID is
// safe because avcodec stores exactly those u32 values.
#[cfg(feature = "ffmpeg")]
impl VideoDecoder {
    fn time_base_for_stream(demuxer: &Demuxer, stream_idx: i32) -> ffmpeg_sys_next::AVRational {
        use ffmpeg_sys_next::AVRational;
        let fmt_ctx = demuxer.as_ptr();
        unsafe {
            let st = *(*fmt_ctx).streams.add(stream_idx as usize);
            (*st).time_base
        }
    }
}

// Re-export constructor helper
#[cfg(feature = "ffmpeg")]
impl VideoDecoder {
    // (time_base was inlined into open(); this stub silences dead_code)
    #[allow(dead_code)]
    fn _time_base(&self) -> ffmpeg_sys_next::AVRational {
        self.time_base
    }
}

// ── Tier-2 materialise tests (§10.3 + synthetic-AVFrame copy tests) ───────────

/// All tests in this module need the `ffmpeg` feature (live `AVFrame`s).
#[cfg(all(test, feature = "ffmpeg"))]
mod cpu_frame_materialise_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    /// Allocate a writable software `AVFrame` of `pix_fmt`/`w`/`h` and fill
    /// both planes with position-dependent bytes.
    ///
    /// Returns an owned frame pointer; the caller must wrap it in an
    /// `AvFrameGuard` (which frees it).
    unsafe fn synthetic_av_frame(
        pix_fmt: ffmpeg_sys_next::AVPixelFormat,
        w: i32,
        h: i32,
        bpp: usize,
    ) -> *mut ffmpeg_sys_next::AVFrame {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output; all pointer ops below stay
        // within the `av_frame_get_buffer` allocation (`linesize * rows`).
        unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = pix_fmt as i32;
            (*f).width = w;
            (*f).height = h;
            assert_eq!(av_frame_get_buffer(f, 0), 0, "av_frame_get_buffer failed");
            // av_frame_get_buffer guarantees writable data pointers.
            assert_eq!(av_frame_make_writable(f), 0);
            let row_bytes = w as usize * bpp;
            for plane in 0..2 {
                let rows = if plane == 0 { h } else { h / 2 } as usize;
                let stride = (*f).linesize[plane] as usize;
                assert!(stride >= row_bytes, "unexpected linesize {stride}");
                for y in 0..rows {
                    let dst = (*f).data[plane].add(y * stride);
                    for x in 0..row_bytes {
                        // Readable pattern: (linear index * 7 + 1) % 256.
                        *dst.add(x) = (((y * stride + x) * 7 + 1) % 256) as u8;
                    }
                }
            }
            f
        }
    }

    /// Wrap a raw frame pointer the way `extract_frame` does and materialise.
    fn materialise_from_raw(
        frame: *mut ffmpeg_sys_next::AVFrame,
        pix_fmt: i32,
        w: u32,
        h: u32,
    ) -> Result<CpuFrame, DecodeError> {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt,
            },
            1000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        hw.to_cpu_frame()
    }

    #[test]
    fn materialise_nv12_from_synthetic_avframe() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame =
            unsafe { synthetic_av_frame(AVPixelFormat::AV_PIX_FMT_NV12, w as i32, h as i32, 1) };
        let cpu =
            materialise_from_raw(frame, CpuFrame::PIX_FMT_NV12, w, h).expect("NV12 materialise");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 1000);
        assert!(cpu.strides[0] >= w as usize);
        assert_eq!(cpu.planes[0].len(), cpu.strides[0] * h as usize);
        assert_eq!(cpu.planes[1].len(), cpu.strides[1] * h as usize / 2);
        // Spot-check copied content against the fill pattern (stride-aware).
        for (y, plane_rows) in [(0u32, h), (h - 1, h), (0, h / 2)] {
            let plane = if plane_rows == h { 0 } else { 1 };
            let row = cpu.row(plane, y).expect("row in range");
            assert_eq!(row.len(), w as usize);
            let stride = cpu.strides[plane];
            for (x, b) in row.iter().enumerate() {
                assert_eq!(*b, (((y as usize * stride + x) * 7 + 1) % 256) as u8);
            }
        }
    }

    #[test]
    fn materialise_p010_from_synthetic_avframe() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame =
            unsafe { synthetic_av_frame(AVPixelFormat::AV_PIX_FMT_P010LE, w as i32, h as i32, 2) };
        let cpu =
            materialise_from_raw(frame, CpuFrame::PIX_FMT_P010, w, h).expect("P010 materialise");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        let row = cpu.row(0, 0).expect("luma row 0");
        assert_eq!(row.len(), w as usize * 2);
        let stride = cpu.strides[0];
        for (x, b) in row.iter().enumerate() {
            assert_eq!(*b, ((x * 7 + 1) % 256) as u8, "stride={stride}");
        }
    }

    /// Allocate a writable planar YUV420P `AVFrame` and fill all three planes
    /// with distinguishable position-dependent bytes (luma `(i*7+1)`, U
    /// `(i*5+2)`, V `(i*3+4)`, stride-aware like `synthetic_av_frame`).
    ///
    /// Returns an owned frame pointer; the caller must wrap it in an
    /// `AvFrameGuard` (which frees it).
    unsafe fn synthetic_yuv420p_frame(
        w: i32,
        h: i32,
    ) -> *mut ffmpeg_sys_next::AVFrame {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output; all pointer ops below stay
        // within the `av_frame_get_buffer` allocation (`linesize * rows`).
        unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*f).width = w;
            (*f).height = h;
            assert_eq!(av_frame_get_buffer(f, 0), 0, "av_frame_get_buffer failed");
            assert_eq!(av_frame_make_writable(f), 0);
            let strides = [
                (*f).linesize[0] as usize,
                (*f).linesize[1] as usize,
                (*f).linesize[2] as usize,
            ];
            for y in 0..h as usize {
                let dst = (*f).data[0].add(y * strides[0]);
                for x in 0..w as usize {
                    *dst.add(x) = (((y * strides[0] + x) * 7 + 1) % 256) as u8;
                }
            }
            for y in 0..h as usize / 2 {
                for (plane, mult, add) in [(1usize, 5usize, 2usize), (2, 3, 4)] {
                    let dst = (*f).data[plane].add(y * strides[plane]);
                    for x in 0..w as usize / 2 {
                        *dst.add(x) = (((y * strides[plane] + x) * mult + add) % 256) as u8;
                    }
                }
            }
            f
        }
    }

    /// Snapshot the source YUV420P content rows as the NV12 expectation:
    /// luma verbatim, chroma interleaved U,V per pair (the `CpuFrame` §5
    /// layout the repack must produce byte-exactly).
    ///
    /// SAFETY: `f` must be a live writable YUV420P `AVFrame` with `w`×`h`
    /// dimensions; reads `linesize * rows` bytes per plane.
    unsafe fn expect_nv12_from_yuv420p(
        f: *mut ffmpeg_sys_next::AVFrame,
        w: usize,
        h: usize,
    ) -> [Vec<u8>; 2] {
        unsafe {
            let f = &*f;
            let (ys, us, vs) = (
                f.linesize[0] as usize,
                f.linesize[1] as usize,
                f.linesize[2] as usize,
            );
            let mut luma = Vec::with_capacity(w * h);
            for y in 0..h {
                luma.extend_from_slice(std::slice::from_raw_parts(
                    f.data[0].add(y * ys),
                    w,
                ));
            }
            let mut chroma = Vec::with_capacity(w * h / 2);
            for y in 0..h / 2 {
                let urow =
                    std::slice::from_raw_parts(f.data[1].add(y * us), w / 2);
                let vrow =
                    std::slice::from_raw_parts(f.data[2].add(y * vs), w / 2);
                for (u, v) in urow.iter().zip(vrow.iter()) {
                    chroma.push(*u);
                    chroma.push(*v);
                }
            }
            [luma, chroma]
        }
    }

    /// Wrap a raw frame pointer the way `extract_frame` does and materialise
    /// through the Tier-2 retry entry.
    fn materialise_retry_from_raw(
        frame: *mut ffmpeg_sys_next::AVFrame,
        pix_fmt: i32,
        w: u32,
        h: u32,
    ) -> Result<CpuFrame, DecodeError> {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt,
            },
            2000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        hw.cpu_frame_from_software()
    }

    /// Dispatch contract for the Tier-2 D3D11 retry (`render_software`): a
    /// YUV420P software frame — what MPEG-4 SW decode vends — is rejected by
    /// `to_cpu_frame` (the docs/38 item-1 gap) and accepted by
    /// `cpu_frame_from_software` as byte-exact NV12 with compact strides and
    /// cloned PTS. This is the exact condition the playback retry keys on
    /// (`to_cpu_frame` Err → retry → upload instead of passthrough).
    #[test]
    fn yuv420p_retry_engages_where_to_cpu_frame_fails() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is snapshotted then immediately moved into an
        // `AvFrameGuard`.
        let frame = unsafe { synthetic_yuv420p_frame(w as i32, h as i32) };
        let expected = unsafe { expect_nv12_from_yuv420p(frame, w as usize, h as usize) };
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt: AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            },
            2000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        let gap = hw
            .to_cpu_frame()
            .expect_err("YUV420P must fail the NV12/P010 gate");
        assert!(
            gap.to_string().contains("unsupported"),
            "unexpected gap error: {gap}"
        );
        let cpu = hw
            .cpu_frame_from_software()
            .expect("YUV420P repack must succeed");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [w as usize, w as usize]);
        assert_eq!(cpu.planes, expected);
        assert_eq!(cpu.pts_us, 2000);
    }

    /// Odd-dimension YUV420P is rejected by the retry (the NV12 carrier
    /// needs even dims) — a new input class, so a new message, but still
    /// fail-closed, never a truncated plane.
    #[test]
    fn yuv420p_retry_rejects_odd_dimensions() {
        use ffmpeg_sys_next::AVPixelFormat;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame = unsafe { synthetic_yuv420p_frame(63, 48) };
        let err = materialise_retry_from_raw(
            frame,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            63,
            48,
        )
        .expect_err("odd-width YUV420P must be rejected");
        assert!(
            err.to_string().contains("even"),
            "unexpected error: {err}"
        );
    }

    /// No behaviour change for already-working inputs: on NV12 and P010
    /// frames `cpu_frame_from_software` returns carriers identical to
    /// `to_cpu_frame` (format, strides, and every byte).
    #[test]
    fn retry_parity_for_nv12_and_p010() {
        use ffmpeg_sys_next::AVPixelFormat;
        for (fmt, pix_fmt, bpp) in [
            (AVPixelFormat::AV_PIX_FMT_NV12, CpuFrame::PIX_FMT_NV12, 1),
            (
                AVPixelFormat::AV_PIX_FMT_P010LE,
                CpuFrame::PIX_FMT_P010,
                2,
            ),
        ] {
            let w = 64u32;
            let h = 48u32;
            // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
            let frame = unsafe { synthetic_av_frame(fmt, w as i32, h as i32, bpp) };
            let hw = HwFrame::new(
                HwSurfaceHandle::Software {
                    width: w,
                    height: h,
                    pix_fmt,
                },
                1000,
                0,
                w,
                h,
                0,
                ColorMetadata::default(),
            )
            .with_drop_guard(Arc::new(AvFrameGuard { frame }));
            let direct = hw.to_cpu_frame().expect("NV12/P010 direct path");
            let retry = hw
                .cpu_frame_from_software()
                .expect("NV12/P010 retry path");
            assert_eq!(direct.pix_fmt, retry.pix_fmt);
            assert_eq!(direct.strides, retry.strides);
            assert_eq!(direct.planes, retry.planes);
            assert_eq!(direct.pts_us, retry.pts_us);
        }
    }

    /// Rejection matrix unchanged: every input `to_cpu_frame` rejects,
    /// `cpu_frame_from_software` rejects with the IDENTICAL string (verbatim
    /// delegation) — packed RGB24, single-plane GRAY8, and a guard-less
    /// software frame (no live AVFrame).
    #[test]
    fn rejection_matrix_unchanged_for_other_formats() {
        use ffmpeg_sys_next::*;
        for pix_fmt in [
            AVPixelFormat::AV_PIX_FMT_RGB24 as i32,
            AVPixelFormat::AV_PIX_FMT_GRAY8 as i32,
        ] {
            // SAFETY: freshly allocated frame, immediately moved into an
            // `AvFrameGuard`. No pixel buffer: the format gate rejects
            // before any byte is read.
            let frame = unsafe {
                let f = av_frame_alloc();
                assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
                (*f).format = pix_fmt;
                (*f).width = 64;
                (*f).height = 48;
                f
            };
            let hw = HwFrame::new(
                HwSurfaceHandle::Software {
                    width: 64,
                    height: 48,
                    pix_fmt,
                },
                0,
                0,
                64,
                48,
                0,
                ColorMetadata::default(),
            )
            .with_drop_guard(Arc::new(AvFrameGuard { frame }));
            let direct = hw.to_cpu_frame().expect_err("non-v1 format");
            let retry = hw.cpu_frame_from_software().expect_err("non-v1 format");
            assert_eq!(
                direct.to_string(),
                retry.to_string(),
                "pix_fmt={pix_fmt}: retry must reject identically"
            );
        }
        // Guard-less software frame: identical "no live AVFrame" diagnostic.
        let bare = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        assert_eq!(
            bare.to_cpu_frame().expect_err("no guard").to_string(),
            bare.cpu_frame_from_software()
                .expect_err("no guard")
                .to_string(),
        );
    }

    /// `to_cpu_frame` rejects non-software handles (HW bytes belong to the
    /// Tier-1 readback arms, never this path).
    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_hw_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 0,
                drm_device_fd: -1,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw
            .to_cpu_frame()
            .expect_err("Vaapi handle must be rejected");
        assert!(
            err.to_string().contains("Software"),
            "unexpected error: {err}"
        );
    }

    /// Directory for generated fixtures: workspace `target/` (gitignored,
    /// never committed), namespaced by pid for parallel-test safety.
    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("cpuframe_fixtures_{}", std::process::id()))
    }

    /// §10.3: decode a lavfi-generated NV12 fixture through the real software
    /// decoder and materialise a `CpuFrame` from the live `AVFrame`.
    #[test]
    fn extract_from_lavfi_nv12_fixture() {
        use std::process::Command;

        let dir = fixture_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("nv12.mkv");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-pix_fmt", "nv12", "-c:v", "rawvideo"])
            .arg(&clip)
            .status();
        let status = match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => s,
        };
        assert!(status.success(), "ffmpeg NV12 fixture encode failed");
        // rawvideo-in-Matroska must demux back as NV12 (verified by hand;
        // P010 does NOT round-trip through containers — covered synthetically).
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = match VideoDecoder::open(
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
        let mut cpu: Option<CpuFrame> = None;
        while cpu.is_none() {
            match dec.decode_one_frame() {
                Ok(Some(frame)) => {
                    assert_eq!((frame.width, frame.height), (64, 48));
                    match &frame.handle {
                        HwSurfaceHandle::Software { pix_fmt, .. } => {
                            assert_eq!(*pix_fmt, CpuFrame::PIX_FMT_NV12);
                        }
                        _ => panic!("expected Software handle, got {:?}", frame.handle),
                    }
                    cpu = Some(frame.to_cpu_frame().expect("materialise live frame"));
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = std::fs::remove_file(&clip);
                    panic!("decode failed: {e}");
                }
            }
        }
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
        let cpu = cpu.expect("fixture produced no frames");
        assert_eq!((cpu.width, cpu.height), (64, 48));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert!(cpu.strides[0] >= 64);
        assert_eq!(cpu.planes[0].len(), cpu.strides[0] * 48);
        assert_eq!(cpu.planes[1].len(), cpu.strides[1] * 24);
        assert_eq!(cpu.row(0, 0).map(|r| r.len()), Some(64));
        // testsrc output is real picture content, never all-black.
        let luma_sum: u64 = cpu.planes[0].iter().map(|&b| b as u64).sum();
        assert!(luma_sum > 0, "luma plane is unexpectedly all zero");
    }

    /// §10.3 (Tier-2 MPEG-4 arm, docs/38 item 1): a lavfi-generated MPEG-4
    /// fixture software-decodes to planar YUV420P — the exact P1 gap shape.
    /// `to_cpu_frame` must reject it (NV12/P010 gate) while
    /// `cpu_frame_from_software` yields a compact NV12 `CpuFrame` with real
    /// picture content. Skips gracefully without the ffmpeg CLI or the
    /// mpeg4 encoder (same discipline as the NV12 fixture test above).
    #[test]
    fn extract_from_lavfi_mpeg4_yuv420p_fixture() {
        use std::process::Command;

        // Own subdirectory: the NV12 fixture test above shares the pid
        // namespace, and both tests run in parallel — a shared dir races
        // `remove_dir` against the sibling's encode/decode.
        let dir = fixture_dir().join("mpeg4");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("yuv420p.mp4");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-c:v", "mpeg4", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        let status = match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => s,
        };
        if !status.success() {
            eprintln!("SKIP: mpeg4 encoder missing");
            return;
        }
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = match VideoDecoder::open(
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
        let mut cpu: Option<CpuFrame> = None;
        while cpu.is_none() {
            match dec.decode_one_frame() {
                Ok(Some(frame)) => {
                    assert_eq!((frame.width, frame.height), (64, 48));
                    match &frame.handle {
                        HwSurfaceHandle::Software { pix_fmt, .. } => {
                            assert_eq!(
                                *pix_fmt,
                                CpuFrame::PIX_FMT_YUV420P,
                                "MPEG-4 SW decode must vend planar YUV420P"
                            );
                        }
                        _ => panic!("expected Software handle, got {:?}", frame.handle),
                    }
                    // The gap, pinned: the NV12/P010-only entry rejects.
                    let gap = frame
                        .to_cpu_frame()
                        .expect_err("YUV420P must fail the NV12/P010 gate");
                    assert!(
                        gap.to_string().contains("unsupported"),
                        "unexpected gap error: {gap}"
                    );
                    // The fix: the retry entry yields compact NV12.
                    cpu = Some(
                        frame
                            .cpu_frame_from_software()
                            .expect("YUV420P repack must succeed"),
                    );
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = std::fs::remove_file(&clip);
                    panic!("decode failed: {e}");
                }
            }
        }
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
        let cpu = cpu.expect("fixture produced no frames");
        assert_eq!((cpu.width, cpu.height), (64, 48));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [64, 64]);
        assert_eq!(cpu.planes[0].len(), 64 * 48);
        assert_eq!(cpu.planes[1].len(), 64 * 24);
        let luma_sum: u64 = cpu.planes[0].iter().map(|&b| b as u64).sum();
        assert!(luma_sum > 0, "luma plane is unexpectedly all zero");
    }
}

// ── D3D11VA pool + gate tests (Blocker A acceptance) ─────────────────────────
//
// Headless: pure functions only — no FFmpeg, no GPU, no Windows. These run in
// the stub suite (`cargo test --workspace --no-default-features`) via the
// `any(test, ...)` gate on the helpers above.

#[cfg(test)]
mod d3d11_pool_tests {
    use super::*;
    use crate::hw_frame::CpuFrame;

    #[test]
    fn generic_pool_matches_d3d11_name() {
        // The shared formula feeds every HW kind; the D3D11VA name stays a
        // thin alias for its existing importers.
        for (codec, channel, output, held) in
            [(10, 4, 2, 2), (10, 1, 0, 1), (0, 4, 2, 2), (24, 8, 3, 2)]
        {
            assert_eq!(
                hw_frames_pool_size(codec, channel, output, held),
                d3d11_pool_size(codec, channel, output, held)
            );
            assert_eq!(
                hw_extra_frames(channel, output, held),
                d3d11_extra_frames(channel, output, held)
            );
        }
    }

    #[test]
    fn pool_formula_counts_every_pinning_stage() {
        // Non-floor case: extra = channel + render + output + held
        // + transient + 1 = 4 + 1 + 2 + 2 + 2 + 1 = 12 (≥ 6).
        // Final = codec + extra - 1 = 10 + 12 - 1 = 21.
        assert_eq!(d3d11_pool_size(10, 4, 2, 2), 21);
        // Floor case: 1 + 1 + 0 + 0 + 2 + 1 = 5 < 6 → mpv's default 6.
        assert_eq!(d3d11_pool_size(10, 1, 0, 0), 15);
        // Engine defaults, tied to named constants:
        // 8 + 1 + 3 + 2 + 2 + 1 = 17 → pool = 10 + 17 - 1 = 26.
        assert_eq!(
            d3d11_pool_size(
                10,
                D3D11_OUTPUT_QUEUE_DEPTH,
                D3D11_RENDER_QUEUE_DEPTH,
                D3D11_MAX_EMBEDDER_HELD
            ),
            26
        );
        // Dynamic pool (codec reports 0) passes through untouched — mpv
        // `vd_lavc.c:997` guards the `+=` identically.
        assert_eq!(d3d11_pool_size(0, 4, 2, 2), 0);
        // The floor is mpv's HWDEC_EXTRA_FRAMES (`vd_lavc.c:73`), not ours.
        assert_eq!(D3D11_MIN_EXTRA_FRAMES, 6);
        // Pin the named inputs non-degenerate so emptying one can never stay
        // green (docs/20 §3.3: pin the positive side).
        assert!(D3D11_OUTPUT_QUEUE_DEPTH > 0);
        assert!(D3D11_RENDER_QUEUE_DEPTH > 0);
        assert!(D3D11_MAX_EMBEDDER_HELD > 0);
        assert_eq!(D3D11_RENDER_HELD, 1);
        assert_eq!(D3D11_TRANSIENT_HEADROOM, 2);
        assert_eq!(d3d11_extra_frames(0, 0, 0), D3D11_MIN_EXTRA_FRAMES);
    }

    #[test]
    fn gate_matrix_shader_resource_refine() {
        // mpv `video/d3d.c:144-156` — only planar YUV420P (which maps to
        // `420_OPAQUE`) skips the SHADER_RESOURCE refine; every real decode
        // format needs it.
        assert!(!d3d11_needs_shader_resource(AV_PIX_FMT_YUV420P_I32));
        assert!(d3d11_needs_shader_resource(CpuFrame::PIX_FMT_NV12));
        assert!(d3d11_needs_shader_resource(CpuFrame::PIX_FMT_P010));
    }

    /// The `YUV420P == 0` literal must match the FFmpeg headers (drift guard
    /// for the stub-build literal, same pattern as `CpuFrame::PIX_FMT_*`).
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn yuv420p_const_matches_ffmpeg() {
        assert_eq!(
            AV_PIX_FMT_YUV420P_I32,
            ffmpeg_sys_next::AVPixelFormat::AV_PIX_FMT_YUV420P as i32
        );
    }
}

// ── NVDEC extraction tests (headless slice) ─────────────────────────────────
//
// Real CUDA frames need an NVIDIA driver, so these tests drive the pure
// field readers with synthetic `AVFrame`s. Fake device pointers are only
// ever cast to integers, never dereferenced. The box-gated proof (live
// CUDA frame through extract into interop readback with pixel-compare)
// runs on an NVIDIA box.

/// All tests in this module need the `ffmpeg` feature (live `AVFrame`s).
#[cfg(all(test, feature = "ffmpeg"))]
mod nvdec_extract_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;

    const LUMA_PTR: u64 = 0x1000;
    const CHROMA_PTR: u64 = 0x2000;

    /// Synthetic CUDA `AVFrame` by value. No buffers are allocated. The
    /// readers only cast `data[i]` to integers, so fake non-null pointers
    /// are safe. `hw_frames_ctx` stays null (no device on this box), so
    /// the layout reports no CUDA context.
    fn synthetic_cuda_frame() -> ffmpeg_sys_next::AVFrame {
        // SAFETY: `zeroed` is valid for a plain-data bindgen struct that
        // is never passed to FFmpeg. Only safe field reads occur below.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = ffmpeg_sys_next::AVPixelFormat::AV_PIX_FMT_CUDA as i32;
        frame.width = 64;
        frame.height = 48;
        frame.data[0] = LUMA_PTR as *mut u8;
        frame.data[1] = CHROMA_PTR as *mut u8;
        frame.linesize[0] = 128;
        frame.linesize[1] = 128;
        frame
    }

    /// The CUDA format value must differ from every software format the
    /// old code could misclassify. `AV_PIX_FMT_CUDA >= 0` once fell into
    /// the software arm. The new arm claims it first.
    #[test]
    fn cuda_format_shadows_no_software_format() {
        use ffmpeg_sys_next::AVPixelFormat;
        let cuda = AVPixelFormat::AV_PIX_FMT_CUDA as i32;
        assert!(cuda >= 0, "CUDA format must be non-negative");
        for sw in [
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(cuda, sw, "CUDA arm must not claim software format {sw}");
        }
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_builds_luma_ptr() {
        let frame = synthetic_cuda_frame();
        let handle = nvdec_handle_from_frame(&frame).expect("valid CUDA frame");
        match handle {
            HwSurfaceHandle::Nvdec { cu_device_ptr } => {
                assert_eq!(cu_device_ptr, LUMA_PTR);
            }
            _ => panic!("expected Nvdec handle, got {handle:?}"),
        }
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_rejects_null_luma() {
        let mut frame = synthetic_cuda_frame();
        frame.data[0] = std::ptr::null_mut();
        let err = nvdec_handle_from_frame(&frame).expect_err("null luma must fail");
        assert!(
            err.to_string().contains("data[0]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn layout_plumbing_on_synthetic_frame() {
        use ffmpeg_sys_next::AVPixelFormat;
        let frame = synthetic_cuda_frame();
        let layout = nvdec_layout_from_frame(&frame).expect("valid CUDA frame");
        assert_eq!(layout.chroma_device_ptr, CHROMA_PTR);
        assert_eq!(layout.src_pitches, [128, 128]);
        // No device chain on this box, so the frame format stands in and
        // no context is reported. The readback planner rejects the
        // non-NV12/P010 format downstream. It never copies blind.
        assert_eq!(layout.pix_fmt, AVPixelFormat::AV_PIX_FMT_CUDA as i32);
        assert_eq!(layout.cuda_context, None);
    }

    #[test]
    fn layout_rejects_null_chroma() {
        let mut frame = synthetic_cuda_frame();
        frame.data[1] = std::ptr::null_mut();
        let err = nvdec_layout_from_frame(&frame).expect_err("null chroma must fail");
        assert!(
            err.to_string().contains("data[1]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn layout_rejects_bad_linesize() {
        for bad in [0, -32] {
            let mut frame = synthetic_cuda_frame();
            frame.linesize[0] = bad;
            let err = nvdec_layout_from_frame(&frame).expect_err("bad pitch must fail");
            assert!(err.to_string().contains("linesize"), "pitch {bad}: {err}");
        }
    }

    /// The `HwFrame::nvdec_layout` method reads through the live drop
    /// guard exactly as the real path does (clone-backed guard, fake
    /// device pointers, no device chain).
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_reads_layout_through_live_guard() {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output. Fields are set directly.
        // Fake `data` pointers are never dereferenced. The guard frees it.
        let raw = unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = AVPixelFormat::AV_PIX_FMT_CUDA as i32;
            (*f).width = 64;
            (*f).height = 48;
            (*f).data[0] = LUMA_PTR as *mut u8;
            (*f).data[1] = CHROMA_PTR as *mut u8;
            (*f).linesize[0] = 128;
            (*f).linesize[1] = 128;
            f
        };
        let hw = HwFrame::new(
            HwSurfaceHandle::Nvdec {
                cu_device_ptr: LUMA_PTR,
            },
            2000,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame: raw }));
        let layout = hw.nvdec_layout().expect("guard-backed layout");
        assert_eq!(layout.chroma_device_ptr, CHROMA_PTR);
        assert_eq!(layout.src_pitches, [128, 128]);
        assert_eq!(layout.cuda_context, None);
    }

    /// Non-`Nvdec` handles are rejected before the guard is touched.
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_rejects_non_nvdec_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.nvdec_layout().expect_err("Software handle must fail");
        assert!(err.to_string().contains("Nvdec"), "unexpected error: {err}");
    }

    /// An `Nvdec` handle without a live guard fails closed. It never
    /// reads freed memory.
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_needs_live_guard() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Nvdec {
                cu_device_ptr: LUMA_PTR,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.nvdec_layout().expect_err("missing guard must fail");
        assert!(
            err.to_string().contains("drop guard"),
            "unexpected error: {err}"
        );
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

// ── MediaCodec probe-order tests (Android Phase 7 decode-shape slice) ─────────
//
// Headless AND stub-build: `MediacodecProbeTier` is pure (no FFmpeg types, no
// GPU, no NDK). These run in both suites (`cargo test -p engine-decode` and
// `--features ffmpeg`).

#[cfg(test)]
mod mediacodec_probe_tests {
    use super::MediacodecProbeTier;
    use crate::HwAccelKind;

    #[test]
    fn order_is_readback_first_then_gated_zero_copy_then_software() {
        assert_eq!(
            MediacodecProbeTier::probe_order(),
            [
                MediacodecProbeTier::Readback,
                MediacodecProbeTier::ZeroCopy,
                MediacodecProbeTier::Software,
            ]
        );
    }

    #[test]
    fn only_zero_copy_is_box_gated() {
        assert!(!MediacodecProbeTier::Readback.is_box_gated());
        assert!(MediacodecProbeTier::ZeroCopy.is_box_gated());
        assert!(!MediacodecProbeTier::Software.is_box_gated());

        // The gate reason must name the missing oracle + proof so a future
        // reader knows exactly what closes it (docs/31 M4, §7.5).
        let reason = MediacodecProbeTier::ZeroCopy
            .box_gate_reason()
            .expect("gated tier names its proof");
        assert!(reason.contains("no mpv oracle"), "reason: {reason}");
        assert!(reason.contains("§7.5"), "reason: {reason}");
        assert!(MediacodecProbeTier::Readback.box_gate_reason().is_none());
        assert!(MediacodecProbeTier::Software.box_gate_reason().is_none());
    }

    #[test]
    fn decode_kind_per_tier() {
        // HW tiers decode with MediaCodec; the ladder ends at software.
        assert_eq!(
            MediacodecProbeTier::Readback.decode_kind(),
            HwAccelKind::MediaCodec
        );
        assert_eq!(
            MediacodecProbeTier::ZeroCopy.decode_kind(),
            HwAccelKind::MediaCodec
        );
        assert_eq!(
            MediacodecProbeTier::Software.decode_kind(),
            HwAccelKind::Software
        );
    }

    #[test]
    fn kind_spelling_is_mpv_autoprobe_name() {
        // mpv `vd_lavc.c:280` probes exactly `"mediacodec"`; the Display
        // spelling must agree so logs and trial records match the oracle.
        assert_eq!(HwAccelKind::MediaCodec.to_string(), "mediacodec");
        assert_ne!(HwAccelKind::MediaCodec, HwAccelKind::Software);
    }
}

// ── MediaCodec negotiation tests (decode-shape slice) ─────────────────────────
//
// Headless: offer scans, callback mapping, gate behavior, and fail-closed
// diagnostics run without a GPU or NDK. Only the offered-plus-working-device
// path needs a real Android device (NDK surface + MediaCodec session) and
// stays a box-gated `#[ignore]`d proof below.

/// All tests in this module need the `ffmpeg` feature (FFmpeg types).
#[cfg(all(test, feature = "ffmpeg"))]
mod mediacodec_negotiation_tests {
    use super::*;
    use ffmpeg_sys_next::AVPixelFormat;

    /// Offer list ending in `AV_PIX_FMT_NONE`, as FFmpeg passes it.
    fn offered(formats: &[AVPixelFormat]) -> Vec<AVPixelFormat> {
        let mut v = formats.to_vec();
        v.push(AVPixelFormat::AV_PIX_FMT_NONE);
        v
    }

    #[test]
    fn offer_scan_claims_mediacodec_only() {
        let mc_only = offered(&[AVPixelFormat::AV_PIX_FMT_MEDIACODEC]);
        assert!(offer_contains(
            mc_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
        assert!(!offer_contains(
            mc_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));

        // Wanted format mid-list still matches (scan walks to NONE).
        let mixed = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
        ]);
        assert!(offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));

        // Empty and null lists never match, never trap.
        let empty = offered(&[]);
        assert!(!offer_contains(
            empty.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
        assert!(!offer_contains(
            std::ptr::null(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
    }

    #[test]
    fn callback_mapping_claims_mediacodec_kind() {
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
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_mediacodec)
        );
        // The MediaCodec arm is its own function, not an alias of another
        // kind's arm (kind match, never a shared fallback).
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_vaapi)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_cuda)
        );
    }

    #[test]
    fn mediacodec_pixfmt_value_is_described_hw_format() {
        // `AV_PIX_FMT_MEDIACODEC` (`libavutil/pixfmt.h:316`) must be a
        // non-negative, HWACCEL-flagged format distinct from the software
        // formats — otherwise the extraction gate below could misroute it.
        let mc = AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32;
        assert!(mc >= 0, "MediaCodec pixfmt must be non-negative");
        assert!(hwaccel_format_flagged(mc));
        for sw in [
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(mc, sw, "MediaCodec arm must not claim software format {sw}");
        }
    }

    /// Live `AVCodecContext` with a pinned `GetFormatCtx` whose device is
    /// null (no NDK surface on this box). Same harness shape as the CUDA /
    /// VideoToolbox gate tests above.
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
    fn not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_mediacodec(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "missing MediaCodec offer must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC,
        ]);
        // SAFETY: live context + NONE-terminated list. `avctx` is non-null
        // so `avcodec_default_get_format` returns the first offer.
        let ret = unsafe { get_format_mediacodec(h.ctx, list.as_ptr()) };
        assert!(
            h.failed(),
            "unusable MediaCodec device must set hwdec_failed"
        );
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn device_create_fails_closed_without_surface() {
        // No app surface exists on this box (and no NDK wiring this slice),
        // so creation fails closed — with and without a would-be device
        // pointer. Neither path may attempt a surfaceless FFmpeg device.
        for native_device in [None, Some(0x1 as *mut std::ffi::c_void)] {
            let err = match HwDeviceCtx::create(HwAccelKind::MediaCodec, None, native_device) {
                Ok(_) => panic!("MediaCodec device creation must fail closed this slice"),
                Err(e) => e,
            };
            let msg = err.to_string();
            assert!(
                msg.contains("ANativeWindow"),
                "diagnostic must name the surface remainder: {msg}"
            );
            assert!(
                msg.contains("NDK"),
                "diagnostic must name the NDK-wave follow-up: {msg}"
            );
        }
    }

    /// Extraction gate: a MediaCodec frame fails closed with the NDK-wave
    /// diagnostic on builds without the Android consumer. Needs the `ffmpeg`
    /// CLI for the fixture (same skip rule as the materialise tests); the
    /// gate itself needs no GPU or NDK.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn mediacodec_frame_fails_closed_without_android_consumer() {
        use std::process::Command;

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("mediacodec_fixtures_{}", std::process::id()));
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

        // A synthetic frame header carrying AV_PIX_FMT_MEDIACODEC fails
        // closed with the NDK-wave diagnostic. `data` stays null: the arm
        // rejects before any plane is touched.
        let fmt = AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32;
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. Only
        // `format` is read before the gate rejects.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = fmt;
        let err = dec
            .extract_surface_handle(&frame, fmt)
            .expect_err("MediaCodec frame must fail closed off Android");
        let msg = err.to_string();
        assert!(
            msg.contains("AImageReader"),
            "diagnostic must name the missing consumer: {msg}"
        );
        assert!(
            msg.contains("NDK"),
            "diagnostic must name the NDK-wave follow-up: {msg}"
        );

        // The gate does not over-reject: a real software frame from the live
        // decoder still extracts as software.
        let mut dec = dec;
        let mut saw_software = false;
        while let Ok(Some(frame)) = dec.decode_one_frame() {
            match &frame.handle {
                HwSurfaceHandle::Software { .. } => saw_software = true,
                _ => panic!("expected Software handle, got {:?}", frame.handle),
            }
            break;
        }
        assert!(saw_software, "fixture produced no frames");
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
    }

    /// BOX-GATED device proof (docs/31 §7.1–2): NDK surface handshake against
    /// a real app surface, `AV_PIX_FMT_MEDIACODEC` offer-and-accept on real
    /// silicon, first decoded frame with a non-null `AVMediaCodecBuffer`.
    /// Ignored here: no NDK, no device, no emulator on this box.
    ///
    /// Device-box runbook: provisioned NDK box + Vulkan-capable ARM64 device
    /// (or SwiftShader emulator image) per docs/31 D3; harness lends an
    /// `ANativeWindow` pair (docs/31 §5); run with
    /// `cargo test -p engine-decode --features ffmpeg -- --ignored` on that
    /// box. Assert: (a) `HwDeviceCtx::create(MediaCodec, None,
    /// Some(window))` succeeds; (b) per-codec probe log shows the
    /// `get_format_mediacodec` arm returning `AV_PIX_FMT_MEDIACODEC`
    /// (docs/31 §7.2 artifact); (c) first frame extracts to
    /// `HwSurfaceHandle::MediaCodec` with non-null `buffer_ptr`;
    /// (d) `av_mediacodec_release_buffer` with render set against the
    /// `AImageReader` window acquires one `AImage` per frame (§7.3).
    /// Pixel proofs (Tier-1 compare, Tier-0 import) belong to M3–M4, not here.
    #[test]
    #[ignore = "needs Android device + NDK surface + MediaCodec session (real HW, docs/31 §7.1-2)"]
    fn hw_mediacodec_negotiation_and_first_frame() {}

    /// BOX-GATED Tier-1 readback proof (docs/31 M3): HW decode → CPU readback
    /// → upload pixel-compares against Tier-2 software within tolerance, with
    /// the stall bound recorded. Ignored here: needs the device proof above
    /// plus the NDK-wave interop readback arm.
    ///
    /// Device-box runbook: same box as above; decode the M1 Tier-2 PNG
    /// fixture through MediaCodec, read back via the interop row, compare
    /// (8-bit rounding tolerance, not bit-exact); record median frame time
    /// vs Tier-2. See also `ColorMetadata` (crosses tiers untouched).
    #[test]
    #[ignore = "needs Android device + NDK-wave readback arm (Tier-1 compare, docs/31 M3)"]
    fn hw_mediacodec_tier1_readback_compare() {}
}

// ── VDPAU probe-order tests (readback-first arm) ──────────────────────────────
//
// Headless AND stub-build: `VdpauProbeTier` is pure (no FFmpeg types, no
// GPU, no X11). These run in both suites (`cargo test -p engine-decode` and
// `--features ffmpeg`).

#[cfg(test)]
mod vdpau_probe_tests {
    use super::VdpauProbeTier;
    use crate::HwAccelKind;

    #[test]
    fn order_is_readback_first_then_software_no_zero_copy() {
        // Two tiers only: the verdict keeps a zero-copy VDPAU→GL mapper
        // OUT, so there is no ZeroCopy member to probe (docs/04-decisions.md
        // 2026-10-13 VDPAU entry; mpv's only VDPAU mapper is the GL-gated
        // `vdpau-gl` driver, `video/out/opengl/hwdec_vdpau.c:239`).
        assert_eq!(
            VdpauProbeTier::probe_order(),
            [VdpauProbeTier::Readback, VdpauProbeTier::Software,]
        );
    }

    #[test]
    fn only_readback_is_box_gated() {
        assert!(VdpauProbeTier::Readback.is_box_gated());
        assert!(!VdpauProbeTier::Software.is_box_gated());

        // The gate reason must name the missing hardware + display so a
        // future reader knows exactly what closes it (Nouveau box + X11).
        let reason = VdpauProbeTier::Readback
            .box_gate_reason()
            .expect("gated tier names its proof");
        assert!(reason.contains("Nouveau"), "reason: {reason}");
        assert!(reason.contains("X11"), "reason: {reason}");
        assert!(VdpauProbeTier::Software.box_gate_reason().is_none());
    }

    #[test]
    fn decode_kind_per_tier() {
        // The HW tier decodes with VDPAU; the ladder ends at software.
        assert_eq!(VdpauProbeTier::Readback.decode_kind(), HwAccelKind::Vdpau);
        assert_eq!(
            VdpauProbeTier::Software.decode_kind(),
            HwAccelKind::Software
        );
    }

    #[test]
    fn kind_spelling_is_mpv_autoprobe_name() {
        // mpv `vd_lavc.c:278` probes exactly `"vdpau"`; the Display
        // spelling must agree so logs and trial records match the oracle.
        assert_eq!(HwAccelKind::Vdpau.to_string(), "vdpau");
        assert_ne!(HwAccelKind::Vdpau, HwAccelKind::Software);
        assert_ne!(HwAccelKind::Vdpau, HwAccelKind::Vaapi);
    }
}

// ── VDPAU negotiation tests (readback-first arm) ──────────────────────────────
//
// Headless: offer scans, callback mapping, gate behavior, handle extraction,
// and download gates run without a GPU, an X11 display, or libvdpau. Only
// the offered-plus-working-device path needs VDPAU-capable (Nouveau)
// hardware under X11 and stays a box-gated `#[ignore]`d proof below.

/// All tests in this module need the `ffmpeg` feature (FFmpeg types).
#[cfg(all(test, feature = "ffmpeg"))]
mod vdpau_negotiation_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;
    use ffmpeg_sys_next::AVPixelFormat;

    /// Offer list ending in `AV_PIX_FMT_NONE`, as FFmpeg passes it.
    fn offered(formats: &[AVPixelFormat]) -> Vec<AVPixelFormat> {
        let mut v = formats.to_vec();
        v.push(AVPixelFormat::AV_PIX_FMT_NONE);
        v
    }

    #[test]
    fn offer_scan_claims_vdpau_only() {
        let vdpau_only = offered(&[AVPixelFormat::AV_PIX_FMT_VDPAU]);
        assert!(offer_contains(
            vdpau_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
        assert!(!offer_contains(
            vdpau_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));

        // Wanted format mid-list still matches (scan walks to NONE).
        let mixed = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
        ]);
        assert!(offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));

        // Empty and null lists never match, never trap.
        let empty = offered(&[]);
        assert!(!offer_contains(
            empty.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
        assert!(!offer_contains(
            std::ptr::null(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
    }

    #[test]
    fn callback_mapping_claims_vdpau_kind() {
        // A new HW kind must extend `get_format_callback_for` or decode
        // silently falls back to software. Function-pointer equality pins
        // the wiring without a GPU or X11 display.
        fn addr(
            f: unsafe extern "C" fn(
                *mut ffmpeg_sys_next::AVCodecContext,
                *const AVPixelFormat,
            ) -> AVPixelFormat,
        ) -> usize {
            f as usize
        }
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_vdpau)
        );
        // The VDPAU arm is its own function, not an alias of another
        // kind's arm (kind match, never a shared fallback).
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_vaapi)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_cuda)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_mediacodec)
        );
    }

    #[test]
    fn vdpau_pixfmt_value_is_described_hw_format() {
        // `AV_PIX_FMT_VDPAU` (`libavutil/pixfmt.h:194`) must be a
        // non-negative, HWACCEL-flagged format distinct from the software
        // formats — otherwise the extraction gate below could misroute it.
        let vdpau = AVPixelFormat::AV_PIX_FMT_VDPAU as i32;
        assert!(vdpau >= 0, "VDPAU pixfmt must be non-negative");
        assert!(hwaccel_format_flagged(vdpau));
        for sw in [
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(vdpau, sw, "VDPAU arm must not claim software format {sw}");
        }
    }

    /// Live `AVCodecContext` with a pinned `GetFormatCtx` whose device is
    /// null (no VDPAU hardware on this box). Same harness shape as the CUDA /
    /// VideoToolbox / MediaCodec gate tests above.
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
    fn not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_vdpau(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "missing VDPAU offer must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
        ]);
        // SAFETY: live context + NONE-terminated list. `avctx` is non-null
        // so `avcodec_default_get_format` returns the first offer.
        let ret = unsafe { get_format_vdpau(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "unusable VDPAU device must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn device_create_fails_closed_without_x11_display() {
        // A bogus display name fails deterministically on EVERY box
        // (XOpenDisplay cannot resolve it), so this pins the fail-closed
        // diagnostic without assuming anything about the local X server.
        let err =
            match HwDeviceCtx::create(HwAccelKind::Vdpau, Some("avio-nonexistent-display"), None) {
                Ok(_) => panic!("VDPAU device creation must fail closed without X11"),
                Err(e) => e,
            };
        let msg = err.to_string();
        assert!(
            msg.contains("X11"),
            "diagnostic must name the X11 requirement: {msg}"
        );
        assert!(
            msg.contains("VDPAU-capable"),
            "diagnostic must name the driver remainder: {msg}"
        );
    }

    /// Synthetic VDPAU frame header: format set, `data[3]` faked (never
    /// dereferenced — only the pointer value is read). No device, no X11.
    fn synthetic_vdpau_frame(surface: usize) -> ffmpeg_sys_next::AVFrame {
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. Only
        // `format` and `data[3]` are read before the gate decides.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = AVPixelFormat::AV_PIX_FMT_VDPAU as i32;
        frame.data[3] = surface as *mut u8;
        frame
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_extracts_surface_id_from_data3() {
        let frame = synthetic_vdpau_frame(0x1234);
        match vdpau_handle_from_frame(&frame).expect("valid VDPAU frame") {
            HwSurfaceHandle::Vdpau { surface } => assert_eq!(surface, 0x1234),
            #[allow(unreachable_patterns)]
            other => panic!("expected Vdpau handle, got {other:?}"),
        }
    }

    // Two platform-shaped expectations, because `vdpau_handle_from_frame`
    // returns DIFFERENT errors per platform (linux block reads data[3];
    // the non-Linux block fails closed earlier with its own message). The
    // old single test asserted only the Linux string and failed on Windows.
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_rejects_null_surface() {
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_handle_from_frame(&frame).expect_err("null surface must fail");
        assert!(
            err.to_string().contains("data[3]"),
            "unexpected error: {err}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn handle_fails_closed_on_non_linux() {
        // Same input; on a non-Linux build the arm fails closed before the
        // null check, with the verdict-cited message rather than a Linux one.
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_handle_from_frame(&frame).expect_err("VDPAU must fail closed off Linux");
        let msg = err.to_string();
        assert!(
            msg.contains("non-Linux") && msg.contains("VDPAU"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn download_rejects_non_vdpau_format() {
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. The format
        // gate rejects before any plane is touched.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = AVPixelFormat::AV_PIX_FMT_NV12 as i32;
        let err = vdpau_transfer_to_cpu(&frame).expect_err("software frame must fail");
        assert!(
            err.to_string().contains("AV_PIX_FMT_VDPAU"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn download_rejects_null_surface_before_transfer() {
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_transfer_to_cpu(&frame).expect_err("null surface must fail");
        assert!(
            err.to_string().contains("data[3]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn download_rejects_missing_frames_ctx_before_transfer() {
        // Valid format + surface + dims, but no device chain: fails closed
        // with the named link before any FFmpeg transfer call runs.
        let mut frame = synthetic_vdpau_frame(0x1234);
        frame.width = 64;
        frame.height = 48;
        let err = vdpau_transfer_to_cpu(&frame).expect_err("missing frames ctx must fail");
        assert!(
            err.to_string().contains("hw_frames_ctx"),
            "unexpected error: {err}"
        );
    }

    /// `HwFrame::vdpau_readback` rejects non-VDPAU handles before the guard
    /// is touched (HW bytes belong to their own row's arm, never this one).
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_rejects_non_vdpau_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.vdpau_readback().expect_err("Software handle must fail");
        assert!(err.to_string().contains("Vdpau"), "unexpected error: {err}");
    }

    /// A `Vdpau` handle without a live guard fails closed. It never reads
    /// freed memory.
    #[cfg(target_os = "linux")]
    #[test]
    fn method_needs_live_guard() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Vdpau { surface: 0x1234 },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.vdpau_readback().expect_err("missing guard must fail");
        assert!(
            err.to_string().contains("drop guard"),
            "unexpected error: {err}"
        );
    }

    /// BOX-GATED device proof: VDPAU device creation against a real X11
    /// display, `AV_PIX_FMT_VDPAU` offer-and-accept on real silicon, first
    /// decoded frame with a non-null `VdpVideoSurface`. Ignored here: no X
    /// server, no VDPAU driver, no Nouveau hardware on this box.
    ///
    /// Nouveau-box runbook: X11 session on VDPAU-capable (Nouveau/NVIDIA)
    /// hardware with `DISPLAY` set; run with
    /// `cargo test -p engine-decode --features ffmpeg -- --ignored` on that
    /// box. Assert: (a) `HwDeviceCtx::create(Vdpau, None, None)` succeeds
    /// (FFmpeg opens `$DISPLAY`); (b) per-codec probe log shows the
    /// `get_format_vdpau` arm returning `AV_PIX_FMT_VDPAU`
    /// (`libavutil/pixfmt.h:194`); (c) first frame extracts to
    /// `HwSurfaceHandle::Vdpau` with a nonzero `surface`; (d) the surface
    /// validates under the VDPAU runtime for the decoded size. Pixel proofs
    /// (Tier-1 compare) belong to the readback proof below, not here.
    #[test]
    #[ignore = "needs X11 display + VDPAU-capable (Nouveau) hardware (real HW)"]
    fn hw_vdpau_negotiation_and_first_frame() {}

    /// BOX-GATED Tier-1 readback proof: HW decode → `av_hwframe_transfer_data`
    /// → `CpuFrame` → upload pixel-compares against Tier-2 software within
    /// tolerance, with the stall bound recorded. Ignored here: needs the
    /// device proof above (no VDPAU hardware on this box).
    ///
    /// Nouveau-box runbook: same box as above; decode an H.264 fixture
    /// through VDPAU, download via `HwFrame::vdpau_readback`, compare against
    /// the software-decode `CpuFrame` (8-bit rounding tolerance, not
    /// bit-exact); record median frame time vs Tier-2. The
    /// `VdpVideoSurfaceGetBitsYCbCr` alternative stays box-gated too: it may
    /// be trialled only if it links with no new system dependencies (no
    /// libvdpau link may be added for the trial — if the link is needed and
    /// absent, the trial stops and reports). See also `ColorMetadata`
    /// (crosses tiers untouched).
    #[test]
    #[ignore = "needs X11 display + VDPAU-capable (Nouveau) hardware (Tier-1 compare)"]
    fn hw_vdpau_tier1_readback_compare() {}
}
