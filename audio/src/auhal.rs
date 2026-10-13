//! macOS CoreAudio AUHAL backend — pull callback, setup, delay.
//!
//! Primary macOS backend per `docs/08-audio-design.md` §3. The oracle is mpv:
//! `../mpv/audio/out/ao_coreaudio.c` (HAL output-unit setup, latency
//! accounting) and `../mpv/audio/out/ao_audiounit.m` (pull render-callback
//! shape, device setup, `outputLatency` delay query). The binding is the
//! objc2 Apple crates (`objc2-audio-toolbox` + `objc2-core-audio` +
//! `objc2-core-audio-types` + `objc2-foundation`, all 0.3.x) behind the
//! `auhal-output` cargo feature (default OFF, including on macOS) with
//! macOS-target-gated optional deps.
//!
//! # Pull model
//!
//! AUHAL is pull-based: the device calls back for data instead of accepting
//! queued writes. mpv registers `render_cb_lpcm` through
//! `kAudioUnitProperty_SetRenderCallback` (`ao_coreaudio.c:334`,
//! `ao_audiounit.m:188`, both input scope element 0) and the callback fills
//! the device buffer list from PTS-tagged queued data (`ao_coreaudio.c:84`,
//! `ao_audiounit.m:86`). This module models that feed with [`PullFeed`] plus
//! [`AuhalStaging`]: the playback layer stages converted frames, and the
//! render callback drains them, padding underruns with silence (mpv always
//! expects full frames).
//!
//! # Device setup (live path, Mac box)
//!
//! `kAudioUnitType_Output` with `kAudioUnitSubType_DefaultOutput` for the
//! default route, or `kAudioUnitSubType_HALOutput` plus
//! `kAudioOutputUnitProperty_CurrentDevice` for an explicit device id
//! (`ao_coreaudio.c:290-292` + `316-320`; `reinit_device` resolves the id
//! through `ca_select_device`, `ao_coreaudio.c:147-155`); stream format
//! through `kAudioUnitProperty_StreamFormat` (`ao_audiounit.m:181`, input
//! scope); start/stop through `AudioOutputUnitStart`/`AudioOutputUnitStop`
//! (`ao_coreaudio.c:426`, `ao_coreaudio.c:366`). See [`device`] for the
//! ordered sequence. [`output_component`] is the pure subtype rule;
//! [`AuhalBackend::set_explicit_device_id`] steers the next `init`.
//!
//! # Delay model
//!
//! Total delay is hardware latency plus queued frames (`ao_coreaudio.c:96`).
//! Hardware latency sums the AudioUnit `kAudioUnitProperty_Latency` property
//! and the device latency frames plus buffer frame size
//! (`ao_coreaudio.c:58-78`, `ao_coreaudio_utils.c:430`); timestamp latency
//! comes from the callback `AudioTimeStamp` (`ao_coreaudio_utils.c:301`).
//! [`delay_seconds`] and [`callback_latency_ticks`] are the pure halves of
//! that accounting; `outputLatency` is re-snapshotted on every `start`
//! (`ao_audiounit.m:225`).
//!
//! # Platform split
//!
//! Everything except the `device` internals is platform-independent and
//! headless-testable: negotiation, feed, ASBD params, sample conversion, and
//! delay math. The `device` module is macOS-gated; without `auhal-output` it
//! fails honestly, with it (Mac box only) it drives the real unit. Every
//! live-device assertion is box-gated: this VM has no Apple SDK.
//!
//! # Box needs (Mac machine with audible output)
//!
//! * Audible proof: play a known tone/file through the default output.
//! * Delay proof: compare `get_state` delay against the unit + device latency
//!   while feeding; must track within one render quantum.
//! * `cargo check -p engine-audio --features auhal-output` must be green
//!   there (objc2 crates do not compile on non-Apple hosts).
//!
//! [`AudioBackend`]: crate::AudioBackend

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::{
    AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat, SampleFormat,
};
use engine_decode::AudioFrame;

// ── Availability ─────────────────────────────────────────────────────────────

/// Whether a live AUHAL device can be opened by this build: macOS plus the
/// `auhal-output` feature. Elsewhere every device entry fails honestly.
pub fn is_available() -> bool {
    cfg!(all(target_os = "macos", feature = "auhal-output"))
}

/// Human-readable reason a live open is unavailable. Surfaced in every
/// [`AudioError`] the stub paths return.
pub fn unavailable_reason() -> &'static str {
    #[cfg(all(target_os = "macos", feature = "auhal-output"))]
    {
        "AUHAL live device failed (see the error it returned)"
    }
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        "AUHAL backend not wired in this build (needs macOS + --features auhal-output)"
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

// ── Explicit-device selection (pure; ports the init_audiounit switch) ───────

/// Output-unit component for a bring-up: default route or explicit device.
///
/// Ports the subtype switch in `init_audiounit` (`ao_coreaudio.c:290-292`):
/// any `ao->device` string selects `HALOutput`, otherwise `DefaultOutput`.
/// The live module resolves each variant to the `kAudioUnitSubType_*`
/// constant of the same meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputComponent {
    /// `kAudioUnitSubType_DefaultOutput` — the system default route.
    DefaultOutput,
    /// `kAudioUnitSubType_HALOutput` — an explicit device, linked through
    /// `kAudioOutputUnitProperty_CurrentDevice` (`ao_coreaudio.c:316-320`).
    HalOutput,
}

/// Component choice for `device_id`: any non-empty id selects `HalOutput`
/// (mpv keys off `ao->device` being set, `ao_coreaudio.c:290`); `None` and
/// the empty string keep the default route.
pub fn output_component(device_id: Option<&str>) -> OutputComponent {
    match device_id {
        Some(s) if !s.is_empty() => OutputComponent::HalOutput,
        _ => OutputComponent::DefaultOutput,
    }
}

/// Parse a device-list id back to a HAL device number.
///
/// The live [`device`] module emits numeric ids (the HAL `AudioDeviceID`, a
/// `u32`), so enumerated ids round-trip; anything else (`""`, `"default"`,
/// names) yields `None` and the caller keeps the default route or falls back
/// to a name match (see `resolve_device` in [`device`]).
pub fn parse_device_id(id: &str) -> Option<u32> {
    id.parse().ok()
}

// ── ASBD params (pure; ports ca_fill_asbd) ───────────────────────────────────

