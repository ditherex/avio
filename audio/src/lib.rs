//! Audio backend abstraction — the AO layer, modeled on mpv's `struct ao_driver`.
//!
//! Mirrors the video "expose real backends" principle (`docs/08-audio-design.md`):
//! each platform gets its native backend (PipeWire/PulseAudio on Linux, WASAPI
//! on Windows, CoreAudio AUHAL on macOS), and the C ABI exposes what the backend
//! actually is, not a fictional universal one. A [`NullBackend`] exists for
//! headless runs and CI, matching the video "no device" path (`ao_null`).
//!
//! # The mpv model (`audio/out/internal.h:130-199`)
//!
//! `struct ao_driver` is a vtable with `init`/`uninit`/`reset`/`set_pause`/
//! `start`/`write`/`get_state`/`list_devs`. Two consumption models exist:
//!
//! * **pull-based** (CoreAudio AUHAL): the device calls back for data;
//!   `reset`/`set_pause`/`start` manage the callback.
//! * **push-based** (PipeWire/PulseAudio/WASAPI shared mode): the player queues
//!   data with [`AudioBackend::write`] and the driver reports free space and
//!   device delay via [`AudioBackendState`].
//!
//! The [`AudioBackend`] trait below is that exact shape. Implementers expose a
//! **delay** (seconds of audio buffered in the device + on the wire) so the A/V
//! clock can be corrected — the role `ao_get_delay` plays in mpv.
//!
//! # Status
//!
//! The trait, negotiation types, and the headless [`NullBackend`] are implemented
//! and unit-tested here. The interim audible backend ([`CpalBackend`], behind
//! the `cpal-output` cargo feature, default OFF) drives the default output
//! device via cpal with rubato device-rate resampling. The per-platform native
//! backends (PipeWire/WASAPI/AUHAL) are Phase 5 and hardware-gated; their
//! lifetime lives in the C ABI layer (`engine_audio_*`, sketched in
//! `docs/08-audio-design.md` §5).

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(feature = "cpal-output")]
mod cpal_backend;
#[cfg(feature = "cpal-output")]
pub use cpal_backend::{probe_output_devices, CpalBackend, OutputPipeline};

// Native Windows backend (Phase 5, WASAPI leg). Module + constructor only;
// default-backend selection stays in `open_default_backend` below (the
// coordinator wires selection later).
#[cfg(feature = "wasapi")]
mod wasapi;
#[cfg(feature = "wasapi")]
pub use wasapi::{
    device_delay_seconds, negotiate_exclusive, negotiate_shared, plan_feed, wasapi_backend,
    ExclusiveCandidate, FeedPlan, WasapiBackend, WasapiMixFormat, WasapiShareMode,
};

mod pump;
pub use pump::AudioPump;

mod auhal;
pub use auhal::{
    asbd_params, auhal_backend, callback_latency_ticks, encode_sample_f32, negotiate_channels,
    probe_has_output as auhal_probe_has_output, AsbdParams, AuhalBackend, PullFeed, StagedQuantum,
};
pub use auhal::{delay_seconds as auhal_delay_seconds, negotiate_format as auhal_negotiate_format};
pub use auhal::{
    is_available as auhal_is_available, unavailable_reason as auhal_unavailable_reason,
};
pub use auhal::{quantum_end_pts_us, K_AUDIO_FORMAT_FLAG_IS_PACKED, K_AUDIO_FORMAT_FLAG_IS_SIGNED};
pub use auhal::{K_AUDIO_FORMAT_FLAG_IS_FLOAT, K_AUDIO_FORMAT_LINEAR_PCM};
mod pipewire;
pub use pipewire::{
    buffer_bytes, channel_positions, daemon_socket_path, pipewire_backend, plane_count,
    probe_has_server as pipewire_probe_has_server, spa_pcm_format, stride_bytes, PipewireBackend,
    SpaChannel, SpaPcmFormat,
};
pub use pipewire::{
    delay_seconds as pipewire_delay_seconds, negotiate_format as pipewire_negotiate_format,
};

use engine_core::EngineError;
use engine_decode::AudioFrame;
use thiserror::Error;

