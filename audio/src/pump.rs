//! Caller-free audio pump: demux→decode→backend on an existing thread.
//!
//! The pump owns one [`AudioBackend`], a PTS-ordered staging queue, and the
//! delay→clock bookkeeping ([`AvSync`]). The playback layer feeds it decoded
//! [`AudioFrame`]s and it handles the rest:
//!
//! * first frame negotiates the stream format via [`AudioBackend::init`]
//!   (mpv `ao_driver::init` fallback semantics — the backend echoes what it
//!   adopts);
//! * every frame is staged by PTS, not wall time, then drained front-first
//!   into [`AudioBackend::write`] (mpv push-model feed, `audio/out/ao.c`);
//! * after every drain the backend delay is reported into
//!   [`AvSync::set_sink_delay`](engine_core::AudioSync::set_sink_delay)
//!   (mpv `ao_get_delay`, `audio/out/buffer.c:295`, feeding
//!   `playing_audio_pts`, `player/audio.c:624-629`);
//! * seek calls [`AudioPump::on_seek`] = backend [`AudioBackend::reset`] +
//!   queue clear + sync re-base (mpv `mp_seek` → `clear_audio_output_buffers`
//!   + `reset_playback_state`, `player/playloop.c:418-422`);
//! * play/pause transitions mirror into `start` / `set_pause` (mpv
//!   `ao_driver::start` / `set_pause`).
//!
//! # Threading (docs/04 S10: no new threads)
//!
//! The pump creates no threads. The playback session drives it from the
//! existing decode thread (`ffi/src/playback.rs`): each decode-loop iteration
//! mirrors the playing gate and drains a bounded run of audio frames before
//! its one video frame, so audio can never starve video. The [`NullBackend`]
//! path is untouched by the pump — silence and the same timing math hold by
//! construction (the pump only calls the trait vtable).
//!
//! [`AudioFrame`]: engine_decode::AudioFrame
//! [`AudioBackend`]: crate::AudioBackend
//! [`NullBackend`]: crate::NullBackend
//! [`AvSync`]: engine_core::AvSync

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use engine_core::{AvSync, MediaClock, PtsQueue};
use engine_decode::AudioFrame;

use crate::{AudioBackend, AudioFormat};

/// Audio pump: format negotiation + PTS staging + backend feed + delay report.
///
/// Created by the session at load time (backend via
/// [`crate::open_default_backend`]) and driven from the decode thread. All
/// methods are synchronous and non-blocking beyond what the backend's own
/// `write` does; a full backend buffer drops the drain for this call (warned
/// once) and retries on the next feed.
pub struct AudioPump {
    backend: Box<dyn AudioBackend>,
    clock: Arc<MediaClock>,
    sync: AvSync,
    queue: PtsQueue<AudioFrame>,
    format: Option<AudioFormat>,
    playing_mirror: bool,
    warned_format: bool,
    warned_write: bool,
    /// Cumulative frames handed to the backend. Shared with the session so
    /// headless tests (and later the `audio-delay` surface) can observe
    /// progress without touching the decode thread.
    progress: Arc<AtomicU64>,
    /// Last polled sink delay in microseconds. Shared with the caller so the
    /// `engine_audio_delay` surface can report it without touching the decode
    /// thread (same lock-free mechanism as `progress`).
    delay_us: Arc<AtomicU64>,
}