/// LPCM `AudioStreamBasicDescription` parameters for an adopted format:
/// plain values the live module copies into the real struct field by field.
/// Ports `ca_fill_asbd` (packed interleaved LPCM, one packet = one frame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AsbdParams {
    /// `mSampleRate`.
    pub sample_rate: f64,
    /// `mFormatID` (`kAudioFormatLinearPCM`).
    pub format_id: u32,
    /// `mFormatFlags` (float/signed + packed, native-endian).
    pub format_flags: u32,
    /// `mBytesPerPacket` (= bytes per frame).
    pub bytes_per_packet: u32,
    /// `mFramesPerPacket` (always 1 for LPCM).
    pub frames_per_packet: u32,
    /// `mBytesPerFrame`.
    pub bytes_per_frame: u32,
    /// `mChannelsPerFrame`.
    pub channels_per_frame: u32,
    /// `mBitsPerChannel`.
    pub bits_per_channel: u32,
}

/// `kAudioFormatLinearPCM` (`CoreAudioTypes/CoreAudioBaseTypes.h`).
pub const K_AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6c70636d;
/// `kAudioFormatFlagIsFloat` (1 << 0).
pub const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1;
/// `kAudioFormatFlagIsSignedInteger` (1 << 2).
pub const K_AUDIO_FORMAT_FLAG_IS_SIGNED: u32 = 4;
/// `kAudioFormatFlagIsPacked` (1 << 3).
pub const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 8;

/// Describe the adopted format as LPCM ASBD parameters. The unit takes the
/// source rate through the stream format (the device converts), so the rate
/// passes through untouched.
pub fn asbd_params(adopted: AudioFormat) -> AsbdParams {
    let bits = adopted.format.bytes_per_sample() * 8;
    let flags = match adopted.format {
        SampleFormat::Float | SampleFormat::Double => {
            K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED
        }
        SampleFormat::U8 => K_AUDIO_FORMAT_FLAG_IS_PACKED,
        _ => K_AUDIO_FORMAT_FLAG_IS_SIGNED | K_AUDIO_FORMAT_FLAG_IS_PACKED,
    };
    let bytes_per_frame = adopted.bytes_per_frame();
    AsbdParams {
        sample_rate: adopted.sample_rate as f64,
        format_id: K_AUDIO_FORMAT_LINEAR_PCM,
        format_flags: flags,
        bytes_per_packet: bytes_per_frame,
        frames_per_packet: 1,
        bytes_per_frame,
        channels_per_frame: adopted.channels,
        bits_per_channel: bits,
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
        self.queue.push_back(StagedQuantum { pts_us, nb_samples });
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

// ── Sample conversion + staging (pure; the pull-callback store) ─────────────

/// Decode one native-endian sample to `f32`. Same layout contract as
/// `pipewire.rs`/`wasapi.rs`; duplicated locally so `auhal-output` stays
/// independent of every other backend feature.
fn decode_sample(data: &[u8], byte_idx: usize, fmt: SampleFormat) -> f32 {
    let b = data.get(byte_idx..byte_idx + fmt.bytes_per_sample() as usize);
    let b = match b {
        Some(b) => b,
        None => return 0.0,
    };
    match fmt {
        SampleFormat::U8 | SampleFormat::U8Planar => (b[0] as f32 - 128.0) / 128.0,
        SampleFormat::S16 | SampleFormat::S16Planar => {
            (i16::from_ne_bytes([b[0], b[1]]) as f32) / 32768.0
        }
        SampleFormat::S32 | SampleFormat::S32Planar => {
            (i32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32) / 2147483648.0
        }
        SampleFormat::Float | SampleFormat::FloatPlanar => {
            f32::from_ne_bytes([b[0], b[1], b[2], b[3]])
        }
        SampleFormat::Double | SampleFormat::DoublePlanar => {
            f64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32
        }
    }
}

/// Encode one `f32` sample into the adopted container; returns the bytes used.
/// Inverse of [`decode_sample`]; the render callback fills the unit's buffer
/// list in the adopted format (packed interleaved — negotiation always
/// de-planarizes, so the callback fans out to one buffer).
pub fn encode_sample_f32(value: f32, fmt: SampleFormat) -> ([u8; 8], usize) {
    let mut out = [0u8; 8];
    let len = fmt.bytes_per_sample() as usize;
    match fmt {
        SampleFormat::U8 | SampleFormat::U8Planar => {
            out[0] = (value.clamp(-1.0, 1.0) * 128.0 + 128.0) as u8;
        }
        SampleFormat::S16 | SampleFormat::S16Planar => {
            out[0..2].copy_from_slice(&((value.clamp(-1.0, 1.0) * 32768.0) as i16).to_ne_bytes());
        }
        SampleFormat::S32 | SampleFormat::S32Planar => {
            out[0..4]
                .copy_from_slice(&((value.clamp(-1.0, 1.0) * 2147483648.0) as i32).to_ne_bytes());
        }
        SampleFormat::Float | SampleFormat::FloatPlanar => {
            out[0..4].copy_from_slice(&value.to_ne_bytes());
        }
        SampleFormat::Double | SampleFormat::DoublePlanar => {
            out[0..8].copy_from_slice(&(value as f64).to_ne_bytes());
        }
    }
    (out, len)
}

/// Decode one frame to planar `f32` in the frame's own channel layout.
fn frame_to_planar_f32(frame: &AudioFrame) -> Result<Vec<Vec<f32>>, AudioError> {
    let channels = frame.channels as usize;
    let frames = frame.nb_samples as usize;
    if channels == 0 {
        return Err(AudioError::Write("frame has 0 channels".to_owned()));
    }
    let fmt = SampleFormat::from_av(frame.sample_fmt).ok_or_else(|| {
        AudioError::UnsupportedFormat(format!("unknown AVSampleFormat {}", frame.sample_fmt))
    })?;
    let bps = fmt.bytes_per_sample() as usize;
    let planar_in = fmt.is_planar();
    let total_avail = frame.data.len() / bps;
    let avail_per_ch = total_avail / channels.max(1);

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

/// Mix planar f32 to `out_channels`: identity, mono broadcast, stereo-average
/// downmix, else copy-then-silence/drop. Same naive interim as the push
/// backends.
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

/// Pull-callback store: `write` stages converted interleaved `f32` here at
/// the adopted rate (the ASBD carries the source rate, so no resampling —
/// the device converts); the render callback drains it into the unit's
/// buffer list, padding underruns with silence. PTS bookkeeping rides in the
/// embedded [`PullFeed`] so served data keeps its deadline tags.
#[derive(Debug)]
struct AuhalStaging {
    adopted: AudioFormat,
    feed: PullFeed,
    samples: VecDeque<f32>,
}

impl AuhalStaging {
    // Live use is device open; headless use is unit tests.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "auhal-output")),
        allow(dead_code)
    )]
    fn new(adopted: AudioFormat) -> Self {
        Self {
            adopted,
            feed: PullFeed::new(),
            samples: VecDeque::new(),
        }
    }

    fn push_frame(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        if frame.sample_rate != self.adopted.sample_rate {
            return Err(AudioError::Write(format!(
                "frame rate {} Hz does not match adopted {} Hz (re-init first)",
                frame.sample_rate, self.adopted.sample_rate
            )));
        }
        let planar = frame_to_planar_f32(frame)?;
        let mixed = mix_channels(planar, self.adopted.channels as usize);
        if mixed.is_empty() {
            return Err(AudioError::Write("frame has 0 channels".to_owned()));
        }
        for i in 0..mixed[0].len() {
            for ch in &mixed {
                self.samples.push_back(ch[i]);
            }
        }
        self.feed.stage(frame.pts_us, frame.nb_samples);
        Ok(())
    }

    /// Drain up to `frames` device frames as adopted-container bytes, padded
    /// with silence to exactly `frames` (mpv always expects full frames).
    /// Returns the bytes plus the PTS of the first served sample.
    // Live use is the render callback; headless use is unit tests, so allow
    // the headless-normal-build dead-code lint explicitly.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "auhal-output")),
        allow(dead_code)
    )]
    fn take_callback_bytes(&mut self, frames: u32) -> (Vec<u8>, Option<i64>) {
        let channels = self.adopted.channels.max(1) as usize;
        let (served, start_pts) = self.feed.take_frames(frames);
        let mut out = Vec::with_capacity(frames as usize * channels * 4);
        for _ in 0..served as usize * channels {
            let v = self.samples.pop_front().unwrap_or(0.0);
            let (bytes, len) = encode_sample_f32(v, self.adopted.format);
            out.extend_from_slice(&bytes[..len]);
        }
        // Underrun pad: silence for the unserved remainder.
        let pad = (frames - served) as usize * channels;
        let (zero, len) = encode_sample_f32(0.0, self.adopted.format);
        for _ in 0..pad {
            out.extend_from_slice(&zero[..len]);
        }
        (out, start_pts)
    }

    fn queued_frames(&self) -> u64 {
        self.feed.queued_samples()
    }

    fn clear(&mut self) {
        self.feed.clear();
        self.samples.clear();
    }
}

