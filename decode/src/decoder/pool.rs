//! HW frames-pool sizing formulas and the D3D11VA refine gate.
//! Pure functions over plain integers (no FFmpeg types); split out of
//! `decoder/mod.rs` verbatim — see that module for the mpv references.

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