impl AudioPump {
    /// Create a pump over `backend`, bound to the session master `clock`.
    ///
    /// The backend is configured lazily on the first fed frame (its format
    /// comes from the decoded stream, mpv `init`-negotiation order).
    pub fn new(backend: Box<dyn AudioBackend>, clock: Arc<MediaClock>) -> Self {
        Self {
            backend,
            clock: Arc::clone(&clock),
            sync: AvSync::new(clock),
            queue: PtsQueue::new(),
            format: None,
            playing_mirror: false,
            warned_format: false,
            warned_write: false,
            progress: Arc::new(AtomicU64::new(0)),
            delay_us: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Backend name passthrough (`"null"` on the headless path).
    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    /// Negotiated stream format, `None` before the first fed frame.
    pub fn format(&self) -> Option<AudioFormat> {
        self.format
    }

    /// Frames staged but not yet written.
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Cumulative frames handed to the backend.
    pub fn frames_written(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    /// Shared handle on the written counter (session observability).
    pub fn progress_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.progress)
    }

    /// Shared handle on the last polled sink delay in microseconds
    /// (caller observability, same contract as [`AudioPump::progress_handle`]).
    pub fn delay_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.delay_us)
    }

    /// Buffered audio in the sink, seconds (the `ao_get_delay` value).
    pub fn delay_seconds(&self) -> f64 {
        self.sync.buffered_audio_seconds()
    }

    /// PTS of the next sample to reach the speaker (`written − delay`).
    pub fn playing_audio_pts_us(&self) -> i64 {
        self.sync.playing_audio_pts_us()
    }

    /// PTS just past the last chunk written to the sink.
    pub fn written_pts_us(&self) -> i64 {
        self.sync.audio().written_pts_us()
    }

    /// Feed one decoded frame: negotiate, stage by PTS, drain to the backend.
    ///
    /// A mid-stream format change re-runs `init` (the backend clears its
    /// stale-format buffers there, which is correct — old bytes are in the
    /// old format). A frame whose sample format maps to nothing is dropped
    /// (warned once); a full backend buffer ends the drain for this call
    /// (warned once) and the staged frames retry on the next feed.
    pub fn feed(&mut self, frame: AudioFrame) {
        let fmt = match AudioFormat::from_frame(&frame) {
            Some(f) => f,
            None => {
                if !self.warned_format {
                    self.warned_format = true;
                    tracing::warn!(
                        sample_fmt = frame.sample_fmt,
                        "audio pump dropping frame with unknown sample format"
                    );
                }
                return;
            }
        };
        if self.format != Some(fmt) {
            match self.backend.init(fmt) {
                Ok(adopted) => {
                    // Record the REQUESTED format, not the negotiated one:
                    // backends may absorb a difference internally (e.g.
                    // WASAPI negotiates packed f32 while the stream
                    // delivers planar f32, interleaving on write), and
                    // storing `adopted` would re-init on every frame since
                    // `from_frame` keeps returning `fmt`. This comparison
                    // detects source-format changes, which is the only
                    // thing that legitimately requires re-init. The
                    // negotiated shape stays visible in the log line.
                    self.format = Some(fmt);
                    tracing::info!(
                        requested = %fmt,
                        adopted = %adopted,
                        backend = self.backend.name(),
                        "audio backend configured"
                    );
                    // Start-after-init ordering (mpv ao_init→start): when the
                    // session is already playing, the mirror transition fired
                    // before any worker existed (`start()` found
                    // `has_worker=false` and the command went nowhere), and
                    // init only now brings the worker live. Start here so the
                    // first frames actually stream; later transitions still
                    // flow through `sync_playing` untouched.
                    if self.playing_mirror {
                        self.backend.start();
                    }
                }
                Err(e) => {
                    if !self.warned_format {
                        self.warned_format = true;
                        tracing::warn!("audio backend init failed: {e}");
                    }
                    return;
                }
            }
        }
        self.queue.push(frame);
        while let Some(front) = self.queue.front() {
            match self.backend.write(front) {
                Ok(()) => {
                    let done = self.queue.pop_front().expect("front exists");
                    self.sync
                        .audio_mut()
                        .on_write(done.pts_us, done.duration_seconds());
                    self.progress.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    if !self.warned_write {
                        self.warned_write = true;
                        tracing::warn!("audio backend write failed: {e}");
                    }
                    break;
                }
            }
        }
    }

    /// Mirror the session playing gate into the backend (transition-only).
    ///
    /// Play → `set_pause(false)` + `start`; pause → `set_pause(true)`.
    /// Control failures warn (a push backend may refuse pause and let the
    /// core emulate it via `reset`) and never propagate — audio must not
    /// break video.
    pub fn sync_playing(&mut self, playing: bool) {
        if playing == self.playing_mirror {
            return;
        }
        self.playing_mirror = playing;
        tracing::debug!(playing, backend = self.backend.name(), "audio pump playing transition");
        if playing {
            // Start only once a backend is negotiated (`format` set by the
            // first feed's init): pre-first-feed no worker exists yet and
            // the command would go nowhere — init-completion in `feed`
            // starts instead (mpv ao_init→start ordering). Pause→resume
            // stays the single steady-state starter.
            if self.format.is_some() {
                let _ = self.backend.set_pause(false);
                self.backend.start();
            }
        } else if let Err(e) = self.backend.set_pause(true) {
            tracing::warn!("audio backend pause failed: {e}");
        }
    }

    /// Seek: clear device buffers, drop staged frames, re-base the sync.
    ///
    /// Mirrors mpv `mp_seek` → `clear_audio_output_buffers` +
    /// `reset_playback_state` (`player/playloop.c:418-422`). The negotiated
    /// format survives (a seek does not change the stream); the write
    /// position restarts at zero and the first post-seek `feed` re-arms it
    /// via the `max` in `on_write`. The clock re-anchor itself stays with
    /// the caller (`engine_seek` froze it at the target).
    pub fn on_seek(&mut self) {
        self.backend.reset();
        self.queue.clear();
        self.sync = AvSync::new(Arc::clone(&self.clock));
        self.delay_us.store(0, Ordering::Relaxed);
    }

    /// Refresh the sink delay from the backend and run the clock correction.
    ///
    /// Called after every drain and on iterations where no frame flowed so
    /// the sync never goes stale. Video-master mode is a no-op by design
    /// (video is already the master); audio-master re-anchors past tolerance.
    pub fn poll_delay(&mut self) {
        let delay = self.backend.get_state().delay_seconds;
        self.sync.audio_mut().set_sink_delay(delay);
        self.sync.correct_clock();
        // Mirror the clamped sink value for the shared surface (`set_sink_delay`
        // clamps identically; mpv `ao_get_delay` never reports negative).
        self.delay_us
            .store((delay.max(0.0) * 1_000_000.0) as u64, Ordering::Relaxed);
    }
}