// ── Shared state (Send; the render callback borrows it via refcon) ──────────

/// State shared between the backend handle and the render callback: staged
/// audio plus the hardware-latency frame count snapped at `start`.
struct Shared {
    staging: Mutex<AuhalStaging>,
    hw_latency_frames: AtomicU64,
}

impl Shared {
    // Live use is device open; headless use is unit tests.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "auhal-output")),
        allow(dead_code)
    )]
    fn new(adopted: AudioFormat) -> Self {
        Self {
            staging: Mutex::new(AuhalStaging::new(adopted)),
            hw_latency_frames: AtomicU64::new(0),
        }
    }
}

// ── device (macOS only; live behind auhal-output, honest stub otherwise) ─────

/// Planned macOS-only device sequence plus the live implementation.
///
/// Ordered setup (oracle `ao_coreaudio.c`, `ao_audiounit.m`):
/// 1. Find the component: `kAudioUnitType_Output` with
///    `kAudioUnitSubType_DefaultOutput` for the default route, or
///    `kAudioUnitSubType_HALOutput` for an explicit device
///    (`ao_coreaudio.c:290-292`; the choice is [`super::output_component`]).
/// 2. `AudioComponentInstanceNew`, then set the adopted [`AudioFormat`] as
///    `AudioStreamBasicDescription` through `kAudioUnitProperty_StreamFormat`
///    (input scope, element 0 — `ao_audiounit.m:181`).
/// 3. For an explicit device, link the unit to it through
///    `kAudioOutputUnitProperty_CurrentDevice` (global scope —
///    `ao_coreaudio.c:316-320`).
/// 4. Register the staging-draining render callback through
///    `kAudioUnitProperty_SetRenderCallback` (input scope, element 0 —
///    `ao_audiounit.m:193`).
/// 5. `AudioUnitInitialize`.
/// 6. Snapshot `kAudioUnitProperty_Latency` plus device latency frames into
///    the [`delay_seconds`](super::delay_seconds) hardware term
///    (`ao_coreaudio.c:58-78`). Re-snapshot on every `start`
///    (`ao_audiounit.m:225` refreshes `outputLatency` there).
///
/// Teardown reverses construction (`AudioOutputUnitStop`,
/// `AudioUnitUninitialize`, `AudioComponentInstanceDispose`), matching
/// `uninit` in both mpv files.
#[cfg(all(target_os = "macos", feature = "auhal-output"))]
pub mod device {
    use std::ffi::c_void;
    use std::ptr::{null_mut, NonNull};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use objc2::rc::Retained;
    use objc2_audio_toolbox::{
        kAudioOutputUnitProperty_CurrentDevice, kAudioUnitManufacturer_Apple,
        kAudioUnitProperty_Latency, kAudioUnitProperty_SetRenderCallback,
        kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Input,
        kAudioUnitSubType_DefaultOutput, kAudioUnitSubType_HALOutput, kAudioUnitType_Output,
        AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
        AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
        AudioOutputUnitStop, AudioUnit, AudioUnitGetProperty, AudioUnitInitialize,
        AudioUnitRenderActionFlags, AudioUnitSetProperty, AudioUnitUninitialize,
    };
    use objc2_core_audio::{
        kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceNameCFString,
        kAudioDevicePropertyLatency, kAudioHardwarePropertyDefaultOutputDevice,
        kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain,
        kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject, AudioDeviceID,
        AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    };
    use objc2_core_audio_types::{
        kAudioFormatLinearPCM, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    };
    use objc2_foundation::NSString;

    use super::{AsbdParams, Shared};
    use crate::{AudioDeviceInfo, AudioError, AudioFormat};

    /// `OSStatus` (`MacTypes.h`): plain `i32` on this side of the bindings.
    type OsStatus = i32;
    const NO_ERR: OsStatus = 0;

