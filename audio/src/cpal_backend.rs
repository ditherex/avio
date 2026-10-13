//! Interim audible audio backend: default output device via `cpal`, with
//! device-rate resampling via `rubato`.
//!
//! Compiled only with the `cpal-output` cargo feature (default OFF), so
//! default builds never need system audio headers (ALSA on Linux).
//!
//! # Design (mirrors `docs/08-audio-design.md` + the 2026-10 interim note)
//!
//! * **Push model.** [`CpalBackend::write`] converts each decoded frame to the
//!   device format and appends it to an internal queue; the cpal stream's data
//!   callback drains that queue (emitting silence on underrun). `write` never
//!   starts playback, exactly like mpv `ao_driver::write`.
//! * **Negotiation** ([`negotiate`]) follows the mpv `init` fallback chain:
//!   exact channels+rate first, then sample-rate fallback (device default
//!   rate), then channel fallback (whole default config). The adopted
//!   [`AudioFormat`] is echoed back so the caller can convert up front; frames
//!   arriving in any other format/rate are still converted on the fly.
//! * **Resampling** is owned by the backend ([`OutputPipeline`]): when the
//!   source rate differs from the device rate, frames are converted to f32,
//!   mixed to the device channel count, and resampled with rubato's FFT
//!   resampler. The sender keeps writing native-rate audio.
//! * **Delay** for A/V sync = queued device frames + the stream's current
//!   output buffer size (`StreamTrait::buffer_size`, the backend's estimate of
//!   one callback quantum), divided by the device rate. cpal exposes no
//!   output-latency query, so this is an estimate, not a measurement.
//! * **Pause/start/reset** mirror [`NullBackend`](crate::NullBackend): `start`
//!   sets the playing flag (and plays the stream unless paused), `set_pause`
//!   only flips hardware pause, `reset` stops the hardware and clears every
//!   buffer back to the post-`init` state.
//!
//! # Limitations (interim — native PipeWire/WASAPI/AUHAL backends follow)
//!
//! * Only `F32`/`I16` stream sample types are opened; devices without either
//!   fail `init` honestly instead of degrading silently.
//! * Channel mixing is naive (mono broadcasts, stereo downmix averages, extras
//!   are copied-then-silenced or dropped) — no proper loudspeaker downmix.
//! * A mid-stream source-rate change drops the sub-chunk resampler leftover
//!   (≤ 1 chunk, ~21 ms @ 48 kHz) rather than flushing it.
//! * The resampler's internal filter delay is not counted in `delay_seconds`
//!   (only produced-but-unplayed frames are); the undercount is ~10 ms.
//! * Device ids are cpal `DeviceId` strings (name fallback); exactly one listed
//!   device is always flagged default (first-listed anchor when the host
//!   default is not enumerable).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat as CpalFormat, StreamConfig};
use rubato::audioadapter_buffers::owned::SequentialOwned;
use rubato::{Fft, FixedSync, Resampler};

use engine_decode::AudioFrame;

use crate::{AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat};

// ── Sample conversion: any decoded format → planar f32 ──────────────────────

/// Decode one frame's samples to planar `f32` in the frame's own channel
/// layout (`Vec` per channel). Integer formats are normalized to `[-1, 1]`.
///
/// The data layout follows [`AudioFrame`]: packed formats are interleaved,
/// planar formats are plane-by-plane concatenated. When `data` is shorter than
/// the header claims, the tail is silence-padded; overlong data is truncated.
/// Both are decode-side bugs, never panics here.
fn frame_to_planar_f32(frame: &AudioFrame) -> Result<Vec<Vec<f32>>, AudioError> {
    let channels = frame.channels as usize;
    let frames = frame.nb_samples as usize;
    if channels == 0 {
        return Err(AudioError::Write("frame has 0 channels".to_owned()));
    }
    let fmt = crate::SampleFormat::from_av(frame.sample_fmt).ok_or_else(|| {
        AudioError::UnsupportedFormat(format!("unknown AVSampleFormat {}", frame.sample_fmt))
    })?;
    let bps = fmt.bytes_per_sample() as usize;
    let planar_in = fmt.is_planar();

    // Total samples available per channel (floor); missing tail → silence.
    let total_avail = frame.data.len() / bps;
    let avail_per_ch = total_avail / channels;

    let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(frames); channels];
    for ch in 0..channels {
        let plane = &mut out[ch];
        for f in 0..frames {
            let v = if f < avail_per_ch {
                let byte_idx = if planar_in {
                    (ch * avail_per_ch + f) * bps
                } else {
                    (f * channels + ch) * bps
                };
                decode_sample(&frame.data, byte_idx, fmt)
            } else {
                0.0
            };
            plane.push(v);
        }
    }
    Ok(out)
}

/// Decode one native-endian sample at `byte_idx` (bounds-checked by callers
/// via the `avail_per_ch` floor above) to `f32`.
fn decode_sample(data: &[u8], byte_idx: usize, fmt: crate::SampleFormat) -> f32 {
    use crate::SampleFormat::*;
    // The index math in `frame_to_planar_f32` guarantees `byte_idx + bps <=
    // data.len()`; slice defensively anyway so hostile frames can't panic.
    let b = data.get(byte_idx..byte_idx + fmt.bytes_per_sample() as usize);
    let b = match b {
        Some(b) => b,
        None => return 0.0,
    };
    match fmt {
        U8 | U8Planar => (b[0] as f32 - 128.0) / 128.0,
        S16 | S16Planar => (i16::from_ne_bytes([b[0], b[1]]) as f32) / 32768.0,
        S32 | S32Planar => (i32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32) / 2147483648.0,
        Float | FloatPlanar => f32::from_ne_bytes([b[0], b[1], b[2], b[3]]),
        Double | DoublePlanar => {
            f64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32
        }
    }
}

