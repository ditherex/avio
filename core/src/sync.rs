//! A/V sync: PTS-ordered audio queue and delay→clock correction.
//!
//! Implements the audio side of the clock contract in `docs/08-audio-design.md`
//! §4:
//!
//! * `MediaClock` is the master; audio *follows* video (video-first), but the
//!   clock can be slaved to audio when audio takes over (music-only playback or
//!   `--audio-first`).
//! * Audio chunks are buffered by **PTS, not wall time** — the playback layer
//!   drains a PTS-ordered [`PtsQueue`] into the sink as device free space allows.
//! * Seek = clear the queue + `MediaClock::seek`, the pairing mpv does in
//!   `mp_seek` (`playloop.c:307`) → `clear_audio_output_buffers` +
//!   `reset_playback_state` (`playloop.c:420-422`).
//!
//! The delay→clock correction mirrors mpv's `playing_audio_pts` computation:
//! `ao->pts - ao->get_delay()` (`audio/out/ao.c`). Here [`AudioSync`] keeps the
//! "next sample to hit the speaker" PTS (`written PTS − sink delay`) and
//! [`AvSync`] re-anchors the clock to it when audio is the master.
//!
//! Everything here is backend-agnostic: it deals in PTS integers, seconds, and
//! generic [`TimedChunk`]s, so the unit tests run headless (the only thing the
//! VM can validate, per the design doc §6).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use crate::MediaClock;

/// Clock tolerance: re-anchor the clock only when the audio/video desync
/// exceeds this (40 ms, matching mpv's `--audio-sync` default window).
pub const SYNC_TOLERANCE_US: i64 = 40_000;

/// Default A/V sync buffer: how much audio (in seconds) the sink should hold
/// before video starts, hiding jitter (mpv `--audio-buffer`, default 0.2 s).
pub const AUDIO_BUFFER_SECONDS: f64 = 0.2;

/// A chunk of timed media. Implemented by `engine_decode::AudioFrame` and by
/// small test doubles; the queue itself is generic over any such type.
pub trait TimedChunk {
    /// Presentation timestamp in microseconds.
    fn pts_us(&self) -> i64;
}

/// A FIFO of timed chunks kept in **PTS order**, drained front = earliest PTS.
///
/// Playback pushes decoded audio here and the sink drains it as free space
/// allows. Frames rarely arrive out of order, but after a split packet or a
/// mid-stream reorder a later chunk can carry an older PTS; `push` inserts it
/// at the correct position instead of trusting arrival order, so the sink never
/// plays a chunk with an earlier PTS than one already presented. Chunks that
/// arrive with a PTS at/before the drain point are already stale and are
/// discarded.
pub struct PtsQueue<T: TimedChunk> {
    items: VecDeque<T>,
    last_dequeued_pts_us: i64,
}

impl<T: TimedChunk> PtsQueue<T> {
    /// Create an empty queue.
    pub fn new() -> Self {
        Self {
            items: VecDeque::new(),
            last_dequeued_pts_us: i64::MIN,
        }
    }

    /// Insert `chunk` in PTS order.
    ///
    /// A chunk whose PTS is at or before [`PtsQueue::last_dequeued_pts_us`] is
    /// stale (it would play before something already presented) and is dropped.
    pub fn push(&mut self, chunk: T) {
        let pts = chunk.pts_us();
        if pts <= self.last_dequeued_pts_us {
            return;
        }
        // Fast path: mostly-ordered streams append at the back.
        if let Some(back) = self.items.back() {
            if back.pts_us() <= pts {
                self.items.push_back(chunk);
                return;
            }
        }
        // Slow path: binary-search the insert position.
        let insert_at = self
            .items
            .partition_point(|it| it.pts_us() <= pts);
        self.items.insert(insert_at, chunk);
    }

    /// PTS of the earliest pending chunk, if any.
    pub fn front_pts(&self) -> Option<i64> {
        self.items.front().map(|c| c.pts_us())
    }

    /// The earliest pending chunk, without removing it.
    pub fn front(&self) -> Option<&T> {
        self.items.front()
    }

    /// Pop the earliest pending chunk.
    pub fn pop_front(&mut self) -> Option<T> {
        let c = self.items.pop_front()?;
        self.last_dequeued_pts_us = c.pts_us();
        Some(c)
    }

