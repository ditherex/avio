use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::Arc;

use engine_core::{EventBus, MediaClock, PlaybackParams, PlaybackState, PropertyRegistry};
use engine_decode::{AudioDecoder, AudioFrame, DecodeError, HwFrame, VideoDecoder};
use parking_lot::Mutex;

// ── Shared state ────────────────────────────────────────────────────────────

/// State read and written by the caller thread and both worker threads.
pub(crate) struct Shared {
    /// Master gate: both worker loops block while `false` (paused / not yet
    /// started). Set by `engine_play` / `engine_pause`.
    pub(crate) playing: AtomicBool,
    /// Shutdown signal; threads check this every iteration and on wake.
    pub(crate) shutdown: AtomicBool,
    /// Playback state machine (single source of truth for the C API).
    pub(crate) state: Arc<Mutex<PlaybackState>>,
    /// Where worker threads publish engine events.
    pub(crate) event_bus: Arc<EventBus>,
    /// Most recent seek target (µs), read by the render thread to report
    /// `SeekComplete` with the requested position.
    pub(crate) seek_target_us: AtomicI64,
    /// A seek has been issued but its flush marker has not yet been processed
    /// (`engine_seek` sets it; `handle_seek_flush` clears it). While set, the
    /// render thread must not pace pre-seek frames against the frozen clock —
    /// the decode thread races up to `CAP` frames ahead, so a pre-seek frame
    /// can carry a PTS beyond the seek target and would otherwise be paced
    /// forever (the clock never advances to it), stalling the render thread
    /// and deadlocking the blocking `SeekFlush` send in `do_seek`.
    pub(crate) seek_in_flight: AtomicBool,
    /// Master playback clock, driven by the C layer (`engine_play`/`pause`/
    /// `seek`). The render thread paces frame presentation against it, the
    /// same way mpv's VO thread paces against `mp_time`/the master clock.
    pub(crate) clock: Arc<MediaClock>,
    /// Property observation registry (mpv `mpv_observe_property` analog). The
    /// render thread flushes changed properties on every tick; the C layer
    /// flushes on state transitions. `duration_us` is duplicated here so the
    /// render thread can compute values without owning the session.
    pub(crate) properties: Arc<Mutex<PropertyRegistry>>,
    pub(crate) duration_us: Option<i64>,
    /// Mutable playback parameters (volume, speed, mute).
    /// Written by the C layer via `engine_set_property`; read by the render
    /// thread for property observation flushes.
    pub(crate) params: Arc<Mutex<PlaybackParams>>,
}

// ── Decode source ───────────────────────────────────────────────────────────

/// Anything that can produce decoded frames and seek. The default
/// implementation wraps [`VideoDecoder`]; tests substitute a channel-backed
/// source.
pub(crate) trait DecodeSource {
    /// Decode and return the next frame. `Ok(None)` means end-of-stream
    /// (drained); the source must remain seekable afterwards.
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError>;

    /// Seek to `target_us` microseconds from the start. The next
    /// [`next_frame`](DecodeSource::next_frame) call decodes from the target.
    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError>;
}

/// Production [`DecodeSource`]: FFmpeg demux/decode via [`VideoDecoder`].
pub(crate) struct DecoderSource(pub(crate) VideoDecoder);

impl DecodeSource for DecoderSource {
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        self.0.decode_one_frame()
    }

    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        self.0.seek(target_us)
    }
}

// ── Audio source ──────────────────────────────────────────────────────────

// Audio frames drained per decode-loop iteration (before the one video
// frame). Four AAC frames (~4 × 1024 samples ≈ 85 ms @ 48 kHz) keep the
// sink fed without letting an audio backlog stall video. The bound is a
// pacing constant, not a capacity: unwritten frames stay staged in the
// pump's PTS queue for the next iteration.
pub(crate) const AUDIO_FRAMES_PER_TICK: usize = 4;

/// Anything that can produce decoded audio frames and seek: the audio mirror
/// of [`DecodeSource`]. Decoded on the same decode thread (docs/04 S10 — no
/// new threads); tests substitute a channel-backed source.
pub(crate) trait AudioDecodeSource {
    /// Decode and return the next audio frame. `Ok(None)` means end-of-stream
    /// (drained); the source must remain seekable afterwards.
    fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError>;

    /// Seek to `target_us` microseconds from the start. The next
    /// [`next_audio_frame`](AudioDecodeSource::next_audio_frame) call decodes
    /// from the target.
    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError>;
}

/// Production [`AudioDecodeSource`]: FFmpeg demux/decode via [`AudioDecoder`]
/// (mpv `audio/decode/ad_lavc.c:183-207` send-packet / receive-frame loop).
pub(crate) struct AudioDecoderSource(pub(crate) AudioDecoder);

impl AudioDecodeSource for AudioDecoderSource {
    fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError> {
        self.0.decode_one_frame()
    }

    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        self.0.seek(target_us)
    }
}