// ── AudioError ───────────────────────────────────────────────────────────────

/// Audio-backend errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AudioError {
    /// Device init failed (e.g. no device, or the negotiated format is not
    /// supported even after fallback).
    #[error("audio init failed: {0}")]
    Init(String),

    /// Writing samples failed (device closed / buffer overrun).
    #[error("audio write failed: {0}")]
    Write(String),

    /// The requested format cannot be produced by this backend.
    #[error("unsupported audio format {0}")]
    UnsupportedFormat(String),

    /// A device control operation failed (pause/resume on a live stream).
    /// Push backends whose hardware cannot pause surface it here so the
    /// caller can emulate pause via `reset`; see `AudioBackend::set_pause`.
    #[error("audio control failed: {0}")]
    Control(String),
}

impl From<AudioError> for EngineError {
    fn from(e: AudioError) -> Self {
        EngineError::DecodeError {
            code: -1,
            msg: e.to_string(),
        }
    }
}

// ── SampleFormat ─────────────────────────────────────────────────────────────

/// Sample format, mirroring the core `AV_SAMPLE_FMT_*` values (packed + planar).
///
/// The discriminant is the raw FFmpeg enum value so conversion from a decoded
/// frame's `sample_fmt` (an `AVSampleFormat` stored as `i32`) is a plain map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum SampleFormat {
    /// `AV_SAMPLE_FMT_U8`, packed u8.
    U8 = 0,
    /// `AV_SAMPLE_FMT_S16`, packed i16.
    S16 = 1,
    /// `AV_SAMPLE_FMT_S32`, packed i32.
    S32 = 2,
    /// `AV_SAMPLE_FMT_FLT`, packed f32.
    Float = 3,
    /// `AV_SAMPLE_FMT_DBL`, packed f64.
    Double = 4,
    /// `AV_SAMPLE_FMT_U8P`, planar u8.
    U8Planar = 5,
    /// `AV_SAMPLE_FMT_S16P`, planar i16.
    S16Planar = 6,
    /// `AV_SAMPLE_FMT_S32P`, planar i32.
    S32Planar = 7,
    /// `AV_SAMPLE_FMT_FLTP`, planar f32.
    FloatPlanar = 8,
    /// `AV_SAMPLE_FMT_DBLP`, planar f64.
    DoublePlanar = 9,
}

impl SampleFormat {
    /// Convert an `AVSampleFormat` integer value (as carried by
    /// [`AudioFrame::sample_fmt`]) into a [`SampleFormat`].
    pub fn from_av(value: i32) -> Option<SampleFormat> {
        Some(match value {
            0 => SampleFormat::U8,
            1 => SampleFormat::S16,
            2 => SampleFormat::S32,
            3 => SampleFormat::Float,
            4 => SampleFormat::Double,
            5 => SampleFormat::U8Planar,
            6 => SampleFormat::S16Planar,
            7 => SampleFormat::S32Planar,
            8 => SampleFormat::FloatPlanar,
            9 => SampleFormat::DoublePlanar,
            _ => return None,
        })
    }

    /// Raw `AVSampleFormat` integer value.
    pub fn av_value(self) -> i32 {
        self as i32
    }

    /// Whether this format stores each channel in its own plane.
    pub fn is_planar(self) -> bool {
        matches!(
            self,
            SampleFormat::U8Planar
                | SampleFormat::S16Planar
                | SampleFormat::S32Planar
                | SampleFormat::FloatPlanar
                | SampleFormat::DoublePlanar
        )
    }

    /// Bytes used by a single sample of a single channel.
    pub fn bytes_per_sample(self) -> u32 {
        match self {
            SampleFormat::U8 | SampleFormat::U8Planar => 1,
            SampleFormat::S16 | SampleFormat::S16Planar => 2,
            SampleFormat::S32
            | SampleFormat::S32Planar
            | SampleFormat::Float
            | SampleFormat::FloatPlanar => 4,
            SampleFormat::Double | SampleFormat::DoublePlanar => 8,
        }
    }
}

// ── AudioFormat ──────────────────────────────────────────────────────────────