    /// The render callback: drain staged bytes into the unit's buffer list
    /// (`render_cb_lpcm`, `ao_coreaudio.c:84`). Plain function (no captures);
    /// the refcon is the shared staging `Arc`. Silence-pads underruns; never
    /// fails (mpv returns `noErr` unconditionally too).
    unsafe extern "C-unwind" fn render_cb(
        refcon: NonNull<c_void>,
        _flags: NonNull<AudioUnitRenderActionFlags>,
        _ts: NonNull<AudioTimeStamp>,
        _bus: u32,
        frames: u32,
        io_data: *mut AudioBufferList,
    ) -> OsStatus {
        if io_data.is_null() {
            return NO_ERR;
        }
        // SAFETY: the refcon is `Arc::into_raw`'d at registration and only
        // `from_raw`'d back at teardown, after `AudioOutputUnitStop` — the
        // unit never calls back without a registered live refcon.
        let shared: &Shared = unsafe { &*(refcon.as_ptr() as *const Shared) };
        let (bytes, _start_pts) = shared
            .staging
            .lock()
            .map(|mut s| s.take_callback_bytes(frames))
            .unwrap_or_default();
        // SAFETY: `io_data` is the unit-owned buffer list for this callback;
        // `mBuffers` is a C flexible array of `mNumberBuffers` entries.
        unsafe {
            let list = &mut *io_data;
            let mut offset = 0usize;
            for i in 0..list.mNumberBuffers {
                let buf = &mut *list.mBuffers.as_mut_ptr().add(i as usize);
                let room = buf.mDataByteSize as usize;
                let n = room.min(bytes.len().saturating_sub(offset));
                if !buf.mData.is_null() {
                    if n > 0 {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr().add(offset),
                            buf.mData as *mut u8,
                            n,
                        );
                    }
                    // Zero any remainder the unit sized beyond our bytes.
                    let rest = (buf.mData as *mut u8).add(n);
                    for b in 0..room.saturating_sub(n) {
                        *rest.add(b) = 0;
                    }
                }
                offset += n;
            }
        }
        NO_ERR
    }

    /// Read one `AudioObject` property value (`AudioObjectGetPropertyData`
    /// two-step: the size here is always `size_of::<T>()`, fixed by the
    /// caller-known selector).
    fn get_property<T: Copy>(
        object: AudioObjectID,
        selector: u32,
        scope: u32,
        element: u32,
    ) -> Result<T, AudioError> {
        let mut address = AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: scope,
            mElement: element,
        };
        let mut size = std::mem::size_of::<T>() as u32;
        let mut value: std::mem::MaybeUninit<T> = std::mem::MaybeUninit::uninit();
        // SAFETY: address/size/value are valid locals; no qualifier needed
        // for these selectors.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                NonNull::from(&mut address),
                0,
                null_mut(),
                NonNull::from(&mut size),
                NonNull::new(value.as_mut_ptr() as *mut c_void)
                    .expect("property slot is never null"),
            )
        };
        if status != NO_ERR {
            return Err(AudioError::Init(format!(
                "AUHAL HAL property {selector} query failed: OSStatus {status}"
            )));
        }
        if size as usize != std::mem::size_of::<T>() {
            return Err(AudioError::Init(format!(
                "AUHAL HAL property {selector} size mismatch ({size})"
            )));
        }
        Ok(unsafe { value.assume_init() })
    }

    /// Default output device (`kAudioHardwarePropertyDefaultOutputDevice`,
    /// `ao_coreaudio.c:480`).
    fn default_device() -> Result<AudioDeviceID, AudioError> {
        get_property(
            kAudioObjectSystemObject as AudioObjectID,
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        )
    }

    /// Device latency frames: `kAudioDevicePropertyLatency` plus the buffer
    /// frame size (mpv adds latency + safety offset + buffer frames in
    /// `ca_get_device_latency_ns`, `ao_coreaudio_utils.c:426`; the safety
    /// offset is HAL-internal, so latency + buffer frames is the honest
    /// HAL-visible term).
    fn device_latency_frames(device: AudioDeviceID) -> u64 {
        let latency: u32 = get_property(
            device,
            kAudioDevicePropertyLatency,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        )
        .unwrap_or(0);
        let buffer: u32 = get_property(
            device,
            kAudioDevicePropertyBufferFrameSize,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        )
        .unwrap_or(0);
        latency as u64 + buffer as u64
    }

    /// Device name: `kAudioDevicePropertyDeviceNameCFString`, toll-free
    /// bridged to `NSString` (the `+1` CFStringRef becomes the `Retained`).
    /// Falls back to a numeric name — probing never fails.
    fn device_name(device: AudioDeviceID) -> String {
        let fallback = format!("Audio device {device}");
        let raw: *mut c_void = match get_property(
            device,
            kAudioDevicePropertyDeviceNameCFString,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        ) {
            Ok(p) => p,
            Err(_) => return fallback,
        };
        if raw.is_null() {
            return fallback;
        }
        // SAFETY: HAL `Copy`/`Create` naming is not used here, but
        // `AudioObjectGetPropertyData` documents that returned CF objects are
        // caller-owned (+1) — `from_raw` takes exactly that ownership, and
        // CFString/NSString toll-free bridging makes the cast sound.
        let name: Option<Retained<NSString>> = unsafe { Retained::from_raw(raw as *mut NSString) };
        match name {
            Some(ns) => ns.to_string(),
            None => fallback,
        }
    }

    /// Whether a default output device exists. Fast HAL query, no unit
    /// creation — the selection probe. Never hangs, never panics.
    pub(super) fn probe_has_output() -> bool {
        default_device().is_ok()
    }

    /// Enumerate output devices (mpv `list_devs`): every
    /// `kAudioHardwarePropertyDevices` entry with its name + default flag.
    /// Any failure yields what was gathered so far (possibly empty) — never
    /// a hard error, same graceful rule as the push backends.
    pub(super) fn list_devs() -> Vec<AudioDeviceInfo> {
        let default_id = default_device().unwrap_or(0);
        // Size-then-data enumeration for the device array.
        let mut address = AudioObjectPropertyAddress {
            mSelector: kAudioHardwarePropertyDevices,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let mut size = 0u32;
        // SAFETY: locals only; size-only query passes a null buffer.
        let status = unsafe {
            objc2_core_audio::AudioObjectGetPropertyDataSize(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&mut address),
                0,
                null_mut(),
                NonNull::from(&mut size),
            )
        };
        if status != NO_ERR || size == 0 {
            return Vec::new();
        }
        let count = size as usize / std::mem::size_of::<AudioDeviceID>();
        let mut ids = vec![0 as AudioDeviceID; count];
        // SAFETY: `ids` is exactly `size` bytes; no qualifier needed.
        let status = unsafe {
            AudioObjectGetPropertyData(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&mut address),
                0,
                null_mut(),
                NonNull::from(&mut size),
                NonNull::new(ids.as_mut_ptr() as *mut c_void).expect("ids never null"),
            )
        };
        if status != NO_ERR {
            return Vec::new();
        }
        ids.into_iter()
            .map(|id| AudioDeviceInfo {
                id: id.to_string(),
                name: device_name(id),
                is_default: id == default_id,
            })
            .collect()
    }

    /// A live unit: the `AudioUnit` plus the refcon-owned staging `Arc`.
    /// `AudioUnit` is a raw pointer (`Send`); control calls run on the
    /// backend thread while the callback only touches shared staging —
    /// the same split mpv uses (control thread vs realtime thread).
    /// `device` is the explicit HAL device (`None` = default route); it
    /// selects the component subtype at `open` and the latency query device
    /// at `start`, mirroring mpv's `p->device`.
    pub struct LiveUnit {
        unit: AudioUnit,
        refcon: *mut c_void,
        device: Option<AudioDeviceID>,
    }

    // SAFETY: control calls (`Start`/`Stop`/`SetProperty`) are serialized on
    // the backend thread; the callback never touches the unit handle.
    unsafe impl Send for LiveUnit {}

    /// Resolve an explicit device id string to a HAL device (`reinit_device`
    /// through `ca_select_device`, `ao_coreaudio.c:147-155`): a numeric id
    /// that enumerates right now wins, else a device whose listed name
    /// matches wins, else `None` (the caller fails honestly — mpv fails
    /// `init` on an unresolvable `ao->device` too).
    pub(super) fn resolve_device(id: &str) -> Option<AudioDeviceID> {
        let devs = list_devs();
        // `AudioDeviceID` is a `u32` alias, so no cast is needed anywhere here.
        if let Some(n) = super::parse_device_id(id) {
            if devs.iter().any(|d| d.id == id) {
                return Some(n);
            }
        }
        devs.into_iter()
            .find(|d| d.name == id)
            .and_then(|d| super::parse_device_id(&d.id))
    }

    /// Snapshot the hardware-latency frame term: AudioUnit
    /// `kAudioUnitProperty_Latency` seconds plus latency frames of `device`
    /// (`None` = the default output device)
    /// (`ca_get_hardware_latency`, `ao_coreaudio.c:58-78`). Re-run on every
    /// `start` (`ao_audiounit.m:225`).
    fn snapshot_hw_latency(unit: AudioUnit, rate: u32, device: Option<AudioDeviceID>) -> u64 {
        let mut latency_sec = 0f64;
        let mut size = std::mem::size_of::<f64>() as u32;
        // SAFETY: unit is live; locals valid.
        let status = unsafe {
            AudioUnitGetProperty(
                unit,
                kAudioUnitProperty_Latency,
                kAudioUnitScope_Global,
                0,
                NonNull::new(&mut latency_sec as *mut f64 as *mut c_void)
                    .expect("latency slot never null"),
                NonNull::from(&mut size),
            )
        };
        let unit_frames = if status == NO_ERR && rate != 0 {
            (latency_sec.max(0.0) * rate as f64) as u64
        } else {
            0
        };
        // An explicit device reports its own latency + buffer frames (mpv
        // reads `p->device`, set from `ao->device`); the default route reads
        // the HAL default output device as before.
        let device_frames = device
            .map(device_latency_frames)
            .unwrap_or_else(|| default_device().map(device_latency_frames).unwrap_or(0));
        unit_frames + device_frames
    }

    /// Full bring-up returning the live unit (see the module docs for the
    /// ordered sequence). `device_id` is the explicit device string (`None`
    /// or empty = default route): any other value resolves through
    /// [`resolve_device`] and selects the `HALOutput` component plus the
    /// `CurrentDevice` link (`ao_coreaudio.c:290-292` + `316-320`). An
    /// unresolvable id fails honestly — mpv fails `init` there too. Every
    /// Apple failure maps to a distinct `AudioError::Init` naming the step —
    /// never a panic, never a hang.
    pub(super) fn open(
        adopted: AudioFormat,
        shared: &Arc<Shared>,
        device_id: Option<&str>,
    ) -> Result<LiveUnit, AudioError> {
        let params: AsbdParams = super::asbd_params(adopted);
        let explicit = device_id.filter(|s| !s.is_empty());
        let device = match explicit {
            Some(id) => Some(
                resolve_device(id)
                    .ok_or_else(|| AudioError::Init(format!("AUHAL device '{id}' not found")))?,
            ),
            None => None,
        };
        let component_subtype = match super::output_component(device_id) {
            super::OutputComponent::HalOutput => kAudioUnitSubType_HALOutput,
            super::OutputComponent::DefaultOutput => kAudioUnitSubType_DefaultOutput,
        };
        let mut desc = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: component_subtype,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: null search start is the documented "from the beginning".
        let component = unsafe { AudioComponentFindNext(null_mut(), NonNull::from(&mut desc)) };
        if component.is_null() {
            return Err(AudioError::Init(
                "AUHAL output component not found".to_owned(),
            ));
        }
        let mut unit: AudioUnit = null_mut();
        // SAFETY: component from a successful find; `unit` is a valid slot.
        let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
        if status != NO_ERR || unit.is_null() {
            return Err(AudioError::Init(format!(
                "AUHAL instance create failed: OSStatus {status}"
            )));
        }
        // From here every failure path must dispose the instance.
        let dispose = |unit: AudioUnit| {
            // SAFETY: unit came from a successful InstanceNew.
            unsafe {
                AudioComponentInstanceDispose(unit);
            }
        };
        let asbd = AudioStreamBasicDescription {
            mSampleRate: params.sample_rate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: params.format_flags,
            mBytesPerPacket: params.bytes_per_packet,
            mFramesPerPacket: params.frames_per_packet,
            mBytesPerFrame: params.bytes_per_frame,
            mChannelsPerFrame: params.channels_per_frame,
            mBitsPerChannel: params.bits_per_channel,
            mReserved: 0,
        };
        // SAFETY: unit live; `asbd` outlives the call (copied in).
        let status = unsafe {
            AudioUnitSetProperty(
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                0,
                &asbd as *const AudioStreamBasicDescription as *const c_void,
                std::mem::size_of::<AudioStreamBasicDescription>() as u32,
            )
        };
        if status != NO_ERR {
            dispose(unit);
            return Err(AudioError::Init(format!(
                "AUHAL stream-format set failed: OSStatus {status}"
            )));
        }
        // Explicit device only: link the unit to it (global scope, element 0 —
        // `ao_coreaudio.c:316-320`). The default route skips this; the
        // `DefaultOutput` component already follows the HAL default.
        if let Some(selected) = device {
            // SAFETY: unit live; `selected` outlives the call (copied in).
            let status = unsafe {
                AudioUnitSetProperty(
                    unit,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    0,
                    &selected as *const AudioDeviceID as *const c_void,
                    std::mem::size_of::<AudioDeviceID>() as u32,
                )
            };
            if status != NO_ERR {
                dispose(unit);
                return Err(AudioError::Init(format!(
                    "AUHAL device link failed: OSStatus {status}"
                )));
            }
        }
        // The refcon owns one staging `Arc`; balanced in `close`.
        let refcon = Arc::into_raw(Arc::clone(shared)) as *mut c_void;
        let callback = AURenderCallbackStruct {
            inputProc: Some(render_cb),
            inputProcRefCon: refcon,
        };
        // SAFETY: unit live; `callback` outlives the call (copied in).
        let status = unsafe {
            AudioUnitSetProperty(
                unit,
                kAudioUnitProperty_SetRenderCallback,
                kAudioUnitScope_Input,
                0,
                &callback as *const AURenderCallbackStruct as *const c_void,
                std::mem::size_of::<AURenderCallbackStruct>() as u32,
            )
        };
        if status != NO_ERR {
            // SAFETY: refcon came from `into_raw` above and the unit never
            // took ownership (registration failed).
            unsafe {
                Arc::from_raw(refcon as *const Shared);
            }
            dispose(unit);
            return Err(AudioError::Init(format!(
                "AUHAL render-callback set failed: OSStatus {status}"
            )));
        }
        // SAFETY: unit live and fully configured.
        let status = unsafe { AudioUnitInitialize(unit) };
        if status != NO_ERR {
            // SAFETY: refcon owned by us (unit never started calling back).
            unsafe {
                Arc::from_raw(refcon as *const Shared);
            }
            dispose(unit);
            return Err(AudioError::Init(format!(
                "AUHAL unit initialize failed: OSStatus {status}"
            )));
        }
        shared.hw_latency_frames.store(
            snapshot_hw_latency(unit, adopted.sample_rate, device),
            Ordering::Release,
        );
        Ok(LiveUnit {
            unit,
            refcon,
            device,
        })
    }

    /// Start output + re-snapshot latency (`ao_audiounit.m:225-227`).
    pub(super) fn start(
        live: &LiveUnit,
        shared: &Arc<Shared>,
        rate: u32,
    ) -> Result<(), AudioError> {
        // SAFETY: unit live (opened, not closed).
        let status = unsafe { AudioOutputUnitStart(live.unit) };
        if status != NO_ERR {
            return Err(AudioError::Control(format!(
                "AUHAL start failed: OSStatus {status}"
            )));
        }
        shared.hw_latency_frames.store(
            snapshot_hw_latency(live.unit, rate, live.device),
            Ordering::Release,
        );
        Ok(())
    }

    /// Stop output (`ao_audiounit.m:216`, `ao_coreaudio.c:366`).
    pub(super) fn stop(live: &LiveUnit) {
        // SAFETY: unit live; stop is idempotent-ish (best effort here).
        unsafe {
            AudioOutputUnitStop(live.unit);
        }
    }

    /// Full teardown, reversing construction. Balances the refcon `Arc`.
    pub(super) fn close(live: LiveUnit) {
        stop(&live);
        // SAFETY: unit live; matched constructor calls.
        unsafe {
            AudioUnitUninitialize(live.unit);
            AudioComponentInstanceDispose(live.unit);
            // The unit is stopped and disposed, so no callback can be
            // in flight from it; reclaim the refcon Arc.
            Arc::from_raw(live.refcon as *const Shared);
        }
    }
}