impl Drop for AudioPump {
    fn drop(&mut self) {
        self.backend.uninit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioBackendState, AudioDeviceInfo, AudioError, NullBackend, SampleFormat};
    use std::sync::atomic::AtomicBool;

    fn s16_frame(pts_us: i64, sample_rate: u32, channels: u32, nb_samples: u32) -> AudioFrame {
        AudioFrame {
            pts_us,
            sample_rate,
            channels,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples,
            data: vec![0u8; (nb_samples * channels * 2) as usize],
            frame_number: 0,
        }
    }

    fn pump() -> AudioPump {
        AudioPump::new(Box::new(NullBackend::new()), Arc::new(MediaClock::new()))
    }

    #[test]
    fn first_frame_negotiates_format_and_feed_tracks_delay() {
        let mut p = pump();
        assert_eq!(p.backend_name(), "null");
        assert_eq!(p.format(), None);
        assert_eq!(p.frames_written(), 0);

        p.feed(s16_frame(0, 48_000, 2, 48_000));
        assert_eq!(
            p.format(),
            Some(AudioFormat {
                sample_rate: 48_000,
                channels: 2,
                format: SampleFormat::S16,
            })
        );
        assert_eq!(p.frames_written(), 1);
        assert_eq!(p.queued(), 0);

        // One second of S16 stereo @48k sits in the null sink: the delay
        // math is the backend's own (`queued / rate`), unchanged by the pump.
        p.poll_delay();
        assert!((p.delay_seconds() - 1.0).abs() < 1e-9);
        assert_eq!(p.written_pts_us(), 1_000_000);
        // Speaker is one buffered second behind the write position.
        assert_eq!(p.playing_audio_pts_us(), 0);
    }