// ── Channel mixing (naive interim) ───────────────────────────────────────────

/// Mix planar f32 from its current channel count to `out_channels`.
///
/// * equal → identity; * mono → broadcast to every output; * → mono →
/// average; * otherwise copy the first `min(in, out)` channels and silence-pad
/// (or drop) the rest. A proper loudspeaker downmix is native-backend work.
fn mix_channels(frames: Vec<Vec<f32>>, out_channels: usize) -> Vec<Vec<f32>> {
    let in_channels = frames.len();
    if in_channels == out_channels || in_channels == 0 || out_channels == 0 {
        return frames;
    }
    let n = frames.first().map(Vec::len).unwrap_or(0);
    if in_channels == 1 {
        return vec![frames[0].clone(); out_channels];
    }
    if out_channels == 1 {
        let mut mono = vec![0.0f32; n];
        for ch in &frames {
            for (i, s) in ch.iter().enumerate().take(n) {
                mono[i] += *s;
            }
        }
        let inv = 1.0 / in_channels as f32;
        for s in &mut mono {
            *s *= inv;
        }
        return vec![mono];
    }
    let mut out = Vec::with_capacity(out_channels);
    for o in 0..out_channels {
        if o < in_channels {
            out.push(frames[o].clone());
        } else {
            out.push(vec![0.0f32; n]);
        }
    }
    out
}

// ── Negotiation (pure: no device needed, fully unit-testable) ────────────────

/// Result of [`negotiate`]: the concrete cpal stream config to open plus the
/// [`AudioFormat`] echoed back to the caller (mpv `init` fallback semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Negotiated {
    /// Stream config to pass to `build_output_stream` (always
    /// `BufferSize::Default` — the backend picks its quantum).
    pub config: StreamConfig,
    /// Sample type to build the stream with (`F32` preferred, `I16` fallback).
    pub sample_format: CpalFormat,
    /// Format the caller should send (device rate × device channels × Float).
    /// Frames in any other format are still converted on the fly in `write`.
    pub adopted: AudioFormat,
}

/// Negotiate the stream config for `requested` against the device's supported
/// ranges, falling back mpv-style and reporting what was adopted:
///
/// 1. **Exact**: requested channels + rate (format `F32` preferred, `I16`
///    accepted within the same tier only if no `F32` range covers it).
/// 2. **Rate fallback**: requested channels at the device default rate
///    (clamped into the supported range for those channels).
/// 3. **Channel fallback**: the default config's channels + rate wholesale.
///
/// Returns [`AudioError`] when the request is degenerate (0 channels/rate) or
/// the device offers no `F32`/`I16` output at all.
pub(crate) fn negotiate(
    requested: AudioFormat,
    ranges: &[cpal::SupportedStreamConfigRange],
    default_cfg: &cpal::SupportedStreamConfig,
) -> Result<Negotiated, AudioError> {
    if requested.channels == 0 {
        return Err(AudioError::UnsupportedFormat(
            "0-channel audio requested".to_owned(),
        ));
    }
    if requested.sample_rate == 0 {
        return Err(AudioError::UnsupportedFormat(
            "0 Hz audio requested".to_owned(),
        ));
    }
    let want_ch: u16 = requested.channels.try_into().map_err(|_| {
        AudioError::UnsupportedFormat(format!("{} channels exceeds u16", requested.channels))
    })?;

    // Preferred stream sample type first; devices without either are unusable.
    let mut order = Vec::with_capacity(2);
    if ranges.iter().any(|r| r.sample_format() == CpalFormat::F32) {
        order.push(CpalFormat::F32);
    }
    if ranges.iter().any(|r| r.sample_format() == CpalFormat::I16) {
        order.push(CpalFormat::I16);
    }
    if order.is_empty() {
        return Err(AudioError::Init(
            "device offers no F32/I16 output config".to_owned(),
        ));
    }

    // Tier 1 — exact channels + rate.
    for fmt in &order {
        if ranges.iter().any(|r| {
            r.sample_format() == *fmt
                && r.channels() == want_ch
                && r.min_sample_rate() <= requested.sample_rate
                && requested.sample_rate <= r.max_sample_rate()
        }) {
            return Ok(adopt(*fmt, want_ch, requested.sample_rate));
        }
    }
    // Tier 2 — rate fallback: requested channels at the device default rate,
    // clamped into the supported range for (format, channels).
    for fmt in &order {
        if let Some(r) = ranges
            .iter()
            .find(|r| r.sample_format() == *fmt && r.channels() == want_ch)
        {
            let rate = default_cfg
                .sample_rate()
                .clamp(r.min_sample_rate(), r.max_sample_rate());
            return Ok(adopt(*fmt, want_ch, rate));
        }
    }
    // Tier 3 — channel fallback: the default config wholesale (format swapped
    // to the preferred type when the default itself is exotic).
    let fmt = if order.contains(&default_cfg.sample_format()) {
        default_cfg.sample_format()
    } else {
        order[0]
    };
    let rate = match ranges
        .iter()
        .find(|r| r.sample_format() == fmt && r.channels() == default_cfg.channels())
    {
        Some(r)
            if r.min_sample_rate() <= default_cfg.sample_rate()
                && default_cfg.sample_rate() <= r.max_sample_rate() =>
        {
            default_cfg.sample_rate()
        }
        Some(r) => default_cfg
            .sample_rate()
            .clamp(r.min_sample_rate(), r.max_sample_rate()),
        None => {
            return Err(AudioError::Init(
                "default device config is not in the supported ranges".to_owned(),
            ));
        }
    };
    Ok(adopt(fmt, default_cfg.channels(), rate))
}