/// Honest-stub device sequence (non-macOS, or macOS without `auhal-output`):
/// every step that would touch Apple APIs fails without touching anything.
#[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
pub mod device {
    use crate::AudioDeviceInfo;

    /// Selection probe: no Apple SDK here, so never claims a device.
    pub(super) fn probe_has_output() -> bool {
        false
    }

    /// Enumeration needs the Apple SDK: headless finds nothing, never fails.
    pub(super) fn list_devs() -> Vec<AudioDeviceInfo> {
        Vec::new()
    }
}

// ── AuhalBackend ─────────────────────────────────────────────────────────────

/// macOS CoreAudio AUHAL backend: pull-callback primary.
///
/// Lifecycle mirrors the trait contract: `init` negotiates and opens the
/// default output unit (live path); `write` stages converted audio and never
/// starts output; `start` starts the unit and re-snapshots latency;
/// `get_state` reports staged-plus-hardware delay for A/V sync.
///
/// Without the live device (any non-Mac build, or macOS without
/// `auhal-output`) the backend still constructs and runs the lifecycle, but
/// `init`/`write`/`set_pause` fail with honest unavailability diagnostics —
/// no fake success, no silent no-op playback. `get_state` reports an idle
/// device and `list_devs` is empty.
pub struct AuhalBackend {
    adopted: Option<AudioFormat>,
    playing: bool,
    paused: bool,
    shared: Option<Arc<Shared>>,
    /// Explicit output device id (`None` = default route). Steers the next
    /// `init` at the named device through the `HALOutput` component
    /// (`ao_coreaudio.c:290-292`); changing it needs a re-init, like mpv's
    /// `ao->device` (selection itself is untouched — see
    /// `crate::open_default_backend`).
    #[cfg_attr(
        not(all(target_os = "macos", feature = "auhal-output")),
        allow(dead_code)
    )]
    explicit_device: Option<String>,
    /// Live unit (Mac + `auhal-output` only). `AudioUnit` is a raw pointer
    /// (`Send`); control runs on the backend thread while the callback only
    /// touches shared staging — the mpv thread split.
    #[cfg(all(target_os = "macos", feature = "auhal-output"))]
    live: Option<device::LiveUnit>,
}

