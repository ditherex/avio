//! macOS CoreAudio AUHAL backend — real-shape design plus honest stub.
//!
//! Primary macOS backend per `docs/08-audio-design.md` §3. The oracle is mpv:
//! `../mpv/audio/out/ao_coreaudio.c` (macOS HAL output-unit setup, latency
//! accounting) and `../mpv/audio/out/ao_audiounit.m` (pull render-callback
//! shape, device setup, `outputLatency` delay query).
//!
//! # Pull model
//!
//! AUHAL is pull-based: the device calls back for data instead of accepting
//! queued writes. mpv registers `render_cb_lpcm` through
//! `kAudioUnitProperty_SetRenderCallback` (`ao_coreaudio.c:334`) and the
//! callback fills the device buffer list from PTS-tagged queued data
//! (`ao_audiounit.m:86`, `ao_coreaudio.c:84`). This module models that feed
//! with [`PullFeed`]: the playback layer stages PTS-tagged quanta, and one
//! `take_frames` call models one render-callback service. Underrun padding
//! with silence stays the caller's job, as in mpv.
//!
//! # Device setup (planned, macOS work)
//!
//! `kAudioUnitType_Output` with `kAudioUnitSubType_HALOutput` for an explicit
//! device and `kAudioUnitSubType_DefaultOutput` otherwise
//! (`ao_coreaudio.c:291-292`); stream format through
//! `kAudioUnitProperty_StreamFormat`; start/stop through
//! `AudioOutputUnitStart`/`AudioOutputUnitStop`. See [`device`] for the
//! ordered sequence.
//!
//! # Delay model
//!
//! Total delay is hardware latency plus queued frames (`ao_coreaudio.c:96`).
//! Hardware latency sums the AudioUnit `kAudioUnitProperty_Latency` property
//! and the device latency frames (`kAudioDevicePropertyLatency`, buffer frame
//! size, safety offset) (`ao_coreaudio.c:58-78`,
//! `ao_coreaudio_utils.c:426`); timestamp latency comes from the callback
//! `AudioTimeStamp` (`ao_coreaudio_utils.c:301`). [`delay_seconds`] and
//! [`callback_latency_ns`] are the pure halves of that accounting.
//!
//! # Status
//!
//! Honest stub. [`AuhalBackend`] implements the full [`AudioBackend`] trait
//! surface but every device operation fails with an unavailability diagnostic:
//! no fake success, no silent no-op playback. The pure negotiation, feed, and
//! delay-math helpers are real and unit-tested headlessly. Live device work
//! waits on the [`device`] sequence plus the dependency proposal below.
//!
//! [`AudioBackend`]: crate::AudioBackend

// DEPENDENCY PROPOSAL (needs user approval — NOT added; audio/Cargo.toml untouched):
//
// Direction: objc2 (Rust-idiomatic Apple bindings). Never metal-rs (GPU crate,
// irrelevant to audio).
//
// Crates (latest versions verified against crates.io on 2026-10-12):
//   objc2                    = "0.6.5"
//   objc2-foundation         = "0.3.2"
//   objc2-audio-toolbox      = "0.3.2"
//   objc2-core-audio         = "0.3.2"
//   objc2-core-audio-types   = "0.3.2"
//
// Feature wiring in audio/Cargo.toml (mirrors the `cpal-output` pattern so
// default builds never need Apple headers):
//   [target.'cfg(target_os = "macos")'.dependencies]
//   objc2                  = { version = "0.6.5", optional = true }
//   objc2-foundation       = { version = "0.3.2", optional = true }
//   objc2-audio-toolbox    = { version = "0.3.2", optional = true,
//                             default-features = false,
//                             features = ["AudioUnit", "AudioOutputUnit",
//                                         "AudioComponent", "AudioFormat",
//                                         "AudioUnitProperties"] }
//   objc2-core-audio       = { version = "0.3.2", optional = true }
//   objc2-core-audio-types = { version = "0.3.2", optional = true }
//   [features]
//   auhal-output = ["dep:objc2", "dep:objc2-foundation",
//                   "dep:objc2-audio-toolbox", "dep:objc2-core-audio",
//                   "dep:objc2-core-audio-types"]
// Default OFF everywhere (including macOS); the Mac box enables
// `--features auhal-output` at validation time. Transitive needs
// (objc2-core-foundation, libc, bitflags, block2) arrive through
// objc2-audio-toolbox; no other new crates. Licenses (Zlib OR Apache-2.0 OR
// MIT) match the workspace.