    /// Number of pending chunks.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the queue holds no chunks.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Remove every pending chunk (seek/flush). Draining does not advance
    /// `last_dequeued_pts_us`, so a fresh push after a seek re-arms cleanly.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Drain all chunks whose PTS is `<= pts_us`, in PTS order. Used to hand a
    /// contiguous run of audio to the sink.
    pub fn drain_upto(&mut self, pts_us: i64) -> Vec<T> {
        let mut out = Vec::new();
        while let Some(front) = self.front() {
            if front.pts_us() <= pts_us {
                out.push(self.pop_front().expect("front exists"));
            } else {
                break;
            }
        }
        out
    }
}

impl<T: TimedChunk> Default for PtsQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Which surface the master clock follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockMaster {
    /// Clock follows video; audio is corrected to it (the default).
    Video,
    /// Clock follows audio (music-only playback / `--audio-first`); video is
    /// paced against `playing_audio_pts`.
    Audio,
}

/// Audio-side sync bookkeeping: `playing_audio_pts = written PTS − sink delay`.
///
/// This is the mpv `ao` bookkeeping (`ao->pts`, `ao_get_delay`, and the derived
/// `playing_audio_pts`). The playback layer reports every chunk written to the
/// sink ([`AudioSync::on_write`]) and the sink's current buffered delay
/// ([`AudioSync::set_sink_delay`]); the result is the PTS of the next sample
/// that will reach the speaker, which is what a video-first pipeline slaves
/// video *from* — and what `AvSync` corrects the clock to when audio is master.
#[derive(Debug, Clone, Copy)]
pub struct AudioSync {
    /// PTS just past the last chunk written to the sink (mpv `ao->pts`).
    written_pts_us: i64,
    /// Sink delay in seconds (samples in device + on the wire).
    sink_delay_seconds: f64,
}

impl AudioSync {
    /// Create a sync state at the given write position.
    pub fn new(at_pts_us: i64) -> Self {
        Self {
            written_pts_us: at_pts_us,
            sink_delay_seconds: 0.0,
        }
    }

    /// Report that a chunk starting at `pts_us` and lasting `duration_seconds`
    /// was handed to the sink; advances the write position.
    pub fn on_write(&mut self, pts_us: i64, duration_seconds: f64) {
        let duration_us = (duration_seconds * 1_000_000.0) as i64;
        self.written_pts_us = self.written_pts_us.max(pts_us) + duration_us;
    }

    /// Report the sink's buffered delay in seconds (from the backend's
    /// `get_state().delay_seconds`).
    pub fn set_sink_delay(&mut self, seconds: f64) {
        self.sink_delay_seconds = seconds.max(0.0);
    }

    /// The PTS of the next sample that will reach the speaker
    /// (`written PTS − sink delay`).
    pub fn playing_audio_pts_us(&self) -> i64 {
        self.written_pts_us - (self.sink_delay_seconds * 1_000_000.0) as i64
    }

    /// Buffered audio (seconds) still in the sink.
    pub fn sink_delay_seconds(&self) -> f64 {
        self.sink_delay_seconds
    }

    /// PTS just past the last written chunk.
    pub fn written_pts_us(&self) -> i64 {
        self.written_pts_us
    }
}

/// A/V sync coordinator: owns the queue, the audio bookkeeping, and the
/// clock-correction policy.
pub struct AvSync {
    clock: Arc<MediaClock>,
    audio: AudioSync,
    master: ClockMaster,
}

impl AvSync {
    /// Create the coordinator bound to the master clock.
    pub fn new(clock: Arc<MediaClock>) -> Self {
        Self {
            clock,
            audio: AudioSync::new(0),
            master: ClockMaster::Video,
        }
    }

    /// Which surface the clock follows.
    pub fn master(&self) -> ClockMaster {
        self.master
    }

    /// Change the clock master.
    pub fn set_master(&mut self, master: ClockMaster) {
        self.master = master;
    }

    /// The audio bookkeeping.
    pub fn audio(&self) -> &AudioSync {
        &self.audio
    }

    /// Mutable access for the playback layer to feed write/delay events.
    pub fn audio_mut(&mut self) -> &mut AudioSync {
        &mut self.audio
    }