/// A negotiated audio stream format: sample rate × channel count × sample type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    /// Sample rate in Hz (e.g. 48000).
    pub sample_rate: u32,
    /// Number of channels.
    pub channels: u32,
    /// Sample format.
    pub format: SampleFormat,
}

impl AudioFormat {
    /// Describe the format of a decoded frame.
    pub fn from_frame(frame: &AudioFrame) -> Option<AudioFormat> {
        let format = SampleFormat::from_av(frame.sample_fmt)?;
        Some(AudioFormat {
            sample_rate: frame.sample_rate,
            channels: frame.channels,
            format,
        })
    }

    /// Bytes for one frame (one sample per channel).
    pub fn bytes_per_frame(self) -> u32 {
        self.channels * self.format.bytes_per_sample()
    }

    /// Bytes for `nb_samples` frames.
    pub fn bytes_for_samples(self, nb_samples: u32) -> u64 {
        self.bytes_per_frame() as u64 * nb_samples as u64
    }

    /// Wall-clock duration of `nb_samples`.
    pub fn duration_seconds(self, nb_samples: u32) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            nb_samples as f64 / self.sample_rate as f64
        }
    }
}

impl std::fmt::Display for AudioFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}ch/{:?} @ {}Hz",
            self.channels, self.format, self.sample_rate
        )
    }
}

// ── AudioBackendState ────────────────────────────────────────────────────────

/// Snapshot of a backend's output state, refreshed on every poll — the role of
/// mpv's `mp_pcm_state` (`audio/out/internal.h`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioBackendState {
    /// Whether samples are currently reaching the device.
    pub playing: bool,
    /// Seconds of audio buffered in the device + on the wire (mpv `ao_get_delay`).
    pub delay_seconds: f64,
    /// Samples (per channel) the device can still accept before its buffer is
    /// full. `u64::MAX` when unbounded (e.g. the null backend).
    pub free_samples: u64,
    /// Samples (per channel) queued but not yet played.
    pub queued_samples: u64,
}

// ── AudioDeviceInfo ──────────────────────────────────────────────────────────

/// A backend-enumerated output device (mpv `ao_device_list` / `list_devs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    /// Stable device id (opaque to consumers; pass back to `init`).
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Whether this is the system default device.
    pub is_default: bool,
}

// ── AudioBackend ─────────────────────────────────────────────────────────────

/// The audio-output vtable, modeled on mpv's `struct ao_driver`
/// (`audio/out/internal.h:130-199`).
///
/// Implementers are owned by the playback layer and driven from a single audio
/// thread, so the trait is not `Sync` — a backend need only be `Send`.
pub trait AudioBackend: Send {
    /// A short stable name for diagnostics (`"null"`, `"pipewire"`, `"wasapi"`).
    fn name(&self) -> &'static str;

    /// Open the device and negotiate the stream format.
    ///
    /// Returns the *adopted* format — a backend that cannot do `requested`
    /// exactly may fall back (e.g. channel count, then sample format) and echo
    /// what it actually uses, exactly like `ao_driver::init` updating `ao`
    /// fields on fallback. The caller must convert decoded audio to the adopted
    /// format before writing.
    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError>;

    /// Close the device. The backend must not be used afterwards.
    fn uninit(&mut self);

    /// Stop playback and return to the post-`init` state, clearing all buffers
    /// (mpv `ao_driver::reset`). Seek calls this before the clock re-anchors.
    fn reset(&mut self);

    /// Pause/unpause playback. Push backends may refuse and let the core
    /// emulate pause via `reset`; the null backend implements it directly.
    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError>;

    /// Begin playback of already-queued data (mpv `ao_driver::start`).
    fn start(&mut self);

    /// Queue decoded samples. Must NOT start playback (mpv `ao_driver::write`).
    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError>;

    /// Current output state: playing / delay / free space (mpv `get_state`).
    fn get_state(&self) -> AudioBackendState;

    /// Enumerate output devices (mpv `list_devs` / `ao_hotplug_event` source).
    fn list_devs(&self) -> Vec<AudioDeviceInfo>;
}

// ── Default backend selection (Track D) ────────────────────────────────────