/// Build a [`Negotiated`] for an exact (format, channels, rate) triple.
fn adopt(fmt: CpalFormat, channels: u16, rate: u32) -> Negotiated {
    Negotiated {
        config: StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size: BufferSize::Default,
        },
        sample_format: fmt,
        adopted: AudioFormat {
            sample_rate: rate,
            channels: channels as u32,
            format: crate::SampleFormat::Float,
        },
    }
}

// ── OutputPipeline: device-independent queue + resampling ────────────────────

/// Fixed input chunk (frames) for the rubato FFT resampler. ~21 ms @ 48 kHz:
/// small enough for A/V-grade latency, large enough for FFT efficiency.
const RESAMPLE_CHUNK_FRAMES: usize = 1024;

/// Source-rate → device-rate converter: an FFT resampler fed from a
/// per-channel FIFO (device-channel layout, f32). Created lazily on the first
/// rate-mismatched frame; rebuilt when the source rate changes (dropping the
/// sub-chunk leftover — see module docs).
struct RateConverter {
    src_rate: u32,
    resampler: Fft<f32>,
    input_chunk: usize,
    output_max: usize,
    pending: Vec<Vec<f32>>,
}

impl RateConverter {
    fn new(src_rate: u32, device_rate: u32, channels: usize) -> Result<Self, AudioError> {
        let resampler = Fft::<f32>::new(
            src_rate as usize,
            device_rate as usize,
            RESAMPLE_CHUNK_FRAMES,
            channels,
            FixedSync::Input,
        )
        .map_err(|e| AudioError::Write(format!("resampler init failed: {e}")))?;
        let input_chunk = resampler.input_frames_next();
        let output_max = resampler.output_frames_max();
        Ok(Self {
            src_rate,
            resampler,
            input_chunk,
            output_max,
            pending: vec![Vec::new(); channels],
        })
    }

    /// Push mixed (device-channel layout) frames; drain whole chunks through
    /// the resampler, appending interleaved device-rate frames to `queue`.
    /// Returns the device frames produced.
    fn push(
        &mut self,
        mixed: &[Vec<f32>],
        channels: usize,
        queue: &mut VecDeque<f32>,
    ) -> Result<u64, AudioError> {
        for (ch, samples) in mixed.iter().enumerate().take(channels) {
            self.pending[ch].extend_from_slice(samples);
        }
        let mut produced = 0u64;
        while self.pending[0].len() >= self.input_chunk {
            // Flatten one exact input chunk, channel-major (SequentialOwned).
            let mut planar = Vec::with_capacity(channels * self.input_chunk);
            for ch in 0..channels {
                planar.extend_from_slice(&self.pending[ch][..self.input_chunk]);
            }
            for ch in 0..channels {
                self.pending[ch].drain(..self.input_chunk);
            }
            let input = SequentialOwned::<f32>::new_from(planar, channels, self.input_chunk)
                .map_err(|e| AudioError::Write(format!("resampler input staging failed: {e}")))?;
            let mut output = SequentialOwned::<f32>::new(0.0, channels, self.output_max);
            let (_used, out_frames) = self
                .resampler
                .process_into_buffer(&input, &mut output, None)
                .map_err(|e| AudioError::Write(format!("resample failed: {e}")))?;
            let buf = output.take_data();
            for f in 0..out_frames {
                for ch in 0..channels {
                    queue.push_back(buf[ch * self.output_max + f]);
                }
            }
            produced += out_frames as u64;
        }
        Ok(produced)
    }
}

/// The device-independent half of the backend: format conversion, channel
/// mixing, rate conversion, the interleaved device-rate queue, and
/// produced/consumed accounting for delay math.
///
/// Public (not just `pub(crate)`) so the A/V-sync proof harness
/// (`tests/cpal_sync.rs`) and the Windows-box validation can drive the exact
/// queue + delay math the live backend uses, headlessly. Has no cpal stream
/// types — every path is unit-testable without audio hardware.
pub struct OutputPipeline {
    device_rate: u32,
    device_channels: usize,
    converter: Option<RateConverter>,
    queue: VecDeque<f32>,
    produced_frames: u64,
    consumed_frames: u64,
    silent_frames: u64,
}

impl OutputPipeline {
    /// Create a pipeline for a device running at `device_rate` Hz with
    /// `device_channels` channels.
    pub fn new(device_rate: u32, device_channels: usize) -> Self {
        Self {
            device_rate,
            device_channels,
            converter: None,
            queue: VecDeque::new(),
            produced_frames: 0,
            consumed_frames: 0,
            silent_frames: 0,
        }
    }