    #[test]
    fn staged_frames_drain_in_pts_order_regardless_of_arrival() {
        // Arrival order can only diverge from PTS order while the drain is
        // stalled (in-order decode drains immediately). Stall the backend
        // with a closed gate, arrive out of order, then open the gate: the
        // drain must pop 0 → 0.5 s → 1.0 s, which the write position proves
        // (arrival order would land it at 1,010,000 + skew instead).
        struct GateBackend {
            gate: Arc<AtomicBool>,
        }
        impl AudioBackend for GateBackend {
            fn name(&self) -> &'static str {
                "gate"
            }
            fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
                Ok(requested)
            }
            fn uninit(&mut self) {}
            fn reset(&mut self) {}
            fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
                Ok(())
            }
            fn start(&mut self) {}
            fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
                if !self.gate.load(Ordering::Acquire) {
                    return Err(AudioError::Write("buffer full".into()));
                }
                Ok(())
            }
            fn get_state(&self) -> AudioBackendState {
                AudioBackendState::default()
            }
            fn list_devs(&self) -> Vec<AudioDeviceInfo> {
                vec![]
            }
        }
        let gate = Arc::new(AtomicBool::new(false));
        let mut p = AudioPump::new(
            Box::new(GateBackend {
                gate: Arc::clone(&gate),
            }),
            Arc::new(MediaClock::new()),
        );
        p.feed(s16_frame(1_000_000, 48_000, 2, 480));
        p.feed(s16_frame(0, 48_000, 2, 480));
        p.feed(s16_frame(500_000, 48_000, 2, 480));
        assert_eq!(p.frames_written(), 0);
        assert_eq!(p.queued(), 3);
        gate.store(true, Ordering::Release);
        p.feed(s16_frame(2_000_000, 48_000, 2, 480));
        assert_eq!(p.frames_written(), 4);
        assert_eq!(p.queued(), 0);
        // PTS-order drain: [0,10ms) [0.5s,0.51s) [1s,1.01s) [2s,2.01s).
        assert_eq!(p.written_pts_us(), 2_010_000);
    }

    #[test]
    fn stale_frames_after_drain_are_dropped() {
        let mut p = pump();
        p.feed(s16_frame(0, 48_000, 2, 4800));
        assert_eq!(p.frames_written(), 1);
        // PTS 0 was already presented: a retransmit at the drain point is
        // stale (at/before it) and is dropped, never replayed.
        p.feed(s16_frame(0, 48_000, 2, 4800));
        assert_eq!(p.frames_written(), 1);
        assert_eq!(p.queued(), 0);
        assert_eq!(p.written_pts_us(), 100_000);
    }

    #[test]
    fn seek_resets_buffers_and_rebases_sync() {
        let mut p = pump();
        p.sync_playing(true);
        p.feed(s16_frame(0, 48_000, 2, 48_000));
        p.feed(s16_frame(1_000_000, 48_000, 2, 48_000));
        p.poll_delay();
        assert!((p.delay_seconds() - 2.0).abs() < 1e-9);

        p.on_seek();
        p.poll_delay();
        assert_eq!(p.delay_seconds(), 0.0);
        assert_eq!(p.queued(), 0);
        assert_eq!(p.written_pts_us(), 0);
        // Format negotiation survives the seek (no re-init needed).
        assert!(p.format().is_some());

        // Post-seek frames re-arm the write position from their own PTS.
        p.feed(s16_frame(5_000_000, 48_000, 2, 4800));
        assert_eq!(p.frames_written(), 3);
        assert_eq!(p.written_pts_us(), 5_100_000);
    }

    #[test]
    fn play_pause_mirrors_into_backend_state() {
        let mut p = pump();
        // Steady state costs nothing: repeated mirrors are transition-only.
        p.sync_playing(false);
        p.sync_playing(true);
        p.sync_playing(true);
        p.feed(s16_frame(0, 10_000, 1, 10_000));
        p.poll_delay();
        assert!((p.delay_seconds() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn unknown_sample_format_drops_frame_without_writes() {
        let mut p = pump();
        let mut bad = s16_frame(0, 48_000, 2, 1024);
        bad.sample_fmt = 99;
        p.feed(bad);
        assert_eq!(p.frames_written(), 0);
        assert_eq!(p.format(), None);
        assert_eq!(p.queued(), 0);
        // A good frame still negotiates afterwards (the drop is not fatal).
        p.feed(s16_frame(0, 48_000, 2, 1024));
        assert_eq!(p.frames_written(), 1);
    }

    #[test]
    fn negotiated_format_mismatch_does_not_reinit_every_frame() {
        // WASAPI-shape regression: the stream delivers planar f32 while the
        // backend negotiates packed f32 (interleaving on write). The pump
        // must init once for the repeated request, not once per frame —
        // per-frame re-init resets the device and nothing ever plays.
        use std::sync::atomic::AtomicUsize;

        fn planar_frame(pts_us: i64) -> AudioFrame {
            let (sample_rate, channels, nb_samples) = (48_000, 2, 480);
            AudioFrame {
                pts_us,
                sample_rate,
                channels,
                sample_fmt: SampleFormat::FloatPlanar.av_value(),
                nb_samples,
                data: vec![0u8; (nb_samples * channels * 4) as usize],
                frame_number: 0,
            }
        }

        struct ConvertingBackend {
            inits: Arc<AtomicUsize>,
        }
        impl AudioBackend for ConvertingBackend {
            fn name(&self) -> &'static str {
                "converting"
            }
            fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
                self.inits.fetch_add(1, Ordering::Relaxed);
                // Absorb planar→packed like WASAPI shared mode: report the
                // packed device format while the stream stays planar.
                Ok(AudioFormat {
                    format: SampleFormat::Float,
                    ..requested
                })
            }
            fn uninit(&mut self) {}
            fn reset(&mut self) {}
            fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
                Ok(())
            }
            fn start(&mut self) {}
            fn write(&mut self, _frame: &AudioFrame) -> Result<(), AudioError> {
                Ok(())
            }
            fn get_state(&self) -> AudioBackendState {
                AudioBackendState::default()
            }
            fn list_devs(&self) -> Vec<AudioDeviceInfo> {
                vec![]
            }
        }

        let inits = Arc::new(AtomicUsize::new(0));
        let mut p = AudioPump::new(
            Box::new(ConvertingBackend {
                inits: Arc::clone(&inits),
            }),
            Arc::new(MediaClock::new()),
        );
        p.feed(planar_frame(0));
        p.feed(planar_frame(10_000));
        p.feed(planar_frame(20_000));
        assert_eq!(p.frames_written(), 3);
        assert_eq!(
            inits.load(Ordering::Relaxed),
            1,
            "one negotiation for a repeating request, not one per frame"
        );
        // The recorded format is the requested (planar) one — the
        // comparison tracks source changes, not negotiation results.
        assert_eq!(p.format().unwrap().format, SampleFormat::FloatPlanar);
    }

    #[test]
    fn start_fires_on_init_completion_while_playing() {
        // The box proved this ordering gap: `sync_playing(true)` fires
        // before the first fed frame, so `start()` finds no worker yet and
        // the command goes nowhere; init later brings the worker live but
        // nobody re-sends. Init-completion while playing must start.
        use std::sync::atomic::AtomicUsize;
        struct CountingBackend {
            starts: Arc<AtomicUsize>,
        }
        impl AudioBackend for CountingBackend {
            fn name(&self) -> &'static str {
                "counting"
            }
            fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
                Ok(requested)
            }
            fn uninit(&mut self) {}
            fn reset(&mut self) {}
            fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
                Ok(())
            }
            fn start(&mut self) {
                self.starts.fetch_add(1, Ordering::Relaxed);
            }
            fn write(&mut self, _frame: &AudioFrame) -> Result<(), AudioError> {
                Ok(())
            }
            fn get_state(&self) -> AudioBackendState {
                AudioBackendState::default()
            }
            fn list_devs(&self) -> Vec<AudioDeviceInfo> {
                vec![]
            }
        }
        fn counting_pump(starts: &Arc<AtomicUsize>) -> AudioPump {
            AudioPump::new(
                Box::new(CountingBackend {
                    starts: Arc::clone(starts),
                }),
                Arc::new(MediaClock::new()),
            )
        }

        // Playing before the first feed: the mirror transition finds no
        // init yet, so init-completion must start exactly once.
        let starts = Arc::new(AtomicUsize::new(0));
        let mut p = counting_pump(&starts);
        p.sync_playing(true);
        p.feed(s16_frame(0, 48_000, 2, 480));
        assert_eq!(p.frames_written(), 1);
        assert_eq!(
            starts.load(Ordering::Relaxed),
            1,
            "init-completion while playing starts the backend exactly once"
        );

        // Feed-then-play: the mirror transition carries the single start.
        let starts = Arc::new(AtomicUsize::new(0));
        let mut p = counting_pump(&starts);
        p.feed(s16_frame(0, 48_000, 2, 480));
        assert_eq!(starts.load(Ordering::Relaxed), 0);
        p.sync_playing(true);
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        p.feed(s16_frame(10_000, 48_000, 2, 480));
        assert_eq!(starts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn mid_stream_format_change_reinits_backend() {
        let mut p = pump();
        p.feed(s16_frame(0, 48_000, 2, 4800));
        assert_eq!(p.frames_written(), 1);
        // Same stream at 44.1 kHz: re-init clears stale-format bytes (the
        // null `init` drains) and adopts the new rate.
        p.feed(s16_frame(100_000, 44_100, 2, 4410));
        assert_eq!(p.frames_written(), 2);
        assert_eq!(p.format().unwrap().sample_rate, 44_100);
        p.poll_delay();
        assert!((p.delay_seconds() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn full_backend_buffer_stages_and_retries_on_next_feed() {
        /// Backend with a controllable write gate: closed ⇒ `write` fails
        /// (full device buffer); open ⇒ accepts. Proves the staged frame
        /// retries through once space frees, instead of being lost.
        struct GateBackend {
            gate: Arc<AtomicBool>,
            written: Arc<AtomicU64>,
            rate: u32,
        }
        impl AudioBackend for GateBackend {
            fn name(&self) -> &'static str {
                "gate"
            }
            fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
                self.rate = requested.sample_rate;
                Ok(requested)
            }
            fn uninit(&mut self) {}
            fn reset(&mut self) {}
            fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
                Ok(())
            }
            fn start(&mut self) {}
            fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
                if !self.gate.load(Ordering::Acquire) {
                    return Err(AudioError::Write("buffer full".into()));
                }
                self.written
                    .fetch_add(frame.nb_samples as u64, Ordering::Relaxed);
                Ok(())
            }
            fn get_state(&self) -> AudioBackendState {
                AudioBackendState {
                    playing: true,
                    delay_seconds: 0.0,
                    free_samples: u64::MAX,
                    queued_samples: self.written.load(Ordering::Relaxed),
                }
            }
            fn list_devs(&self) -> Vec<AudioDeviceInfo> {
                vec![]
            }
        }

        let gate = Arc::new(AtomicBool::new(false));
        let written = Arc::new(AtomicU64::new(0));
        let mut p = AudioPump::new(
            Box::new(GateBackend {
                gate: Arc::clone(&gate),
                written: Arc::clone(&written),
                rate: 0,
            }),
            Arc::new(MediaClock::new()),
        );
        // Gate closed: negotiation still runs, but nothing is written and
        // the frame stages for retry.
        p.feed(s16_frame(0, 48_000, 2, 1024));
        assert_eq!(p.frames_written(), 0);
        assert_eq!(p.queued(), 1);
        // Gate opens: the next feed drains the staged frame first (PTS
        // order — the staged 0-PTS frame precedes the new one), then the
        // new frame.
        gate.store(true, Ordering::Release);
        p.feed(s16_frame(21_333, 48_000, 2, 1024));
        assert_eq!(p.frames_written(), 2);
        assert_eq!(p.queued(), 0);
        assert_eq!(written.load(Ordering::Relaxed), 2048);
    }

    /// Backend that records `uninit` so the pump's Drop wiring is observable.
    struct UninitProbe {
        inner: NullBackend,
        flag: Arc<AtomicBool>,
    }

    impl AudioBackend for UninitProbe {
        fn name(&self) -> &'static str {
            "uninit-probe"
        }
        fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
            self.inner.init(requested)
        }
        fn uninit(&mut self) {
            self.flag.store(true, Ordering::Release);
            self.inner.uninit();
        }
        fn reset(&mut self) {
            self.inner.reset();
        }
        fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
            self.inner.set_pause(paused)
        }
        fn start(&mut self) {
            self.inner.start();
        }
        fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
            self.inner.write(frame)
        }
        fn get_state(&self) -> AudioBackendState {
            self.inner.get_state()
        }
        fn list_devs(&self) -> Vec<AudioDeviceInfo> {
            self.inner.list_devs()
        }
    }

    #[test]
    fn drop_runs_backend_uninit() {
        let flag = Arc::new(AtomicBool::new(false));
        let p = AudioPump::new(
            Box::new(UninitProbe {
                inner: NullBackend::new(),
                flag: Arc::clone(&flag),
            }),
            Arc::new(MediaClock::new()),
        );
        assert_eq!(p.backend_name(), "uninit-probe");
        drop(p);
        assert!(flag.load(Ordering::Acquire));
    }
}