/// Open the default output backend for this build: platform default first,
/// then graceful fallbacks, then [`NullBackend`].
///
/// Selection order (first live candidate wins):
///
/// 1. macOS + `auhal-output` + HAL default output device present → the native
///    [`AuhalBackend`] (pull primary, `docs/08-audio-design.md` §3).
/// 2. Linux + `pipewire-output` + daemon socket present → the native
///    [`PipewireBackend`] (PipeWire default, same doc).
/// 3. Windows + `wasapi` → [`WasapiBackend`](crate::WasapiBackend) in shared
///    mode when a render endpoint enumerates (compositor-friendly primary).
/// 4. Any OS + `cpal-output` + enumerated output device → the interim audible
///    [`CpalBackend`] (same graceful-skip probe as the `cpal_probe` test).
/// 5. Otherwise the headless [`NullBackend`] — CI/headless never fails.
///
/// Every probe is synchronous and bounded (socket/HAL/device enumeration —
/// no waits), so selection never hangs. A selected native backend whose
/// device vanishes later still fails honestly at `init`; the pump treats
/// that as silence, never as a video stall.
///
/// This is the selection point the FFI playback layer calls instead of naming
/// a backend directly, so the Track C integrator wires one function, not a
/// backend matrix. (Backend *selection* lives here; FFI *wiring* is a
/// follow-up for the integrator — see the track report.)
pub fn open_default_backend() -> Box<dyn AudioBackend> {
    // 1. macOS native first. The stub probe is always false off-Mac (or
    // without the feature), so this arm is free everywhere else.
    #[cfg(feature = "auhal-output")]
    {
        if auhal::probe_has_output() {
            return auhal_backend();
        }
    }
    // 2. Linux native next. Same free-fallthrough shape: no socket (or no
    // feature) means the next arm runs.
    #[cfg(feature = "pipewire-output")]
    {
        if pipewire::probe_has_server() {
            return pipewire_backend();
        }
    }
    // 3. Windows native. The endpoint enumeration is a balanced COM
    // pair with no waits (see `win32::list_render_endpoints`); empty on
    // headless machines and on non-Windows builds with the feature on.
    #[cfg(feature = "wasapi")]
    {
        if !wasapi_backend().list_devs().is_empty() {
            return wasapi_backend();
        }
        // Fail-closed diagnostic (W-1): the feature is built but no render
        // endpoint enumerates (headless VM, no default device, or a
        // non-Windows host where the `windows` calls compile out), so
        // selection keeps falling through to the interim/headless arms
        // below. Never silent, never a panic — audio must not break video.
        tracing::debug!("WASAPI backend unavailable (no render endpoints); falling back");
    }
    // 4. Interim audible backend when a device enumerates.
    #[cfg(feature = "cpal-output")]
    {
        if probe_output_devices().is_empty() {
            Box::new(NullBackend::new())
        } else {
            Box::new(CpalBackend::new())
        }
    }
    // 5. Headless fallback: default builds never need system audio headers.
    #[cfg(not(feature = "cpal-output"))]
    {
        Box::new(NullBackend::new())
    }
}

// ── NullBackend ──────────────────────────────────────────────────────────────

/// A headless no-op backend (mpv `ao_null` analog): accepts any format, queues
/// samples, and simulates device consumption so the A/V delay math is testable
/// without any hardware.
///
/// Consumption is advanced explicitly via [`NullBackend::advance`] — the caller
/// (or a test) plays the role of wall-clock time. While playing, `advance`
/// drains queued samples and shrinks the reported delay; while paused it is a
/// no-op.
pub struct NullBackend {
    format: AudioFormat,
    queued_samples: u64,
    playing: bool,
    paused: bool,
    /// Buffered bytes (for a real backend this would be the device ring).
    bytes: Vec<u8>,
    /// Maximum queued samples before `write` fails with a full-buffer error;
    /// `u64::MAX` = unbounded (never full).
    capacity: u64,
}

impl NullBackend {
    /// Create a null backend with an unbounded buffer.
    pub fn new() -> Self {
        Self {
            format: AudioFormat {
                sample_rate: 48000,
                channels: 2,
                format: SampleFormat::S16,
            },
            queued_samples: 0,
            playing: false,
            paused: false,
            bytes: Vec::new(),
            capacity: u64::MAX,
        }
    }