use std::collections::VecDeque;

use crate::{
    AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat, SampleFormat,
};
use engine_decode::AudioFrame;

// NOTE (wiring): this file is a real module (`mod auhal;` in
// `audio/src/lib.rs`) with `crate::` imports. The macOS work adds the live
// device sequence on the objc2 bindings from the DEPENDENCY PROPOSAL above.

// ── Availability ─────────────────────────────────────────────────────────────

/// Whether a live AUHAL device can be opened by this build.
///
/// Always false until the [`device`] sequence lands on the objc2 bindings
/// above. Kept as a function (not a constant) so the future backend flips
/// one body instead of every call site.
pub fn is_available() -> bool {
    false
}

/// Human-readable reason [`is_available`] is false. Surfaced in every
/// [`AudioError`] this stub returns.
pub fn unavailable_reason() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "AUHAL backend not yet wired: objc2 AudioToolbox bindings pending (see DEPENDENCY PROPOSAL)"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "AUHAL is a macOS-only backend on a non-macOS host; objc2 AudioToolbox bindings also pending (see DEPENDENCY PROPOSAL)"
    }
}

// ── AuhalBackend (honest stub) ───────────────────────────────────────────────

/// macOS CoreAudio AUHAL backend.
///
/// Full [`AudioBackend`] trait surface, unavailable diagnostics, no fake
/// success: `init`/`write`/`set_pause` fail honestly, `get_state` reports an
/// idle device (not playing, zero delay, zero free space — zero free, not
/// unbounded, because no writes can be accepted), and `list_devs` is empty
/// because enumeration needs the Apple SDK.
pub struct AuhalBackend {
    _private: (),
}

impl AuhalBackend {
    /// Create the backend. Opening the device happens in [`AudioBackend::init`].
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl Default for AuhalBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioBackend for AuhalBackend {
    fn name(&self) -> &'static str {
        "auhal"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        let _ = requested;
        Err(AudioError::Init(format!(
            "AUHAL unavailable: {}",
            unavailable_reason()
        )))
    }

    fn uninit(&mut self) {}

    fn reset(&mut self) {}

    fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
        Err(AudioError::Control(format!(
            "AUHAL unavailable (device not open): {}",
            unavailable_reason()
        )))
    }

    fn start(&mut self) {}

    fn write(&mut self, _frame: &AudioFrame) -> Result<(), AudioError> {
        Err(AudioError::Write(format!(
            "AUHAL unavailable (device not open): {}",
            unavailable_reason()
        )))
    }

    fn get_state(&self) -> AudioBackendState {
        AudioBackendState {
            playing: false,
            delay_seconds: 0.0,
            free_samples: 0,
            queued_samples: 0,
        }
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        Vec::new()
    }
}

// ── Negotiation math (pure; models the mpv `init` fallback echo) ─────────────

/// Adopt a channel count for `requested` channels on a device with at most
/// `device_max` channels.
///
/// Models the mpv rule (`ao_audiounit.m` device setup): stereo hardware (or
/// unknown capability, `device_max == 0`) falls back to stereo; otherwise the
/// backend adopts `min(requested, device_max)`. A zero `requested` count is
/// invalid input and also falls back to stereo. AUHAL takes the source rate
/// through the stream format, so no rate fallback applies here.
pub fn negotiate_channels(requested: u32, device_max: u32) -> u32 {
    if requested == 0 || device_max <= 2 {
        2
    } else {
        requested.min(device_max)
    }
}

/// Adopt the stream format the AUHAL unit would be configured with.
///
/// Keeps the source rate (the unit's `AudioStreamBasicDescription` carries the
/// source rate; the device converts), negotiates channels through
/// [`negotiate_channels`], and de-planarizes the sample format: this engine
/// converts to the adopted format before staging, and the render callback
/// fans packed frames out to the unit's buffers.
pub fn negotiate_format(requested: AudioFormat, device_max_channels: u32) -> AudioFormat {
    let format = match requested.format {
        SampleFormat::U8Planar => SampleFormat::U8,
        SampleFormat::S16Planar => SampleFormat::S16,
        SampleFormat::S32Planar => SampleFormat::S32,
        SampleFormat::FloatPlanar => SampleFormat::Float,
        SampleFormat::DoublePlanar => SampleFormat::Double,
        packed => packed,
    };
    AudioFormat {
        sample_rate: requested.sample_rate,
        channels: negotiate_channels(requested.channels, device_max_channels),
        format,
    }
}