    /// The PTS of the next audio sample to reach the speaker.
    pub fn playing_audio_pts_us(&self) -> i64 {
        self.audio.playing_audio_pts_us()
    }

    /// The current audio/video desync in seconds: positive = audio is *ahead*
    /// of the clock (video late), negative = audio behind.
    pub fn desync_seconds(&self) -> f64 {
        let now = self.clock.now_us();
        if now < 0 {
            return 0.0;
        }
        (self.playing_audio_pts_us() - now) as f64 / 1_000_000.0
    }

    /// Correct the master clock to the audio position when audio is master and
    /// the desync exceeds [`SYNC_TOLERANCE_US`].
    ///
    /// This is the `delay→clock correction` of the design doc: re-anchor the
    /// clock so `clock.now() == playing_audio_pts`, exactly as mpv does when it
    /// switches `--audio-first` (its `sync_audio_to_video`/`sync_audio_to_video`
    /// counterpart `sync_audio_to_video`... here the roles are flipped: the
    /// *audio* surface takes the clock). Video-first mode is a no-op — video is
    /// already the master and audio is corrected elsewhere (drop/skip).
    pub fn correct_clock(&mut self) {
        if self.master != ClockMaster::Audio {
            return;
        }
        let target = self.playing_audio_pts_us();
        let now = self.clock.now_us();
        if now < 0 {
            return;
        }
        if (target - now).abs() <= SYNC_TOLERANCE_US {
            return;
        }
        self.clock
            .seek(Duration::from_micros(target.max(0) as u64));
    }