    /// Convert one decoded frame and append device-rate interleaved f32.
    pub fn push_frame(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        if frame.sample_rate == 0 {
            return Err(AudioError::Write("frame has 0 Hz sample rate".to_owned()));
        }
        let planar = frame_to_planar_f32(frame)?;
        let mixed = mix_channels(planar, self.device_channels);
        if mixed.is_empty() {
            return Err(AudioError::Write("frame has 0 channels".to_owned()));
        }
        if frame.sample_rate == self.device_rate {
            // Fast path: no resampling. A stale converter (from an earlier
            // rate) keeps its allocation but its leftover is dropped — a rate
            // switch is a format change, not a continuation.
            if let Some(c) = self.converter.as_mut() {
                for p in &mut c.pending {
                    p.clear();
                }
            }
            let n = mixed[0].len() as u64;
            for f in 0..mixed[0].len() {
                for ch in 0..self.device_channels {
                    self.queue.push_back(mixed[ch][f]);
                }
            }
            self.produced_frames += n;
        } else {
            let rebuild = self
                .converter
                .as_ref()
                .map(|c| c.src_rate != frame.sample_rate)
                .unwrap_or(true);
            if rebuild {
                self.converter = Some(RateConverter::new(
                    frame.sample_rate,
                    self.device_rate,
                    self.device_channels,
                )?);
            }
            let conv = self.converter.as_mut().expect("just built");
            let produced = conv.push(&mixed, self.device_channels, &mut self.queue)?;
            self.produced_frames += produced;
        }
        Ok(())
    }

    /// Fill a cpal output buffer from the queue (generic over the stream
    /// sample type); underruns emit equilibrium silence and are counted.
    /// Every delivered frame — sounded or silent — advances `consumed_frames`,
    /// because played time (even silence) is what the A/V clock must track.
    pub fn fill<T>(&mut self, out: &mut [T])
    where
        T: cpal::Sample + cpal::FromSample<f32>,
    {
        let mut i = 0;
        while i < out.len() {
            match self.queue.pop_front() {
                Some(v) => out[i] = cpal::Sample::from_sample(v),
                None => break,
            }
            i += 1;
        }
        for s in &mut out[i..] {
            *s = T::EQUILIBRIUM;
        }
        let frames = (out.len() / self.device_channels.max(1)) as u64;
        self.consumed_frames += frames;
        self.silent_frames += ((out.len() - i) / self.device_channels.max(1)) as u64;
    }

    /// Device-rate frames currently queued (produced but unconsumed).
    pub fn queued_frames(&self) -> u64 {
        (self.queue.len() / self.device_channels.max(1)) as u64
    }

    /// Total device-rate frames produced since `new`/`clear` (sync accounting).
    pub fn produced_frames(&self) -> u64 {
        self.produced_frames
    }

    /// Total device-rate frames delivered to the device since `new`/`clear`
    /// (sounded + silent — played time is what the A/V clock tracks).
    pub fn consumed_frames(&self) -> u64 {
        self.consumed_frames
    }

    /// Frames delivered as equilibrium silence (underrun accounting).
    pub fn silent_frames(&self) -> u64 {
        self.silent_frames
    }

    /// Source-rate frames waiting in the resampler FIFO, estimated in device
    /// frames (for `queued_samples` reporting).
    pub fn pending_device_frames(&self) -> u64 {
        let pending_src = self
            .converter
            .as_ref()
            .map(|c| c.pending.first().map(Vec::len).unwrap_or(0))
            .unwrap_or(0);
        if pending_src == 0 {
            return 0;
        }
        let src_rate = self.converter.as_ref().map(|c| c.src_rate).unwrap_or(0);
        if src_rate == 0 {
            return 0;
        }
        (pending_src as u64 * self.device_rate as u64) / src_rate as u64
    }

    /// Seconds of audio the device has not played yet: produced-but-unplayed
    /// queue frames plus the stream's current output quantum
    /// (`device_side_frames`, from `StreamTrait::buffer_size`), over the
    /// device rate. The resampler's internal filter delay is NOT counted
    /// (see module docs).
    pub fn delay_seconds(&self, device_side_frames: u64) -> f64 {
        if self.device_rate == 0 {
            0.0
        } else {
            (self.queued_frames() + device_side_frames) as f64 / self.device_rate as f64
        }
    }

    /// Back to the post-`init` state: drop queued audio and counters, reset
    /// (not free) the resampler so no stale overlap leaks across a seek.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.produced_frames = 0;
        self.consumed_frames = 0;
        self.silent_frames = 0;
        if let Some(c) = self.converter.as_mut() {
            for p in &mut c.pending {
                p.clear();
            }
            c.resampler.reset();
        }
    }
}

// ── Device probing (no stream needed) ────────────────────────────────────────

/// Enumerate cpal output devices without opening anything. Never fails: any
/// host/device error yields an empty list (headless machines simply have no
/// devices). Exactly one device is flagged default when the list is non-empty:
/// the one matching the host default, or — when the host default is not part
/// of the enumeration (observed: ALSA reports `default` while enumerating only
/// the `null` plugin on card-less machines) — the first listed device.
pub fn probe_output_devices() -> Vec<AudioDeviceInfo> {
    let host = cpal::default_host();
    let devices: Vec<cpal::Device> = match host.output_devices() {
        Ok(d) => d.collect(),
        Err(_) => return Vec::new(),
    };
    let default_id: Option<String> = host
        .default_output_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let mut out = Vec::with_capacity(devices.len());
    for d in devices.iter() {
        let name = d.to_string();
        let id = d
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| name.clone());
        let is_default = match &default_id {
            Some(want) => id == *want || name == *want,
            None => false,
        };
        out.push(AudioDeviceInfo {
            id,
            name,
            is_default,
        });
    }
    if !out.is_empty() && !out.iter().any(|d| d.is_default) {
        out[0].is_default = true;
    }
    out
}