// ── PullFeed (pure; models one render-callback service) ──────────────────────

/// One staged PTS-tagged quantum of source audio (metadata only; the live
/// backend holds the sample bytes alongside and memcpys them into the unit's
/// buffer list during the callback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagedQuantum {
    /// PTS of the first sample, microseconds.
    pub pts_us: i64,
    /// Samples per channel in this quantum.
    pub nb_samples: u32,
}

/// PTS-tagged staging queue drained by the pull callback.
///
/// Models the mpv data path: the player queues decoded (PTS-tagged) audio and
/// each `render_cb_lpcm` invocation consumes up to the requested frame count
/// (`ao_audiounit.m:86`). One [`PullFeed::take_frames`] call models one
/// callback service: it drains FIFO, returns what it could, and the caller
/// pads any remainder with silence. `clear` models seek/`reset`.
#[derive(Debug, Default)]
pub struct PullFeed {
    queue: VecDeque<StagedQuantum>,
    queued_samples: u64,
}

impl PullFeed {
    /// Empty feed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage one decoded quantum. Zero-length quanta are ignored.
    pub fn stage(&mut self, pts_us: i64, nb_samples: u32) {
        if nb_samples == 0 {
            return;
        }
        self.queue.push_back(StagedQuantum {
            pts_us,
            nb_samples,
        });
        self.queued_samples += nb_samples as u64;
    }

    /// Serve one render callback asking for `frames` samples per channel.
    ///
    /// Returns `(served, start_pts_us)`: how many samples were drained and the
    /// PTS of the first served sample (`None` when the feed was empty). Short
    /// service means underrun; the caller pads the rest with silence.
    pub fn take_frames(&mut self, frames: u32) -> (u32, Option<i64>) {
        let rate = self.rate_hint();
        let mut want = frames;
        let mut served = 0u32;
        let mut start_pts_us = None;
        while want > 0 {
            let front = match self.queue.front_mut() {
                Some(q) => q,
                None => break,
            };
            if start_pts_us.is_none() {
                start_pts_us = Some(front.pts_us);
            }
            let take = want.min(front.nb_samples);
            front.nb_samples -= take;
            // Advance the surviving head's PTS past the consumed prefix.
            front.pts_us = quantum_end_pts_us(front.pts_us, take, rate);
            want -= take;
            served += take;
            self.queued_samples -= take as u64;
            if front.nb_samples == 0 {
                self.queue.pop_front();
            }
        }
        (served, start_pts_us)
    }

    /// Samples per channel still staged.
    pub fn queued_samples(&self) -> u64 {
        self.queued_samples
    }

    /// Whether nothing is staged.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Drop everything (seek / `reset` analog). The live backend also stops
    /// the unit; ordering (stop, then clear) follows mpv.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.queued_samples = 0;
    }

    /// Rate hint used only to advance a partially consumed head's PTS.
    /// Fixed at construction time by the adopted format in the live backend;
    /// the stub feed has no format yet, so heads advance by sample count at a
    /// nominal rate. Callers that need exact deadline math use
    /// [`quantum_end_pts_us`] with the adopted rate directly.
    fn rate_hint(&self) -> u32 {
        let _ = self;
        48_000
    }
}

/// End PTS (microseconds) of `frames` samples starting at `start_pts_us`.
///
/// Used to tag served data with its presentation deadline: mpv hands
/// `ao_read_data` an end time built from now plus device, timestamp, and
/// queued-frame latency (`ao_coreaudio.c:96`). Zero rate returns the start
/// unchanged.
pub fn quantum_end_pts_us(start_pts_us: i64, frames: u32, sample_rate: u32) -> i64 {
    if sample_rate == 0 || frames == 0 {
        return start_pts_us;
    }
    start_pts_us.saturating_add(frames as i64 * 1_000_000 / sample_rate as i64)
}

// ── Delay math (pure; the mpv latency-accounting halves) ─────────────────────