    /// Create a null backend with a bounded buffer of `capacity` samples (per
    /// channel) so write-backpressure can be exercised.
    pub fn with_capacity(capacity: u64) -> Self {
        let mut b = Self::new();
        b.capacity = capacity;
        b
    }

    /// Simulate `seconds` of wall-clock playback: while playing and not paused,
    /// consume up to `seconds × sample_rate` queued samples and drop their
    /// bytes. Returns the seconds actually consumed.
    pub fn advance(&mut self, seconds: f64) -> f64 {
        if !self.playing || self.paused || self.format.sample_rate == 0 {
            return 0.0;
        }
        let to_consume = (seconds * self.format.sample_rate as f64).floor() as u64;
        let consumed = to_consume.min(self.queued_samples);
        let bytes_per_sample = self.format.bytes_per_frame() as u64;
        let byte_drop = consumed * bytes_per_sample;
        let drop = (byte_drop as usize).min(self.bytes.len());
        self.bytes.drain(..drop);
        self.queued_samples -= consumed;
        consumed as f64 / self.format.sample_rate as f64
    }
}

impl Default for NullBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioBackend for NullBackend {
    fn name(&self) -> &'static str {
        "null"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // The null backend adopts anything — the negotiation fallback chain
        // real backends use is exactly what `init` returns.
        self.format = requested;
        self.queued_samples = 0;
        self.bytes.clear();
        self.playing = false;
        self.paused = false;
        Ok(requested)
    }

    fn uninit(&mut self) {
        self.bytes.clear();
        self.queued_samples = 0;
        self.playing = false;
    }

    fn reset(&mut self) {
        self.bytes.clear();
        self.queued_samples = 0;
        self.playing = false;
        self.paused = false;
    }

    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
        self.paused = paused;
        Ok(())
    }

    fn start(&mut self) {
        self.playing = true;
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        let samples = frame.nb_samples as u64;
        if self.capacity != u64::MAX && self.queued_samples + samples > self.capacity {
            return Err(AudioError::Write(format!(
                "buffer full (queued {} + {} > capacity {})",
                self.queued_samples, samples, self.capacity
            )));
        }
        self.bytes.extend_from_slice(&frame.data);
        self.queued_samples += samples;
        Ok(())
    }

    fn get_state(&self) -> AudioBackendState {
        AudioBackendState {
            playing: self.playing,
            delay_seconds: if self.format.sample_rate == 0 {
                0.0
            } else {
                self.queued_samples as f64 / self.format.sample_rate as f64
            },
            free_samples: self.capacity.saturating_sub(self.queued_samples),
            queued_samples: self.queued_samples,
        }
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        vec![AudioDeviceInfo {
            id: "null".to_owned(),
            name: "Null output (headless)".to_owned(),
            is_default: true,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s16_frame(pts_us: i64, sample_rate: u32, channels: u32, nb_samples: u32) -> AudioFrame {
        let bps = 2u32; // S16
        let data = vec![0u8; (nb_samples * channels * bps) as usize];
        AudioFrame {
            pts_us,
            sample_rate,
            channels,
            sample_fmt: 1, // AV_SAMPLE_FMT_S16
            nb_samples,
            data,
            frame_number: 0,
        }
    }

    #[test]
    fn format_negotiation_math_is_consistent() {
        let fmt = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::S16,
        };
        assert_eq!(fmt.bytes_per_frame(), 4);
        assert_eq!(fmt.bytes_for_samples(1024), 4096);
        assert_eq!(fmt.duration_seconds(48_000), 1.0);
        assert_eq!(fmt.duration_seconds(1024), 1024.0 / 48_000.0);
        assert_eq!(SampleFormat::from_av(1), Some(SampleFormat::S16));
        assert_eq!(SampleFormat::from_av(8), Some(SampleFormat::FloatPlanar));
        assert!(SampleFormat::from_av(8).unwrap().is_planar());
        assert!(!SampleFormat::S16.is_planar());
        assert_eq!(SampleFormat::S16.bytes_per_sample(), 2);
        assert_eq!(SampleFormat::DoublePlanar.bytes_per_sample(), 8);
        assert_eq!(SampleFormat::from_av(99), None);
    }

    #[test]
    fn null_backend_adopts_format_and_tracks_delay() {
        let mut b = NullBackend::new();
        let requested = AudioFormat {
            sample_rate: 44_100,
            channels: 2,
            format: SampleFormat::S16,
        };
        assert_eq!(b.init(requested).unwrap(), requested);
        assert_eq!(b.get_state().delay_seconds, 0.0);

        b.write(&s16_frame(0, 44_100, 2, 44_100)).unwrap();
        assert_eq!(b.get_state().delay_seconds, 1.0);
        assert_eq!(b.get_state().queued_samples, 44_100);

        b.write(&s16_frame(1_000_000, 44_100, 2, 22_050)).unwrap();
        assert!((b.get_state().delay_seconds - 1.5).abs() < 1e-9);
    }

    #[test]
    fn null_backend_drains_only_while_playing_and_unpaused() {
        let mut b = NullBackend::new();
        b.init(AudioFormat {
            sample_rate: 10_000,
            channels: 1,
            format: SampleFormat::S16,
        })
        .unwrap();
        b.write(&s16_frame(0, 10_000, 1, 10_000)).unwrap();

        // Not started: advance is a no-op.
        assert_eq!(b.advance(0.5), 0.0);
        assert_eq!(b.get_state().delay_seconds, 1.0);

        b.start();
        assert!((b.advance(0.5) - 0.5).abs() < 1e-6);
        assert!((b.get_state().delay_seconds - 0.5).abs() < 1e-6);

        // Pause halts consumption even while playing.
        b.set_pause(true).unwrap();
        assert_eq!(b.advance(0.25), 0.0);
        assert!((b.get_state().delay_seconds - 0.5).abs() < 1e-6);

        b.set_pause(false).unwrap();
        assert!((b.advance(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(b.get_state().delay_seconds, 0.0);
    }

    #[test]
    fn null_backend_reset_clears_buffers() {
        let mut b = NullBackend::new();
        b.init(AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Float,
        })
        .unwrap();
        b.write(&s16_frame(0, 48_000, 2, 1024)).unwrap();
        b.start();
        b.reset();
        let st = b.get_state();
        assert_eq!(st.delay_seconds, 0.0);
        assert_eq!(st.queued_samples, 0);
        assert!(!st.playing);
    }

    #[test]
    fn null_backend_enforces_capacity() {
        let mut b = NullBackend::with_capacity(2048);
        b.init(AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::S16,
        })
        .unwrap();
        b.write(&s16_frame(0, 48_000, 2, 2048)).unwrap();
        assert_eq!(b.get_state().free_samples, 0);
        assert!(
            matches!(
                b.write(&s16_frame(1024, 48_000, 2, 1024)),
                Err(AudioError::Write(_))
            ),
            "write past capacity must fail"
        );
    }

    #[test]
    fn null_backend_lists_one_default_device() {
        let b = NullBackend::new();
        let devs = b.list_devs();
        assert_eq!(devs.len(), 1);
        assert!(devs[0].is_default);
        assert_eq!(devs[0].id, "null");
    }

    #[test]
    fn default_backend_selects_without_failing() {
        // Headless-safe: asserts the selection contract, never audible proof.
        let mut b = open_default_backend();
        #[cfg(not(feature = "cpal-output"))]
        {
            assert_eq!(b.name(), "null");
        }
        #[cfg(feature = "cpal-output")]
        {
            // With devices enumerated we prefer the audible path, otherwise
            // the headless fallback — either way init on a null backend works
            // and a cpal init failure must be honest, never a panic.
            assert!(matches!(b.name(), "null" | "cpal"));
            if b.name() == "null" {
                let fmt = AudioFormat {
                    sample_rate: 48_000,
                    channels: 2,
                    format: SampleFormat::S16,
                };
                assert_eq!(b.init(fmt).unwrap(), fmt);
            }
        }
    }
}