// ── CpalBackend ──────────────────────────────────────────────────────────────

/// Interim audible backend: the default cpal output device, driven push-style.
///
/// `init` negotiates the stream config ([`negotiate`]) and opens a *stopped*
/// stream; `start` plays it, `write` feeds it, `get_state` reports the delay
/// the A/V clock needs. See the module docs for the model and limitations.
pub struct CpalBackend {
    shared: Option<Arc<Mutex<OutputPipeline>>>,
    stream: Option<cpal::Stream>,
    adopted: AudioFormat,
    playing: bool,
    paused: bool,
}

impl CpalBackend {
    /// Create an uninitialized backend (`init` opens the device).
    pub fn new() -> Self {
        Self {
            shared: None,
            stream: None,
            adopted: AudioFormat {
                sample_rate: 48000,
                channels: 2,
                format: crate::SampleFormat::S16,
            },
            playing: false,
            paused: false,
        }
    }

    /// Lock the pipeline, mapping a poisoned mutex to a write error (a
    /// panicked callback must not take the backend down with it).
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, OutputPipeline>, AudioError> {
        self.shared
            .as_ref()
            .ok_or_else(|| AudioError::Write("backend not initialized".to_owned()))?
            .lock()
            .map_err(|_| AudioError::Write("audio pipeline lock poisoned".to_owned()))
    }
}

impl Default for CpalBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioBackend for CpalBackend {
    fn name(&self) -> &'static str {
        "cpal"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // Tear down any previous stream first: re-init is a reset, mirroring
        // NullBackend (which clears everything on init).
        self.stream = None;
        self.playing = false;
        self.paused = false;

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| AudioError::Init("no default cpal output device".to_owned()))?;
        let default_cfg = device
            .default_output_config()
            .map_err(|e| AudioError::Init(format!("default output config failed: {e}")))?;
        let ranges: Vec<cpal::SupportedStreamConfigRange> = device
            .supported_output_configs()
            .map_err(|e| AudioError::Init(format!("supported output configs failed: {e}")))?
            .collect();
        let n = negotiate(requested, &ranges, &default_cfg)?;

        let shared = Arc::new(Mutex::new(OutputPipeline::new(
            n.config.sample_rate,
            n.config.channels as usize,
        )));
        let cb_shared = Arc::clone(&shared);
        let err_fn = |err| tracing::warn!(target: "engine_audio", "cpal stream error: {err}");
        let stream = match n.sample_format {
            CpalFormat::F32 => device.build_output_stream(
                n.config,
                move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                    fill_callback(data, &cb_shared)
                },
                err_fn,
                None,
            ),
            CpalFormat::I16 => device.build_output_stream(
                n.config,
                move |data: &mut [i16], _info: &cpal::OutputCallbackInfo| {
                    fill_callback(data, &cb_shared)
                },
                err_fn,
                None,
            ),
            f => {
                return Err(AudioError::Init(format!(
                    "negotiated unsupported cpal sample format {f:?}"
                )));
            }
        }
        .map_err(|e| AudioError::Init(format!("build_output_stream failed: {e}")))?;

        // Streams are born stopped; playback starts at `start`, never at
        // `write` (mpv ao_driver contract).
        self.shared = Some(shared);
        self.stream = Some(stream);
        self.adopted = n.adopted;
        Ok(n.adopted)
    }

    fn uninit(&mut self) {
        if let Some(s) = self.stream.take() {
            // Best effort: the device may already be gone.
            if let Err(e) = s.pause() {
                tracing::warn!(target: "engine_audio", "cpal pause on uninit failed: {e}");
            }
        }
        if let Ok(mut p) = self.lock() {
            p.clear();
        }
        self.playing = false;
    }

    fn reset(&mut self) {
        if let Some(s) = self.stream.as_ref() {
            if let Err(e) = s.pause() {
                tracing::warn!(target: "engine_audio", "cpal pause on reset failed: {e}");
            }
        }
        if let Ok(mut p) = self.lock() {
            p.clear();
        }
        self.playing = false;
        self.paused = false;
    }

    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
        self.paused = paused;
        if let Some(s) = self.stream.as_ref() {
            if paused {
                s.pause()
                    .map_err(|e| AudioError::Control(format!("cpal pause failed: {e}")))?;
            } else if self.playing {
                // Unpausing a never-started stream would start callbacks
                // early; only resume when `start` was called.
                s.play()
                    .map_err(|e| AudioError::Control(format!("cpal resume failed: {e}")))?;
            }
        }
        Ok(())
    }

    fn start(&mut self) {
        self.playing = true;
        if !self.paused {
            if let Some(s) = self.stream.as_ref() {
                if let Err(e) = s.play() {
                    tracing::warn!(target: "engine_audio", "cpal play on start failed: {e}");
                }
            }
        }
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        self.lock()?.push_frame(frame)
    }

    fn get_state(&self) -> AudioBackendState {
        let (queued, delay) = match self.lock() {
            Ok(p) => {
                let device_side = self
                    .stream
                    .as_ref()
                    .and_then(|s| s.buffer_size().ok())
                    .unwrap_or(0) as u64;
                let queued = p.queued_frames() + p.pending_device_frames();
                (queued, p.delay_seconds(device_side))
            }
            Err(_) => (0, 0.0),
        };
        AudioBackendState {
            playing: self.playing,
            delay_seconds: delay,
            free_samples: u64::MAX,
            queued_samples: queued,
        }
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        probe_output_devices()
    }
}