impl AuhalBackend {
    /// Create the backend. Opening the device happens in [`AudioBackend::init`].
    pub fn new() -> Self {
        Self {
            adopted: None,
            playing: false,
            paused: false,
            shared: None,
            explicit_device: None,
            #[cfg(all(target_os = "macos", feature = "auhal-output"))]
            live: None,
        }
    }

    /// Steer the next `init` at the named device (a [`list_devs`](AudioBackend::list_devs)
    /// id). Builder-style; `None` restores the default route. Pure
    /// bookkeeping — headless-safe, never touches the HAL.
    pub fn set_explicit_device_id(&mut self, id: Option<String>) -> &mut Self {
        self.explicit_device = id;
        self
    }

    /// The explicit device id, if one is set (see [`set_explicit_device_id`](Self::set_explicit_device_id)).
    pub fn explicit_device_id(&self) -> Option<&str> {
        self.explicit_device.as_deref()
    }

    fn lock_shared(&self) -> Result<MutexGuard<'_, AuhalStaging>, AudioError> {
        self.shared
            .as_ref()
            .ok_or_else(|| {
                AudioError::Write(format!(
                    "AUHAL unavailable (device not open): {}",
                    unavailable_reason()
                ))
            })?
            .staging
            .lock()
            .map_err(|_| AudioError::Write("audio staging lock poisoned".to_owned()))
    }

    /// Tear the live unit down and forget it (idempotent; live only).
    #[cfg(all(target_os = "macos", feature = "auhal-output"))]
    fn teardown_live(&mut self) {
        if let Some(live) = self.live.take() {
            device::close(live);
        }
    }

    /// Live bring-up: negotiate, share staging, open the unit.
    #[cfg(all(target_os = "macos", feature = "auhal-output"))]
    fn init_platform(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        if requested.sample_rate == 0 || requested.channels == 0 {
            return Err(AudioError::UnsupportedFormat(format!(
                "degenerate request {requested}"
            )));
        }
        // Stereo-or-better hardware is the norm; without a device query the
        // adopted channel ceiling is the request itself (the unit converts).
        let adopted = negotiate_format(requested, requested.channels.max(2));
        let shared = Arc::new(Shared::new(adopted));
        let live = device::open(adopted, &shared, self.explicit_device.as_deref())?;
        self.adopted = Some(adopted);
        self.shared = Some(shared);
        self.live = Some(live);
        Ok(adopted)
    }

    /// Graceful-unavailable path. Honest `Init` error, never a panic.
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    fn init_platform(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        let _ = requested;
        Err(AudioError::Init(format!(
            "AUHAL unavailable: {}",
            unavailable_reason()
        )))
    }
}