/// Total output delay in seconds: queued device frames plus hardware latency
/// frames at `sample_rate`.
///
/// Models `end += hw_latency_ns + ca_get_latency(ts) + ca_frames_to_ns(frames)`
/// (`ao_coreaudio.c:96`): the caller adds hardware frames (AudioUnit latency
/// property plus device latency frames, `ao_coreaudio.c:58-78`) and the queued
/// frames the callback has not served yet. Zero rate yields zero delay.
pub fn delay_seconds(queued_frames: u64, hw_latency_frames: u64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        0.0
    } else {
        queued_frames.saturating_add(hw_latency_frames) as f64 / sample_rate as f64
    }
}

/// Timestamp latency of one render callback in host ticks.
///
/// Models `ca_get_latency` (`ao_coreaudio_utils.c:301`): the callback stamp
/// lies in the future by the time the unit renders, and a stamp at or behind
/// now contributes zero. Callers convert ticks with
/// `AudioConvertHostTimeToNanos` on real hardware; tick==nanosecond is an
/// Apple-Silicon property, never assumed here.
pub fn callback_latency_ticks(stamp_host_time: u64, now_host_time: u64) -> u64 {
    stamp_host_time.saturating_sub(now_host_time)
}

// ── device (planned macOS sequence; objc2 work goes here) ────────────────────

/// Planned macOS-only device sequence. Compiles on macOS today with std plus
/// crate types only; every step that touches Apple APIs fails honestly until
/// the DEPENDENCY PROPOSAL crates land.
///
/// Ordered setup (oracle `ao_coreaudio.c`):
/// 1. Resolve the device: explicit `AudioDeviceID` through
///    `kAudioHardwarePropertyDefaultOutputDevice` for `list_devs` picks,
///    else the default output device (`ao_coreaudio.c:480`).
/// 2. Find the component: `kAudioUnitType_Output` with
///    `kAudioUnitSubType_HALOutput` (explicit device) or
///    `kAudioUnitSubType_DefaultOutput` (`ao_coreaudio.c:291-292`).
/// 3. `AudioComponentInstanceNew`, then `AudioUnitInitialize`.
/// 4. Set the adopted [`AudioFormat`] as `AudioStreamBasicDescription`
///    through `kAudioUnitProperty_StreamFormat` (input scope, element 0).
/// 5. Link an explicit device through `kAudioOutputUnitProperty_CurrentDevice`.
/// 6. Register the [`PullFeed`]-draining `AURenderCallbackStruct` through
///    `kAudioUnitProperty_SetRenderCallback` (`ao_coreaudio.c:334`).
/// 7. Snapshot `kAudioUnitProperty_Latency` plus device latency frames into
///    the [`delay_seconds`] hardware term (`ao_coreaudio.c:58-78`).
///    Re-snapshot on every `start` (`ao_audiounit.m:225` refreshes
///    `outputLatency` there).
///
/// Teardown reverses construction (`AudioOutputUnitStop`,
/// `AudioUnitUninitialize`, `AudioComponentInstanceDispose`), matching
/// `uninit` in both mpv files.
#[cfg(target_os = "macos")]
pub mod device {
    use crate::{AudioError, AudioFormat};

