//! Playback session — the Phase 2 decode→render→output pipeline.
//!
//! # Thread model (2 threads per session)
//!
//! ```text
//!                bounded frame channel             bounded output queue
//!  decode thread ────────────────► render thread ────────────────► caller
//!     (FFmpeg)                    (interop + libplacebo)          (engine_acquire_frame)
//!        ▲                              │
//!        └──── ctrl channel ◄────────────┴──── recycle channel ────► EngineFrame drop
//!             (seek / shutdown)              (frame returned for    │
//!                                             render-thread drop)   └ engine_release_frame
//! ```
//!
//! * **Decode thread** — runs [`sources::DecodeSource`] (FFmpeg demux/decode by
//!   default), pushes decoded [`HwFrame`]s into a bounded channel. Stays alive
//!   at EOF so a later seek can restart it.
//! * **Render thread** — pops frames, imports the native surface into Vulkan
//!   and runs the libplacebo pipeline, pushes [`OutputFrame`]s into the bounded
//!   output queue. Owns the libplacebo pipeline, so all `pl_*` teardown happens
//!   on this thread.
//! * Both loops gate on a `playing` flag so a paused session burns no GPU/CPU.
//!
//! # Design notes (see docs/04-decisions.md)
//!
//! * The output queue **evicts the oldest frame** when full (mpv semantics) so
//!   the caller always gets the freshest frame.
//! * Dropping an [`OutputFrame`] runs its `recycle_drop` closure — always on
//!   the render thread — returning GPU textures to their owning thread.
//! * A seek is issued over the ctrl channel; the decode thread seeks the
//!   decoder and then pushes a `SeekFlush` marker **on the same FIFO channel**
//!   (a blocking send, so it cannot be dropped when the channel is momentarily
//!   full) ahead of any post-seek frame. The render thread then drains the
//!   channel, clears the output queue of pre-seek frames, and fires exactly one
//!   `SeekComplete` on the first post-seek frame — mirroring mpv's
//!   `mp_seek` → `reset_playback_state` + `handle_playback_restart`.
//!
//! # Testability
//!
//! Both worker loops are parameterised: [`PlaybackSession::new`] takes a
//! [`sources::DecodeSource`] (FFmpeg by default) and the render loop operates on
//! [`HwFrame`]s, so the unit tests drive the real queue/acquire/release logic
//! with synthetic software frames and no GPU.

use engine_decode::HwFrame;

// ── Frames-in-flight bounds (Mode-A sync contract, docs/24 §2.4) ────────────
//
// Per-backend ordering rule, written down before hardware runs:
// * D3D11: one shared device orders decode writes and embedder reads. The
//   embedder may `Present` freely (thread-safe) but must not issue immediate-
//   context work concurrently with engine calls. No fences (docs/22 §1f).
// * Vulkan: semaphore plumbing (`wait`/`signal` on the frame) exists but no
//   hardware run proves it yet.
// * D3D12 / Metal: no rule stated. Silent gap, not an invented one.
//
// The D3D11VA decoder pool is sized from these bounds
// (`engine-decode` `d3d11_pool_size`: codec refs + channel + render-held +
// output queue + embedder-held, floored at 6): `FRAME_CHANNEL_DEPTH` feeds the formula's queue term, so the
// two crates share the value through the decode-side constant and the
// `pool_inputs_match_channel_bounds` test pins them together. `OutputQueue`
// evicts the oldest frame when full, so it never pins more than its capacity.

/// Depth of the decode→render frame channel. Must equal
/// `engine_decode::decoder::D3D11_OUTPUT_QUEUE_DEPTH` (pool-formula input).
pub(crate) const FRAME_CHANNEL_DEPTH: usize = 8;

/// Capacity of the render→caller output queue (evict-oldest when full).
pub(crate) const OUTPUT_QUEUE_DEPTH: usize = 3;

// ── Command / message types ────────────────────────────────────────────────

/// Commands sent from the caller thread to the decode thread.
pub(crate) enum PlaybackCommand {
    /// Seek to a target position (microseconds). The decode thread seeks the
    /// underlying source, then pushes a `SeekFlush` marker.
    Seek { target_us: i64 },
    /// Stop the session. Both threads exit after draining pending work.
    Shutdown,
}

/// Clamp an absolute seek target (seconds) to the playable range, in
/// microseconds. Mirrors mpv: the reported playback position is clamped to
/// `[0, length]` (`get_playback_time`, `playloop.c:573-586`) and negative
/// targets clamp to 0 (`cmd_seek`, `command.c:5986-6025`). When the duration is
/// unknown the target is only clamped below 0; the demuxer clamps within its
/// own range either way.
pub(crate) fn clamp_seek_us(seconds: f64, duration_us: Option<i64>) -> i64 {
    let target_us = (seconds.max(0.0) * 1_000_000.0) as i64;
    match duration_us {
        Some(dur) if dur > 0 => target_us.min(dur),
        _ => target_us,
    }
}

/// Messages on the decode→render FIFO channel. `SeekFlush` must arrive before
/// any post-seek frame so the render thread can discard pre-seek frames in
/// order. `EndOfStream` is FIFO after the last frame so the render thread can
/// emit `Ended`/`EndOfFile` only once every frame has been presented (mpv
/// `STATUS_DRAINING` → `STATUS_EOF`, `player/video.c:1092-1121`).
pub(crate) enum FrameMsg {
    Frame(HwFrame),
    SeekFlush,
    EndOfStream,
}

pub(crate) mod decode_thread;
pub(crate) mod output;
pub(crate) mod present;
pub(crate) mod render_thread;
pub(crate) mod renderer;
pub(crate) mod session;
pub(crate) mod sources;

pub(crate) use output::{OutputFrame, OutputQueue};
pub(crate) use session::PlaybackSession;
pub(crate) use sources::{AudioDecodeSource, AudioDecoderSource, DecoderSource, Shared};
// Re-exported for the unit tests below (moved to their own module in the
// tests split); production code reaches these through direct paths.
#[cfg(test)]
pub(crate) use decode_thread::DecodeThread;
#[cfg(test)]
pub(crate) use render_thread::RenderThread;
#[cfg(test)]
pub(crate) use renderer::Renderer;
#[cfg(test)]
pub(crate) use sources::DecodeSource;
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) use present::{
    PresentTier, Tier3Format, probe_present_tier, tier3_present_args, tier3_upload_format,
};



// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