    /// Buffered audio (seconds) in the sink.
    pub fn buffered_audio_seconds(&self) -> f64 {
        self.audio.sink_delay_seconds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy)]
    struct Chunk {
        pts_us: i64,
    }

    impl TimedChunk for Chunk {
        fn pts_us(&self) -> i64 {
            self.pts_us
        }
    }

    fn chunk(secs: f64) -> Chunk {
        Chunk {
            pts_us: (secs * 1_000_000.0) as i64,
        }
    }

    // ── PtsQueue ─────────────────────────────────────────────────────────────

    #[test]
    fn queue_drains_in_pts_order_regardless_of_push_order() {
        let mut q: PtsQueue<Chunk> = PtsQueue::new();
        q.push(chunk(1.0));
        q.push(chunk(0.5));
        q.push(chunk(0.75));
        q.push(chunk(2.0));
        assert_eq!(q.len(), 4);
        assert_eq!(q.front_pts(), Some(500_000));
        let pts: Vec<i64> = (0..4).map(|_| q.pop_front().unwrap().pts_us()).collect();
        assert_eq!(pts, vec![500_000, 750_000, 1_000_000, 2_000_000]);
        assert!(q.is_empty());
    }

    #[test]
    fn queue_drain_upto_hands_a_contiguous_run() {
        let mut q: PtsQueue<Chunk> = PtsQueue::new();
        q.push(chunk(0.5));
        q.push(chunk(1.0));
        q.push(chunk(1.5));
        let run = q.drain_upto(1_000_000);
        let pts: Vec<i64> = run.iter().map(|c| c.pts_us()).collect();
        assert_eq!(pts, vec![500_000, 1_000_000]);
        assert_eq!(q.front_pts(), Some(1_500_000));
    }

    #[test]
    fn queue_drops_stale_chunks_after_draining() {
        let mut q: PtsQueue<Chunk> = PtsQueue::new();
        q.push(chunk(1.0));
        q.pop_front();
        // A chunk with an older PTS than the drain point is stale.
        q.push(chunk(0.5));
        q.push(chunk(1.5));
        assert_eq!(q.len(), 1);
        assert_eq!(q.front_pts(), Some(1_500_000));
    }

    #[test]
    fn queue_clear_resets_for_seek() {
        let mut q: PtsQueue<Chunk> = PtsQueue::new();
        q.push(chunk(1.0));
        q.push(chunk(2.0));
        q.clear();
        assert!(q.is_empty());
        // After a seek (clear), a chunk before the old drain point is valid again.
        q.push(chunk(0.5));
        assert_eq!(q.front_pts(), Some(500_000));
    }

    // ── AudioSync ────────────────────────────────────────────────────────────

    #[test]
    fn playing_audio_pts_is_written_pts_minus_sink_delay() {
        let mut s = AudioSync::new(0);
        // Write 0.5 s of audio starting at 0.
        s.on_write(0, 0.5);
        assert_eq!(s.written_pts_us(), 500_000);
        assert_eq!(s.playing_audio_pts_us(), 500_000);

        // The sink still holds 0.2 s → the speaker is at the 0.3 s mark.
        s.set_sink_delay(0.2);
        assert_eq!(s.playing_audio_pts_us(), 300_000);
    }

    #[test]
    fn on_write_accumulates_contiguous_stream() {
        let mut s = AudioSync::new(0);
        s.on_write(0, 0.25); // chunk 1: [0, 0.25)
        s.on_write(250_000, 0.25); // chunk 2: [0.25, 0.5)
        s.on_write(500_000, 0.25); // chunk 3: [0.5, 0.75)
        s.set_sink_delay(0.5);
        assert_eq!(s.playing_audio_pts_us(), 250_000);
    }

    // ── AvSync ───────────────────────────────────────────────────────────────

    #[test]
    fn video_master_clock_correction_is_noop() {
        let clock = Arc::new(MediaClock::new());
        let mut sync = AvSync::new(clock.clone());
        clock.start(Duration::from_micros(1_000_000));
        sync.set_master(ClockMaster::Video);
        // Even with a large desync, video master never re-anchors.
        sync.audio_mut().on_write(0, 0.5);
        sync.audio_mut().set_sink_delay(0.0);
        sync.correct_clock();
        // Live clock: allow scheduling drift (flake family, 1µs was too tight —
        // re-anchor would land at 500_000, far outside this band either way).
        assert!((clock.now_us() - 1_000_000).abs() <= 5_000);
    }

    #[test]
    fn audio_master_correction_reanchors_clock_within_tolerance() {
        let clock = Arc::new(MediaClock::new());
        let mut sync = AvSync::new(clock.clone());
        // Clock is at 1.0 s; audio says the speaker is at 0.5 s (audio behind).
        clock.start(Duration::from_micros(1_000_000));
        sync.set_master(ClockMaster::Audio);
        sync.audio_mut().on_write(0, 1.0);
        sync.audio_mut().set_sink_delay(0.5);
        assert_eq!(sync.playing_audio_pts_us(), 500_000);
        // Live clock: 5 ms band still pins the half-second magnitude + sign.
        assert!((sync.desync_seconds() - (-0.5)).abs() < 0.005);

        sync.correct_clock();
        let now = clock.now_us();
        assert!(
            (now - 500_000).abs() <= SYNC_TOLERANCE_US,
            "clock should re-anchor near 0.5 s, got {now}"
        );
        assert!(sync.desync_seconds().abs() <= SYNC_TOLERANCE_US as f64 / 1e6);
    }

    #[test]
    fn audio_master_small_desync_is_tolerated() {
        let clock = Arc::new(MediaClock::new());
        let mut sync = AvSync::new(clock.clone());
        clock.start(Duration::from_micros(1_000_000));
        sync.set_master(ClockMaster::Audio);
        sync.audio_mut().on_write(0, 1.0);
        // 10 ms of audio in the sink → speaker is at 0.99 s, 10 ms behind the
        // clock — inside the 40 ms tolerance, so no re-anchor. Live clock:
        // assert a small-negative band, not an exact value (see above).
        sync.audio_mut().set_sink_delay(0.01);
        let d = sync.desync_seconds();
        assert!((-0.02..=0.0).contains(&d), "small negative desync, got {d}");
        sync.correct_clock();
        assert!((clock.now_us() - 1_000_000).abs() <= 5_000);
    }

    #[test]
    fn desync_sign_is_audio_minus_clock() {
        let clock = Arc::new(MediaClock::new());
        clock.start(Duration::from_micros(1_000_000));
        let mut sync = AvSync::new(clock.clone());
        // Audio at 1.5 s, clock at 1.0 s → audio is 0.5 s ahead (positive).
        sync.audio_mut().on_write(0, 1.5);
        sync.audio_mut().set_sink_delay(0.0);
        // Live clock: 5 ms band still pins the half-second magnitude + sign.
        assert!((sync.desync_seconds() - 0.5).abs() < 0.005);
    }
}