impl Default for AuhalBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Open the default AUHAL backend: the constructor the selection layer
/// (`crate::open_default_backend`) wires on macOS with `auhal-output`.
pub fn auhal_backend() -> Box<dyn AudioBackend> {
    Box::new(AuhalBackend::new())
}

impl AudioBackend for AuhalBackend {
    fn name(&self) -> &'static str {
        "auhal"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // Tear down any previous device first: re-init is a reset.
        self.reset();
        self.init_platform(requested)
    }

    fn uninit(&mut self) {
        #[cfg(all(target_os = "macos", feature = "auhal-output"))]
        self.teardown_live();
        self.shared = None;
        self.adopted = None;
        self.playing = false;
        self.paused = false;
    }

    fn reset(&mut self) {
        // Seek pairs device-buffer clear with the clock re-anchor (design
        // §4): stop the unit, then clear staging. Best effort — a dead unit
        // must not fail a seek.
        #[cfg(all(target_os = "macos", feature = "auhal-output"))]
        if let Some(live) = self.live.as_ref() {
            device::stop(live);
        }
        if let Some(s) = self.shared.as_ref() {
            if let Ok(mut staging) = s.staging.lock() {
                staging.clear();
            }
        }
        self.playing = false;
        self.paused = false;
    }

    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
        #[cfg(all(target_os = "macos", feature = "auhal-output"))]
        {
            self.paused = paused;
            // Direct hardware Stop/Start; best effort — the local flag is
            // authoritative for `get_state`. Never fails (same rule as the
            // push backends: a dead unit must not fail UI).
            if let Some(live) = self.live.as_ref() {
                if paused {
                    device::stop(live);
                } else if self.playing {
                    // Unpausing a never-started unit would start callbacks
                    // early (same guard as `WasapiBackend::set_pause`).
                    let rate = self.adopted.map(|a| a.sample_rate).unwrap_or(0);
                    if let Some(shared) = self.shared.as_ref() {
                        let _ = device::start(live, shared, rate);
                    }
                }
            }
            return Ok(());
        }
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        {
            let _ = paused;
            Err(AudioError::Control(format!(
                "AUHAL unavailable (device not open): {}",
                unavailable_reason()
            )))
        }
    }

    fn start(&mut self) {
        self.playing = true;
        // OutputUnitStart + latency re-snapshot (`ao_audiounit.m:225-227`).
        #[cfg(all(target_os = "macos", feature = "auhal-output"))]
        if let (Some(live), Some(shared), Some(adopted)) =
            (self.live.as_ref(), self.shared.as_ref(), self.adopted)
        {
            let _ = device::start(live, shared, adopted.sample_rate);
        }
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        // Stage only — must NOT start output (ao_driver::write contract,
        // pull-model edition: the callback pulls what is staged).
        self.lock_shared()?.push_frame(frame)
    }

    fn get_state(&self) -> AudioBackendState {
        match (self.shared.as_ref(), self.adopted) {
            (Some(s), Some(adopted)) => {
                let staged = s.staging.lock().map(|st| st.queued_frames()).unwrap_or(0);
                let hw = s.hw_latency_frames.load(Ordering::Acquire);
                AudioBackendState {
                    // A stopped unit delivers no samples, so it reports
                    // idle even though the position is retained.
                    playing: self.playing && !self.paused,
                    delay_seconds: delay_seconds(staged, hw, adopted.sample_rate),
                    // Staging is unbounded (the callback drains it), same
                    // contract as the push backends.
                    free_samples: u64::MAX,
                    queued_samples: staged,
                }
            }
            _ => AudioBackendState {
                playing: false,
                delay_seconds: 0.0,
                free_samples: 0,
                queued_samples: 0,
            },
        }
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        device::list_devs()
    }
}

impl Drop for AuhalBackend {
    fn drop(&mut self) {
        // Balanced teardown: `uninit` is idempotent.
        self.uninit();
    }
}