    /// Planned device open. Always fails honestly until the objc2 bindings
    /// land; the Mac agent replaces this body step by step per the sequence
    /// above, keeping each step's error a distinct `AudioError::Init`.
    pub fn open(_adopted: AudioFormat) -> Result<(), AudioError> {
        Err(AudioError::Init(format!(
            "AUHAL device open not yet implemented: {}",
            super::unavailable_reason()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(channels: u32, format: SampleFormat) -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels,
            format,
        }
    }

    #[test]
    fn stub_name_is_auhal() {
        assert_eq!(AuhalBackend::new().name(), "auhal");
    }

    #[test]
    fn stub_is_unavailable_with_reason() {
        assert!(!is_available());
        assert!(!unavailable_reason().is_empty());
    }

    #[test]
    fn stub_init_fails_honestly() {
        let mut b = AuhalBackend::new();
        let err = b.init(fmt(2, SampleFormat::S16)).unwrap_err();
        assert!(
            matches!(err, AudioError::Init(_)),
            "init must fail as Init, got {err:?}"
        );
        assert!(
            err.to_string().contains("unavailable"),
            "diagnostic must say unavailable, got {err}"
        );
    }

    #[test]
    fn stub_write_fails_without_device() {
        let mut b = AuhalBackend::new();
        let frame = AudioFrame {
            pts_us: 0,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 1024,
            data: vec![0u8; 4096],
            frame_number: 0,
        };
        let err = b.write(&frame).unwrap_err();
        assert!(matches!(err, AudioError::Write(_)));
    }

    #[test]
    fn stub_pause_fails_without_device() {
        let mut b = AuhalBackend::new();
        assert!(matches!(
            b.set_pause(true).unwrap_err(),
            AudioError::Control(_)
        ));
    }

    #[test]
    fn stub_state_is_idle_zeros_and_reset_is_safe() {
        let mut b = AuhalBackend::default();
        b.start();
        b.reset();
        b.uninit();
        let st = b.get_state();
        assert!(!st.playing);
        assert_eq!(st.delay_seconds, 0.0);
        assert_eq!(st.free_samples, 0);
        assert_eq!(st.queued_samples, 0);
    }

    #[test]
    fn channel_negotiation_follows_stereo_rule() {
        assert_eq!(negotiate_channels(6, 2), 2);
        assert_eq!(negotiate_channels(2, 2), 2);
        assert_eq!(negotiate_channels(1, 1), 2);
        assert_eq!(negotiate_channels(6, 0), 2);
        assert_eq!(negotiate_channels(0, 8), 2);
        assert_eq!(negotiate_channels(6, 8), 6);
        assert_eq!(negotiate_channels(8, 6), 6);
    }

    #[test]
    fn format_negotiation_keeps_rate_and_deplanarizes() {
        let adopted = negotiate_format(
            AudioFormat {
                sample_rate: 44_100,
                channels: 6,
                format: SampleFormat::FloatPlanar,
            },
            8,
        );
        assert_eq!(adopted.sample_rate, 44_100);
        assert_eq!(adopted.channels, 6);
        assert_eq!(adopted.format, SampleFormat::Float);

        let stereo = negotiate_format(fmt(6, SampleFormat::S16), 2);
        assert_eq!(stereo.channels, 2);
        assert_eq!(stereo.format, SampleFormat::S16);

        let packed = negotiate_format(fmt(2, SampleFormat::S16), 8);
        assert_eq!(packed, fmt(2, SampleFormat::S16));
    }

    #[test]
    fn pull_feed_serves_fifo_and_tracks_queue() {
        let mut feed = PullFeed::new();
        assert!(feed.is_empty());
        feed.stage(0, 1024);
        feed.stage(21_333, 512);
        assert_eq!(feed.queued_samples(), 1536);

        let (served, start) = feed.take_frames(1024);
        assert_eq!((served, start), (1024, Some(0)));
        assert_eq!(feed.queued_samples(), 512);

        // Partial head keeps its remainder with an advanced PTS.
        feed.stage(32_000, 1024);
        let (served, start) = feed.take_frames(1024);
        assert_eq!(served, 1024);
        assert_eq!(start, Some(21_333));
        assert_eq!(feed.queued_samples(), 512);
    }

    #[test]
    fn pull_feed_underrun_serves_short_and_clears_on_seek() {
        let mut feed = PullFeed::new();
        feed.stage(0, 256);
        let (served, start) = feed.take_frames(1024);
        assert_eq!((served, start), (256, Some(0)));
        assert!(feed.is_empty());

        // Empty feed: nothing served, no PTS.
        assert_eq!(feed.take_frames(512), (0, None));

        feed.stage(0, 512);
        feed.clear();
        assert!(feed.is_empty());
        assert_eq!(feed.queued_samples(), 0);
    }

    #[test]
    fn quantum_end_pts_math() {
        assert_eq!(quantum_end_pts_us(1_000_000, 48_000, 48_000), 2_000_000);
        assert_eq!(quantum_end_pts_us(0, 1024, 48_000), 21_333);
        assert_eq!(quantum_end_pts_us(5, 0, 48_000), 5);
        assert_eq!(quantum_end_pts_us(5, 1024, 0), 5);
    }

    #[test]
    fn delay_math_sums_queue_and_hardware() {
        assert_eq!(delay_seconds(48_000, 0, 48_000), 1.0);
        assert_eq!(delay_seconds(0, 512, 48_000), 512.0 / 48_000.0);
        assert_eq!(delay_seconds(1024, 512, 0), 0.0);
    }

    #[test]
    fn callback_latency_clamps_past_stamps_at_zero() {
        assert_eq!(callback_latency_ticks(200, 100), 100);
        assert_eq!(callback_latency_ticks(100, 200), 0);
        assert_eq!(callback_latency_ticks(100, 100), 0);
    }
}