impl Drop for CpalBackend {
    fn drop(&mut self) {
        // Stop callbacks firing into a dead backend; best effort.
        if let Some(s) = self.stream.take() {
            let _ = s.pause();
        }
    }
}

/// Drain the shared pipeline into one cpal output buffer. On lock contention
/// (a `write` holding the mutex) emit silence rather than block the realtime
/// callback.
fn fill_callback<T>(data: &mut [T], shared: &Arc<Mutex<OutputPipeline>>)
where
    T: cpal::Sample + cpal::FromSample<f32>,
{
    match shared.try_lock() {
        Ok(mut p) => p.fill(data),
        Err(_) => {
            for s in data.iter_mut() {
                *s = T::EQUILIBRIUM;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioFormat, SampleFormat};

    fn range(ch: u16, min: u32, max: u32, fmt: CpalFormat) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(ch, min, max, cpal::SupportedBufferSize::Unknown, fmt)
    }

    fn defcfg(ch: u16, rate: u32, fmt: CpalFormat) -> cpal::SupportedStreamConfig {
        cpal::SupportedStreamConfig::new(ch, rate, cpal::SupportedBufferSize::Unknown, fmt)
    }

    fn req(rate: u32, ch: u32, fmt: SampleFormat) -> AudioFormat {
        AudioFormat {
            sample_rate: rate,
            channels: ch,
            format: fmt,
        }
    }

    // ── negotiation ──────────────────────────────────────────────────

    #[test]
    fn negotiate_exact_match_echoes_request_as_float() {
        let ranges = vec![
            range(2, 8000, 192_000, CpalFormat::F32),
            range(2, 8000, 192_000, CpalFormat::I16),
        ];
        let n = negotiate(
            req(44_100, 2, SampleFormat::S16),
            &ranges,
            &defcfg(2, 48_000, CpalFormat::F32),
        )
        .unwrap();
        assert_eq!(n.sample_format, CpalFormat::F32);
        assert_eq!(n.config.channels, 2);
        assert_eq!(n.config.sample_rate, 44_100);
        assert_eq!(
            n.adopted,
            AudioFormat {
                sample_rate: 44_100,
                channels: 2,
                format: SampleFormat::Float,
            }
        );
    }

    #[test]
    fn negotiate_rate_fallback_keeps_channels_at_device_rate() {
        // Stereo only goes to 48 kHz; 44.1 kHz stereo must fall back in rate.
        let ranges = vec![range(2, 48_000, 48_000, CpalFormat::F32)];
        let n = negotiate(
            req(44_100, 2, SampleFormat::S16),
            &ranges,
            &defcfg(2, 48_000, CpalFormat::F32),
        )
        .unwrap();
        assert_eq!(n.config.channels, 2);
        assert_eq!(n.config.sample_rate, 48_000);
        assert_eq!(n.adopted.sample_rate, 48_000);
        assert_eq!(n.adopted.channels, 2);
    }

    #[test]
    fn negotiate_rate_fallback_clamps_default_rate_into_range() {
        // Mono spans 8–96 kHz but the requested 192 kHz mono is outside it
        // (and the device default is 192 kHz stereo).
        let ranges = vec![
            range(1, 8000, 96_000, CpalFormat::F32),
            range(2, 8000, 192_000, CpalFormat::F32),
        ];
        let n = negotiate(
            req(192_000, 1, SampleFormat::S16),
            &ranges,
            &defcfg(2, 192_000, CpalFormat::F32),
        )
        .unwrap();
        assert_eq!(n.config.channels, 1);
        // 192 kHz default clamped into the mono range → 96 kHz.
        assert_eq!(n.config.sample_rate, 96_000);
    }

    #[test]
    fn negotiate_channel_fallback_adopts_default_config() {
        // No 6-channel range anywhere; default is stereo @ 48 kHz.
        let ranges = vec![range(2, 8000, 192_000, CpalFormat::F32)];
        let n = negotiate(
            req(48_000, 6, SampleFormat::FloatPlanar),
            &ranges,
            &defcfg(2, 48_000, CpalFormat::F32),
        )
        .unwrap();
        assert_eq!(n.config.channels, 2);
        assert_eq!(n.config.sample_rate, 48_000);
        assert_eq!(n.adopted.channels, 2);
    }

    #[test]
    fn negotiate_i16_only_device_builds_i16_stream() {
        let ranges = vec![range(2, 8000, 96_000, CpalFormat::I16)];
        let n = negotiate(
            req(48_000, 2, SampleFormat::S16),
            &ranges,
            &defcfg(2, 48_000, CpalFormat::I16),
        )
        .unwrap();
        assert_eq!(n.sample_format, CpalFormat::I16);
        // The caller-facing adopted format is still Float (backend quantizes).
        assert_eq!(n.adopted.format, SampleFormat::Float);
    }

    #[test]
    fn negotiate_rejects_degenerate_requests_and_formatless_devices() {
        let ranges = vec![range(2, 8000, 96_000, CpalFormat::F32)];
        let def = defcfg(2, 48_000, CpalFormat::F32);
        assert!(matches!(
            negotiate(req(48_000, 0, SampleFormat::S16), &ranges, &def),
            Err(AudioError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            negotiate(req(0, 2, SampleFormat::S16), &ranges, &def),
            Err(AudioError::UnsupportedFormat(_))
        ));
        // A device with ranges but no F32/I16 (e.g. U8-only) is unusable.
        let u8only = vec![range(2, 8000, 96_000, CpalFormat::U8)];
        assert!(matches!(
            negotiate(req(48_000, 2, SampleFormat::S16), &u8only, &def),
            Err(AudioError::Init(_))
        ));
        assert!(matches!(
            negotiate(req(48_000, 2, SampleFormat::S16), &[], &def),
            Err(AudioError::Init(_))
        ));
    }

    // ── sample conversion ────────────────────────────────────────────

    fn frame(fmt: i32, rate: u32, ch: u32, nb: u32, data: Vec<u8>) -> AudioFrame {
        AudioFrame {
            pts_us: 0,
            sample_rate: rate,
            channels: ch,
            sample_fmt: fmt,
            nb_samples: nb,
            data,
            frame_number: 0,
        }
    }

    fn s16_frame_stereo(frames: &[[i16; 2]]) -> AudioFrame {
        let mut data = Vec::with_capacity(frames.len() * 4);
        for [l, r] in frames {
            data.extend_from_slice(&l.to_ne_bytes());
            data.extend_from_slice(&r.to_ne_bytes());
        }
        frame(1, 48_000, 2, frames.len() as u32, data)
    }

    #[test]
    fn s16_interleaved_converts_and_clips() {
        let f = s16_frame_stereo(&[[0, 32767], [-32768, 16384]]);
        let p = frame_to_planar_f32(&f).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], vec![0.0, -1.0]);
        assert!((p[1][0] - 32767.0 / 32768.0).abs() < 1e-6);
        assert!((p[1][1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn u8_centers_at_128_and_planar_float_passes_through() {
        // Mono U8: 0 → -1.0, 128 → 0.0, 255 → just under 1.0.
        let f = frame(0, 48_000, 1, 3, vec![0u8, 128, 255]);
        let p = frame_to_planar_f32(&f).unwrap();
        assert_eq!(p[0][0], -1.0);
        assert_eq!(p[0][1], 0.0);
        assert!((p[0][2] - 127.0 / 128.0).abs() < 1e-6);

        // Planar float: planes concatenated (L block, then R block).
        let mut data = Vec::new();
        for v in [0.25f32, 0.5] {
            data.extend_from_slice(&v.to_ne_bytes());
        }
        for v in [-0.25f32, -0.5] {
            data.extend_from_slice(&v.to_ne_bytes());
        }
        let f = frame(8, 48_000, 2, 2, data);
        let p = frame_to_planar_f32(&f).unwrap();
        assert_eq!(p[0], vec![0.25, 0.5]);
        assert_eq!(p[1], vec![-0.25, -0.5]);
    }

    #[test]
    fn short_data_pads_silence_and_unknown_format_errors() {
        // Header claims 4 frames but only 1 frame of bytes is present.
        let f = s16_frame_stereo(&[[32767, 32767]]);
        let f = AudioFrame { nb_samples: 4, ..f };
        let p = frame_to_planar_f32(&f).unwrap();
        assert_eq!(p[0].len(), 4);
        assert_eq!(&p[0][1..], &[0.0; 3]);

        let f = frame(99, 48_000, 2, 1, vec![0u8; 4]);
        assert!(matches!(
            frame_to_planar_f32(&f),
            Err(AudioError::UnsupportedFormat(_))
        ));
        let f = frame(1, 0, 2, 1, vec![0u8; 4]);
        let mut pipe = OutputPipeline::new(48_000, 2);
        assert!(matches!(pipe.push_frame(&f), Err(AudioError::Write(_))));
    }

    // ── channel mixing ───────────────────────────────────────────────

    #[test]
    fn mix_mono_broadcasts_and_stereo_averages_to_mono() {
        let up = mix_channels(vec![vec![0.5f32, -0.5]], 2);
        assert_eq!(up, vec![vec![0.5, -0.5], vec![0.5, -0.5]]);
        let down = mix_channels(vec![vec![1.0f32, 1.0], vec![-1.0, -1.0]], 1);
        assert_eq!(down, vec![vec![0.0, 0.0]]);
        // 3 → 2 keeps the first two channels.
        let keep = mix_channels(vec![vec![1.0f32], vec![2.0], vec![3.0]], 2);
        assert_eq!(keep, vec![vec![1.0], vec![2.0]]);
        // 1 → 1 and 2 → 2 are identity.
        let id = mix_channels(vec![vec![7.0f32], vec![8.0]], 2);
        assert_eq!(id, vec![vec![7.0], vec![8.0]]);
    }

    // ── pipeline: fast path, resampling, delay, reset ────────────────

    fn float_frame_stereo(rate: u32, nb: u32, value_l: f32, value_r: f32) -> AudioFrame {
        let mut data = Vec::with_capacity(nb as usize * 8);
        for _ in 0..nb {
            data.extend_from_slice(&value_l.to_ne_bytes());
            data.extend_from_slice(&value_r.to_ne_bytes());
        }
        frame(3, rate, 2, nb, data)
    }

    #[test]
    fn pipeline_fast_path_produces_exactly_and_tracks_delay() {
        let mut pipe = OutputPipeline::new(48_000, 2);
        pipe.push_frame(&float_frame_stereo(48_000, 1024, 0.5, -0.5))
            .unwrap();
        assert_eq!(pipe.queued_frames(), 1024);
        assert!((pipe.delay_seconds(0) - 1024.0 / 48_000.0).abs() < 1e-12);
        // One callback quantum of device-side latency adds on top.
        assert!((pipe.delay_seconds(512) - 1536.0 / 48_000.0).abs() < 1e-12);

        let mut out = vec![0.0f32; 512]; // 256 frames stereo, interleaved
        pipe.fill(&mut out);
        assert_eq!(pipe.consumed_frames, 256);
        assert_eq!(pipe.queued_frames(), 1024 - 256);
        // Queue drains in order: even samples are L (0.5), odd are R (-0.5).
        for (i, &v) in out.iter().enumerate() {
            let expect = if i % 2 == 0 { 0.5 } else { -0.5 };
            assert_eq!(v, expect, "interleaved fill order at sample {i}");
        }

        // Underrun: remainder drains, then equilibrium silence is counted.
        let mut out = vec![99.0f32; 2048];
        pipe.fill(&mut out);
        assert_eq!(pipe.queued_frames(), 0);
        assert!(out.ends_with(&[0.0; 4]));
        assert!(pipe.silent_frames > 0);
    }

    #[test]
    fn pipeline_i16_fill_quantizes() {
        let mut pipe = OutputPipeline::new(48_000, 1);
        let mut data = Vec::new();
        for v in [1.0f32, -1.0, 0.0] {
            data.extend_from_slice(&v.to_ne_bytes());
        }
        pipe.push_frame(&frame(3, 48_000, 1, 3, data)).unwrap();
        let mut out = vec![0i16; 3];
        pipe.fill(&mut out);
        assert_eq!(out[2], 0);
        assert!(out[0] > 32000, "full-scale must quantize near i16::MAX");
        assert!(out[1] < -32000, "-1.0 must quantize near i16::MIN");
    }

    #[test]
    fn pipeline_resamples_44100_to_48000() {
        let mut pipe = OutputPipeline::new(48_000, 2);
        // ~1 s of flat DC at 44.1 kHz, in 1024-frame chunks (43 × 1024).
        // DC resamples exactly (no filter ripple to bound), so the count is
        // the assertion: 44032 in → ~47922 out, minus the sub-chunk leftover.
        let chunks = 43;
        for _ in 0..chunks {
            pipe.push_frame(&float_frame_stereo(44_100, 1024, 0.25, 0.25))
                .unwrap();
        }
        let produced = pipe.produced_frames;
        let ideal = 44032.0 * 48_000.0 / 44_100.0; // ≈ 47922
        assert!(
            (produced as f64 - ideal).abs() < 1500.0,
            "produced {produced} vs ideal {ideal:.0}"
        );
        // Leftover that never made a full chunk stays pending, not lost.
        // (44032 is an exact multiple of the 1024-frame input chunk, so push
        // one trailing partial chunk to exercise the FIFO remainder.)
        pipe.push_frame(&float_frame_stereo(44_100, 100, 0.25, 0.25))
            .unwrap();
        assert_eq!(pipe.produced_frames, produced);
        assert!(pipe.pending_device_frames() > 0);
        // DC in → DC out once past the resampler's startup transient
        // (rubato FFT resamplers emit ~output_delay frames of leading
        // silence while the filter warms up — expected, not drift).
        let mut warmup = vec![0.0f32; 8192];
        pipe.fill(&mut warmup);
        let mut steady = vec![0.0f32; 4096];
        pipe.fill(&mut steady);
        for &v in &steady {
            assert!((v - 0.25).abs() < 0.02, "DC resample drifted: {v}");
        }
    }

    #[test]
    fn pipeline_rate_switch_drops_stale_leftover() {
        let mut pipe = OutputPipeline::new(48_000, 2);
        // Half a chunk at 44.1 kHz: sits in the FIFO, produces nothing.
        pipe.push_frame(&float_frame_stereo(44_100, 100, 0.5, 0.5))
            .unwrap();
        assert_eq!(pipe.produced_frames, 0);
        assert!(pipe.pending_device_frames() > 0);
        // Switching to the device rate takes the fast path and drops it.
        pipe.push_frame(&float_frame_stereo(48_000, 64, 0.5, 0.5))
            .unwrap();
        assert_eq!(pipe.produced_frames, 64);
        assert_eq!(pipe.pending_device_frames(), 0);
    }

    #[test]
    fn pipeline_reset_returns_to_post_init_state() {
        let mut pipe = OutputPipeline::new(48_000, 2);
        pipe.push_frame(&float_frame_stereo(44_100, 2048, 0.5, 0.5))
            .unwrap();
        assert!(pipe.produced_frames > 0);
        pipe.clear();
        assert_eq!(pipe.queued_frames(), 0);
        assert_eq!(pipe.produced_frames, 0);
        assert_eq!(pipe.consumed_frames, 0);
        assert_eq!(pipe.delay_seconds(0), 0.0);
        // Usable again immediately after.
        pipe.push_frame(&float_frame_stereo(48_000, 16, 0.1, 0.1))
            .unwrap();
        assert_eq!(pipe.queued_frames(), 16);
    }
}