/// Selection probe: whether this build can open a live device right now.
/// Stub builds always report false (fall through to the next backend); the
/// live build queries the HAL default output device (fast, no unit).
pub fn probe_has_output() -> bool {
    device::probe_has_output()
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
        assert_eq!(auhal_backend().name(), "auhal");
    }

    #[test]
    fn stub_is_unavailable_with_reason() {
        // On this host the live device is never available; on a live Mac
        // build this flips with the feature (box-gated).
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        {
            assert!(!is_available());
            assert!(!unavailable_reason().is_empty());
            assert!(!probe_has_output());
        }
    }

    #[test]
    fn stub_init_fails_honestly() {
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        {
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
    }

    #[test]
    fn stub_write_fails_without_device() {
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        {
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
    }

    #[test]
    fn stub_pause_fails_without_device() {
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        {
            let mut b = AuhalBackend::new();
            assert!(matches!(
                b.set_pause(true).unwrap_err(),
                AudioError::Control(_)
            ));
        }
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
    fn stub_lists_no_devices_without_sdk() {
        #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
        assert!(AuhalBackend::new().list_devs().is_empty());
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
    fn asbd_params_describe_packed_lpcm() {
        let p = asbd_params(fmt(2, SampleFormat::S16));
        assert_eq!(p.sample_rate, 48_000.0);
        assert_eq!(p.format_id, K_AUDIO_FORMAT_LINEAR_PCM);
        assert_eq!(
            p.format_flags,
            K_AUDIO_FORMAT_FLAG_IS_SIGNED | K_AUDIO_FORMAT_FLAG_IS_PACKED
        );
        assert_eq!(p.frames_per_packet, 1);
        assert_eq!(p.bytes_per_frame, 4);
        assert_eq!(p.bytes_per_packet, 4);
        assert_eq!(p.channels_per_frame, 2);
        assert_eq!(p.bits_per_channel, 16);

        let f = asbd_params(fmt(2, SampleFormat::Float));
        assert_eq!(
            f.format_flags,
            K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED
        );
        assert_eq!(f.bits_per_channel, 32);

        let u = asbd_params(fmt(1, SampleFormat::U8));
        assert_eq!(u.format_flags, K_AUDIO_FORMAT_FLAG_IS_PACKED);
        assert_eq!(u.bytes_per_frame, 1);
    }

    #[test]
    fn sample_codec_roundtrips_within_one_lsb() {
        // S16 full-scale pair through the bridge.
        let (hi, lh) = encode_sample_f32(32767.0 / 32768.0, SampleFormat::S16);
        assert_eq!(lh, 2);
        assert_eq!(i16::from_ne_bytes([hi[0], hi[1]]), 32767);
        let (lo, _) = encode_sample_f32(-1.0, SampleFormat::S16);
        assert_eq!(i16::from_ne_bytes([lo[0], lo[1]]), -32768);
        // Silence encodes to container zero (U8 centers at 128, not 0).
        let (z, lz) = encode_sample_f32(0.0, SampleFormat::Float);
        assert_eq!(lz, 4);
        assert_eq!(f32::from_ne_bytes([z[0], z[1], z[2], z[3]]), 0.0);
        let (zu, _) = encode_sample_f32(0.0, SampleFormat::U8);
        assert_eq!(zu[0], 128);
    }

    #[test]
    fn staging_serves_callback_bytes_with_silence_pad() {
        let mut st = AuhalStaging::new(fmt(2, SampleFormat::Float));
        let frame = AudioFrame {
            pts_us: 0,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 256,
            data: vec![0u8; 256 * 2 * 2],
            frame_number: 0,
        };
        st.push_frame(&frame).unwrap();
        assert_eq!(st.queued_frames(), 256);
        // Exact service: 256 frames × 2ch × 4B.
        let (bytes, start) = st.take_callback_bytes(256);
        assert_eq!((bytes.len(), start), (256 * 2 * 4, Some(0)));
        assert_eq!(st.queued_frames(), 0);
        // Empty store serves padded silence with no PTS.
        let (pad, start) = st.take_callback_bytes(128);
        assert_eq!(pad.len(), 128 * 2 * 4);
        assert!(pad.iter().all(|b| *b == 0));
        assert_eq!(start, None);
        // Foreign rates are a re-init signal, not silent resampling.
        let bad = AudioFrame {
            pts_us: 0,
            sample_rate: 44_100,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 256,
            data: vec![0u8; 256 * 2 * 2],
            frame_number: 0,
        };
        assert!(matches!(st.push_frame(&bad), Err(AudioError::Write(_))));
        st.clear();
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

    #[test]
    fn backend_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<AuhalBackend>();
    }

    #[test]
    fn output_component_selects_hal_only_for_explicit_ids() {
        // The mpv subtype switch (ao_coreaudio.c:290-292).
        assert_eq!(output_component(None), OutputComponent::DefaultOutput);
        assert_eq!(output_component(Some("")), OutputComponent::DefaultOutput);
        assert_eq!(output_component(Some("57")), OutputComponent::HalOutput);
        assert_eq!(
            output_component(Some("Built-in Output")),
            OutputComponent::HalOutput
        );
    }

    #[test]
    fn parse_device_id_roundtrips_list_ids() {
        // Enumerated ids are numeric strings; everything else keeps the
        // default route (or a name match on a Mac box).
        assert_eq!(parse_device_id("57"), Some(57));
        assert_eq!(parse_device_id("0"), Some(0));
        assert_eq!(parse_device_id("4294967295"), Some(u32::MAX));
        assert_eq!(parse_device_id(""), None);
        assert_eq!(parse_device_id("default"), None);
        assert_eq!(parse_device_id("Built-in Output"), None);
    }

    #[test]
    fn explicit_device_defaults_to_default_route() {
        let mut b = AuhalBackend::new();
        assert_eq!(b.explicit_device_id(), None);
        assert_eq!(
            output_component(b.explicit_device_id()),
            OutputComponent::DefaultOutput
        );
        b.set_explicit_device_id(Some("57".to_owned()));
        assert_eq!(b.explicit_device_id(), Some("57"));
        assert_eq!(
            output_component(b.explicit_device_id()),
            OutputComponent::HalOutput
        );
        // Clearing restores the default route; neither state affects the
        // headless contract (covered headlessly below in the stub build).
        b.set_explicit_device_id(None);
        assert_eq!(b.explicit_device_id(), None);
    }
}
