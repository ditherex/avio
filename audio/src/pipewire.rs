//! Native Linux audio backend: PipeWire.
//!
//! Primary Linux backend per `docs/08-audio-design.md` §3. The oracle is mpv
//! (`../mpv/audio/out/ao_pipewire.c`); the binding is the `pipewire` crate
//! (pipewire-rs, 0.10.x, MIT) behind the `pipewire-output` cargo feature
//! (default OFF), over the exact C API mpv uses.
//!
//! # mpv shape (`audio/out/ao_pipewire.c`)
//!
//! * **Format pod** (`init`, `ao_pipewire.c:566-681`): the native sample type
//!   maps through `af_fmt_to_pw` (`ao_pipewire.c:96`) and channel positions
//!   through `mp_speaker_id_to_spa` (`ao_pipewire.c:127`); the pod is built
//!   with `spa_format_audio_raw_build` and connected with
//!   `AUTOCONNECT | INACTIVE | MAP_BUFFERS | RT_PROCESS` over a
//!   `pw_thread_loop` (`pipewire_init_boilerplate`, `ao_pipewire.c:494`).
//! * **Init handshake** (`on_param_changed`, `ao_pipewire.c:216-251`): the
//!   `SPA_PARAM_Latency` event flips `init_state` to `INIT_STATE_SUCCESS`
//!   (`ao_pipewire.c:228`); `wait_for_init_done` (`ao_pipewire.c:545`) blocks
//!   `init` until that signal (50 ms hang cap).
//! * **Feed is pull, not push** (`on_process`, `ao_pipewire.c:167-214`): the
//!   graph dequeues a `pw_buffer` and the driver fills it via `ao_read_data`,
//!   tagging an `end_time` from `pw_stream_get_time_n` (`delay` + `queued` +
//!   `buffered`). Our [`AudioBackend`] trait is push-model, so `write` stages
//!   into a push→pull bridge ([`PipewireStaging`]) drained by the realtime
//!   callback, the same role `OutputPipeline` plays in the interim cpal
//!   backend. Underrun pads with silence, as in mpv.
//! * **Delay** (`ao_pipewire.c:190-202`): `delay` ticks scaled by the stream
//!   rate plus `queued` bytes over the stride plus `buffered` frames. v1
//!   ports the `delay` + `queued` terms ([`delay_seconds`]); the `buffered`
//!   resampler term needs the crate's `v0_3_50` feature and is follow-up work.
//! * **Pause/reset** (`ao_pipewire.c:683-708`): `reset` deactivates and
//!   flushes; `set_pause`/`start` toggle `pw_stream_set_active`.
//! * **Device list**: registry sink enumeration (`is_sink_node`,
//!   `ao_pipewire.c:351-364`, plus `for_each_sink` + `add_device_to_list`,
//!   `ao_pipewire.c:402-453` + `773-784`, surfaced through `list_devs`,
//!   `ao_pipewire.c:882-888`). The filter and descriptor halves
//!   ([`is_sink_node`], [`sink_device_info`]) are pure and headless-tested;
//!   the live walk needs a daemon and is box-gated. The default route stays
//!   first so selection order never changes. An explicit target object
//!   ([`PipewireBackend::set_target_object`], `PW_KEY_TARGET_OBJECT`,
//!   `ao_pipewire.c:580`) steers `init` at a named sink; `None` keeps the
//!   default route.
//!
//! # Platform split
//!
//! Everything except the `live` module is platform-independent and
//! headless-testable: SPA format mapping on synthetic inputs, negotiation,
//! stride/buffer math, delay math, staging conversion, channel positions, and
//! the lifecycle (which degrades gracefully without the feature or without a
//! daemon: `init` returns [`AudioError::Init`], `list_devs` is empty — never
//! a panic, never a hang). The `live` module (feature-gated, needs system
//! `libpipewire-0.3` at build and a daemon at runtime) owns every pipewire-rs
//! object on a worker thread, mirroring `wasapi.rs`: pipewire-rs handles are
//! `!Send`, so only the command sender + join handle cross the thread
//! boundary, which is what keeps this backend `Send`.
//!
//! # Box needs (PipeWire machine with audible output)
//!
//! * Audible proof: play a known tone/file, confirm sound + no underrun spam.
//! * Delay proof: compare `get_state` delay against `pw_stream_get_time_n`
//!   while feeding; must track within one graph quantum.
//! * `cargo check -p engine-audio --features pipewire-output` must be green
//!   there (it cannot compile on hosts without `libpipewire-0.3`).
//!
//! [`AudioBackend`]: crate::AudioBackend

use std::collections::VecDeque;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use engine_decode::AudioFrame;

use crate::{
    AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat, SampleFormat,
};

// ── SPA format mapping (pure; mirrors af_fmt_to_pw, ao_pipewire.c:96) ────────

/// PipeWire raw-audio sample type, mirroring `enum spa_audio_format`
/// (`af_fmt_to_pw`, `ao_pipewire.c:96-125`). The live module resolves each
/// variant to the `libspa` constant of the same meaning; `F32`/`F64` pick the
/// little/big-endian constant for the host (libspa 0.10 exposes no
/// endian-agnostic float alias).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaPcmFormat {
    /// `SPA_AUDIO_FORMAT_U8`.
    U8,
    /// `SPA_AUDIO_FORMAT_S16` (native-endian alias).
    S16,
    /// `SPA_AUDIO_FORMAT_S32` (native-endian alias).
    S32,
    /// `SPA_AUDIO_FORMAT_F32_{LE,BE}` by host endianness.
    F32,
    /// `SPA_AUDIO_FORMAT_F64_{LE,BE}` by host endianness.
    F64,
    /// `SPA_AUDIO_FORMAT_U8P`.
    U8P,
    /// `SPA_AUDIO_FORMAT_S16P`.
    S16P,
    /// `SPA_AUDIO_FORMAT_S32P`.
    S32P,
    /// `SPA_AUDIO_FORMAT_F32P`.
    F32P,
    /// `SPA_AUDIO_FORMAT_F64P`.
    F64P,
}

/// Map an engine sample format to the SPA raw-audio type mpv would negotiate
/// (`af_fmt_to_pw`). Every engine format maps: the graph converts, and planar
/// stays planar (`num_planes = channels`, `ao_pipewire.c:630-636`).
pub fn spa_pcm_format(format: SampleFormat) -> SpaPcmFormat {
    match format {
        SampleFormat::U8 => SpaPcmFormat::U8,
        SampleFormat::S16 => SpaPcmFormat::S16,
        SampleFormat::S32 => SpaPcmFormat::S32,
        SampleFormat::Float => SpaPcmFormat::F32,
        SampleFormat::Double => SpaPcmFormat::F64,
        SampleFormat::U8Planar => SpaPcmFormat::U8P,
        SampleFormat::S16Planar => SpaPcmFormat::S16P,
        SampleFormat::S32Planar => SpaPcmFormat::S32P,
        SampleFormat::FloatPlanar => SpaPcmFormat::F32P,
        SampleFormat::DoublePlanar => SpaPcmFormat::F64P,
    }
}

// ── Negotiation (pure; models the init fallback echo) ───────────────────────

/// Adopt the stream format for `requested`.
///
/// PipeWire performs no client-side resampling of its own: the pod carries
/// the source rate and channel count and the graph adapts, so negotiation
/// adopts the request wholesale once its sample type maps (which is always —
/// see [`spa_pcm_format`]). Degenerate requests (0 Hz, 0 channels) fail with
/// [`AudioError::UnsupportedFormat`], matching the mpv "unhandled format"
/// early-out (`ao_pipewire.c:615-624`).
pub fn negotiate_format(requested: AudioFormat) -> Result<AudioFormat, AudioError> {
    if requested.sample_rate == 0 {
        return Err(AudioError::UnsupportedFormat(
            "0 Hz audio requested".to_owned(),
        ));
    }
    if requested.channels == 0 {
        return Err(AudioError::UnsupportedFormat(
            "0-channel audio requested".to_owned(),
        ));
    }
    let _ = spa_pcm_format(requested.format);
    Ok(requested)
}

/// Planes for an adopted format (`ao_pipewire.c:630-636`): planar formats use
/// one plane per channel, packed formats a single plane.
pub fn plane_count(channels: u32, format: SampleFormat) -> u32 {
    if format.is_planar() {
        channels
    } else {
        1
    }
}

/// Stride in bytes: packed = channels × bytes-per-sample, planar =
/// bytes-per-sample (`ao_pipewire.c:630-636` sets `sstride` per plane).
pub fn stride_bytes(channels: u32, format: SampleFormat) -> u64 {
    if format.is_planar() {
        format.bytes_per_sample() as u64
    } else {
        channels as u64 * format.bytes_per_sample() as u64
    }
}

/// `ParamBuffers` size term: `device_buffer × sstride` (`on_param_changed`,
/// `ao_pipewire.c:236`). v1 lets the server pick buffers (no
/// `update_params` call); this math sizes the staging high-water mark and is
/// the exact value a future `ParamBuffers` answer carries.
pub fn buffer_bytes(device_buffer_frames: u32, stride: u64) -> u64 {
    device_buffer_frames as u64 * stride
}

// ── Channel positions (pure; mirrors mp_speaker_id_to_spa) ──────────────────

/// SPA channel position tag, mirroring `enum spa_audio_channel` as used by
/// `mp_speaker_id_to_spa` (`ao_pipewire.c:127-165`). The live module resolves
/// each variant to the `SPA_AUDIO_CHANNEL_*` constant of the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaChannel {
    /// `SPA_AUDIO_CHANNEL_UNKNOWN` (also the >8-channel fallback, as in mpv).
    Unknown,
    /// `SPA_AUDIO_CHANNEL_MONO`.
    Mono,
    /// `SPA_AUDIO_CHANNEL_FL`.
    FrontLeft,
    /// `SPA_AUDIO_CHANNEL_FR`.
    FrontRight,
    /// `SPA_AUDIO_CHANNEL_FC`.
    FrontCenter,
    /// `SPA_AUDIO_CHANNEL_LFE`.
    Lfe,
    /// `SPA_AUDIO_CHANNEL_RL` (mpv maps back-left to rear-left).
    RearLeft,
    /// `SPA_AUDIO_CHANNEL_RR`.
    RearRight,
    /// `SPA_AUDIO_CHANNEL_FLC`.
    FrontLeftCenter,
    /// `SPA_AUDIO_CHANNEL_FRC`.
    FrontRightCenter,
    /// `SPA_AUDIO_CHANNEL_RC`.
    RearCenter,
    /// `SPA_AUDIO_CHANNEL_SL`.
    SideLeft,
    /// `SPA_AUDIO_CHANNEL_SR`.
    SideRight,
}

/// Speaker positions for `channels`, in mpv's layout order (stereo, 5.1, 7.1,
/// then unknown — `ao_pipewire.c:620-628` fills `audio_info.position` in
/// channel order). Layouts past 7.1 tag every position unknown, exactly like
/// mpv's `default:` arm warning and falling through to
/// `SPA_AUDIO_CHANNEL_UNKNOWN`.
pub fn channel_positions(channels: u32) -> Vec<SpaChannel> {
    use SpaChannel::*;
    match channels {
        0 => Vec::new(),
        1 => vec![Mono],
        2 => vec![FrontLeft, FrontRight],
        6 => vec![FrontLeft, FrontRight, FrontCenter, Lfe, RearLeft, RearRight],
        8 => vec![
            FrontLeft,
            FrontRight,
            FrontCenter,
            Lfe,
            RearLeft,
            RearRight,
            SideLeft,
            SideRight,
        ],
        n => vec![Unknown; n as usize],
    }
}

// ── Delay math (pure; ports the on_process end_time terms) ───────────────────

/// Device delay in seconds from one `pw_stream_get_time_n` sample: `delay`
/// ticks scaled by the stream rate plus `queued` bytes over the stride
/// (`ao_pipewire.c:190-202`).
///
/// * `delay_ticks` may be negative (mpv notes it can be); it clamps at zero.
/// * A zero `rate_denom` (mpv substitutes the sample rate there,
///   `ao_pipewire.c:187-189`) or a zero stride/rate yields the surviving
///   term, or zero when nothing is usable.
/// * The `buffered` resampler term needs the crate's `v0_3_50` feature and is
///   follow-up work; it is zero whenever the graph runs at the stream rate,
///   which the negotiated pod requests.
pub fn delay_seconds(
    delay_ticks: i64,
    rate_num: u32,
    rate_denom: u32,
    queued_bytes: u64,
    bytes_per_frame: u64,
    sample_rate: u32,
) -> f64 {
    let device = if rate_denom == 0 {
        0.0
    } else {
        delay_ticks.max(0) as f64 * rate_num as f64 / rate_denom as f64
    };
    let queued = if sample_rate == 0 || bytes_per_frame == 0 {
        0.0
    } else {
        queued_bytes as f64 / bytes_per_frame as f64 / sample_rate as f64
    };
    device + queued
}

// ── Sample conversion + staging (pure; the push→pull bridge) ────────────────

/// Decode one native-endian sample to `f32`. Same layout contract as
/// `wasapi.rs` (packed = interleaved, planar = plane-concatenated,
/// short-data tail = silence); duplicated locally so the `pipewire-output`
/// feature stays independent of every other backend feature.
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

/// Encode one `f32` sample to the adopted container bytes (inverse of
/// [`decode_sample`); the pull callback fills device memory in the adopted
/// format, packed when the pod is packed, planar per plane otherwise.
fn encode_sample(value: f32, fmt: SampleFormat, out: &mut [u8]) {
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
/// downmix, else copy-then-silence/drop. Same naive interim as `wasapi.rs`.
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

/// Push→pull bridge: `write` stages converted frames here; the realtime
/// `on_process` callback drains them into `pw_buffer` memory. Staging is
/// adopted-format bytes (interleaved when the pod is packed, concatenated
/// planes otherwise), so the callback memcpys without converting.
#[derive(Debug)]
struct PipewireStaging {
    adopted: AudioFormat,
    queue: VecDeque<u8>,
}

impl PipewireStaging {
    // Live use is worker bring-up; headless use is unit tests (same rule as
    // the staging helpers in `wasapi.rs`).
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    fn new(adopted: AudioFormat) -> Self {
        Self {
            adopted,
            queue: VecDeque::new(),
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
        let bps = self.adopted.format.bytes_per_sample() as usize;
        let mut sample = vec![0u8; bps];
        if self.adopted.format.is_planar() {
            for plane in &mixed {
                for v in plane {
                    encode_sample(*v, self.adopted.format, &mut sample);
                    self.queue.extend(sample.iter());
                }
            }
        } else {
            for i in 0..mixed[0].len() {
                for ch in &mixed {
                    encode_sample(ch[i], self.adopted.format, &mut sample);
                    self.queue.extend(sample.iter());
                }
            }
        }
        Ok(())
    }

    /// Pop up to `bytes` staged bytes. Shortfall is the underrun count the
    /// caller pads with silence (mpv emits silence past the queued region).
    // Live use is the realtime callback; headless use is unit tests, so
    // allow the headless-normal-build dead-code lint explicitly (same rule
    // as the staging helpers in `wasapi.rs`).
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    fn drain_bytes(&mut self, bytes: usize) -> (Vec<u8>, usize) {
        let have = self.queue.len().min(bytes);
        let mut out = Vec::with_capacity(bytes);
        for _ in 0..have {
            out.push(self.queue.pop_front().expect("have bytes"));
        }
        (out, bytes - have)
    }

    fn queued_frames(&self) -> u64 {
        let bpf = self.adopted.bytes_per_frame() as usize;
        if bpf == 0 {
            0
        } else {
            self.queue.len() as u64 / bpf as u64
        }
    }

    fn clear(&mut self) {
        self.queue.clear();
    }
}

// ── Daemon probe (pure std; headless-safe, never hangs) ─────────────────────

/// Path of the PipeWire daemon socket to probe: `$PIPEWIRE_REMOTE` wins when
/// absolute, else `$XDG_RUNTIME_DIR/pipewire-0`, else
/// `/run/user/<uid>/pipewire-0`. Mirrors how the daemon name resolves
/// (`PW_KEY_REMOTE_NAME`, `ao_pipewire.c` context connect).
pub fn daemon_socket_path() -> std::path::PathBuf {
    if let Ok(remote) = std::env::var("PIPEWIRE_REMOTE") {
        let p = std::path::PathBuf::from(&remote);
        if p.is_absolute() {
            return p;
        }
    }
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
        #[cfg(unix)]
        {
            format!("/run/user/{}", libc_uid())
        }
        #[cfg(not(unix))]
        {
            "/tmp".to_owned()
        }
    });
    std::path::PathBuf::from(run).join("pipewire-0")
}

#[cfg(unix)]
fn libc_uid() -> u32 {
    unsafe { libc_getuid() }
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Whether a PipeWire daemon socket exists. A cheap presence check for backend
/// selection: no connection attempt, no waits, so headless probing never
/// hangs. Socket-present-but-dead still fails honestly later at `init`.
pub fn probe_has_server() -> bool {
    daemon_socket_path().exists()
}

// ── Registry enumeration (pure; ports is_sink_node + add_device_to_list) ────

/// Registry interface string mpv matches for sink nodes
/// (`PW_TYPE_INTERFACE_Node`, `ao_pipewire.c:353`).
const REGISTRY_NODE_TYPE: &str = "PipeWire:Interface:Node";
/// Media class mpv matches for sinks (`is_sink_node`, `ao_pipewire.c:359-360`).
const MEDIA_CLASS_AUDIO_SINK: &str = "Audio/Sink";

/// Whether a registry global is an audio sink, porting `is_sink_node`
/// (`ao_pipewire.c:351-364`): the interface must be a `Node` and its media
/// class exactly `Audio/Sink`. Sources, filters, and class-less globals are
/// not sinks. The live walk feeds each global's type string plus its
/// `media.class` property here; anything else never reaches the device list.
pub fn is_sink_node(interface_type: &str, media_class: Option<&str>) -> bool {
    interface_type == REGISTRY_NODE_TYPE && media_class == Some(MEDIA_CLASS_AUDIO_SINK)
}

/// Describe one enumerated sink as a device entry, porting
/// `add_device_to_list` (`ao_pipewire.c:773-784`): the node name is both the
/// id (it is what `init` passes back as `PW_KEY_TARGET_OBJECT`) and the
/// fallback display name; the node description replaces the display name
/// when present. A nameless global yields no entry (mpv returns early too).
/// Enumerated sinks are never the default route — the default entry stays
/// first in [`PipewireBackend::list_devs`], so selection order never changes.
pub fn sink_device_info(
    node_name: Option<&str>,
    node_description: Option<&str>,
) -> Option<AudioDeviceInfo> {
    let name = node_name?;
    Some(AudioDeviceInfo {
        id: name.to_owned(),
        name: node_description.unwrap_or(name).to_owned(),
        is_default: false,
    })
}

// ── Shared worker state (Send; crosses the thread boundary) ─────────────────

/// Bring-up state, mirroring mpv's `enum init_state` (`ao_pipewire.c:53-57`).
// Live use is the worker handshake; headless use is nothing yet.
#[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitState {
    Pending,
    Success,
    Error,
}

/// Last `pw_stream_get_time_n` sample, refreshed by the worker (every process
/// call — `time()` is RT-safe — plus a 250 ms poll so quiet stretches stay
/// fresh for delay math).
#[derive(Debug, Clone, Copy, Default)]
struct TimeSample {
    delay_ticks: i64,
    rate_num: u32,
    rate_denom: u32,
    queued_bytes: u64,
}

/// State shared between the backend handle and the worker: staged audio plus
/// the init handshake plus the cached time sample. All plain `Send` values.
struct Shared {
    staging: Mutex<PipewireStaging>,
    time: Mutex<TimeSample>,
    // Live use is the worker init handshake.
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    init: Mutex<InitState>,
    // Live use is the worker init handshake.
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    ready: Condvar,
    // Live use is the underrun counter in the realtime callback; allow the
    // headless-normal-build lint explicitly (same rule as `wasapi.rs`).
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    underruns: AtomicU64,
}

impl Shared {
    // Live use is worker bring-up; headless use is unit tests.
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    fn new(adopted: AudioFormat) -> Self {
        Self {
            staging: Mutex::new(PipewireStaging::new(adopted)),
            time: Mutex::new(TimeSample::default()),
            init: Mutex::new(InitState::Pending),
            ready: Condvar::new(),
            underruns: AtomicU64::new(0),
        }
    }

    fn lock_staging(&self) -> Result<MutexGuard<'_, PipewireStaging>, AudioError> {
        self.staging
            .lock()
            .map_err(|_| AudioError::Write("audio staging lock poisoned".to_owned()))
    }
}

// ── Live worker (feature-gated; box-gated validation) ───────────────────────

#[cfg(feature = "pipewire-output")]
mod live {
    //! PipeWire bring-up on a worker thread. Every pipewire-rs object lives
    //! and dies here; the backend handle only holds the command sender, the
    //! join handle, and the shared [`Shared`](super::Shared).

    use std::sync::atomic::Ordering;
    use std::sync::{mpsc, Arc};

    use pipewire as pw;
    use pw::spa::pod::Pod;

    use super::{channel_positions, negotiate_format, AudioError, AudioFormat, Shared};
    use crate::{AudioDeviceInfo, SampleFormat};

    /// Commands from the backend handle to the worker (all `Send`).
    pub(super) enum WorkerCmd {
        /// `pw_stream_set_active(true)` (mpv `start`).
        Start,
        /// `pw_stream_set_active(!paused)` (mpv `set_pause`).
        SetPause(bool),
        /// `pw_stream_set_active(false)` + `pw_stream_flush` (mpv `reset`);
        /// staging clears synchronously on the caller side.
        Reset,
        /// Deactivate, tear down stream + loop, exit.
        Shutdown,
    }

    /// Bring-up handshake from the worker: the adopted format plus the shared
    /// staging the realtime callback drains. Both are `Send`.
    pub(super) struct WorkerReady {
        pub(super) result: Result<(AudioFormat, Arc<Shared>), AudioError>,
    }

    pub(super) struct WorkerCtl {
        pub(super) tx: mpsc::Sender<WorkerCmd>,
        pub(super) join: std::thread::JoinHandle<()>,
    }

    /// Init handshake cap, mirroring `wait_for_init_done` (`ao_pipewire.c:545`
    /// waits 50 ms once). Five seconds bounds pathologically slow graphs;
    /// expiry fails honestly instead of hanging selection or first feed.
    const INIT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    /// Worker poll slice: bounds shutdown latency and keeps the time sample
    /// fresh on quiet stretches (same role as `FEED_WAIT_MS` in `wasapi.rs`).
    const POLL_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

    fn spa_format(fmt: SampleFormat) -> pw::spa::param::audio::AudioFormat {
        use pw::spa::param::audio::AudioFormat as F;
        match super::spa_pcm_format(fmt) {
            super::SpaPcmFormat::U8 => F::U8,
            super::SpaPcmFormat::S16 => F::S16,
            super::SpaPcmFormat::S32 => F::S32,
            #[cfg(target_endian = "little")]
            super::SpaPcmFormat::F32 => F::F32LE,
            #[cfg(target_endian = "big")]
            super::SpaPcmFormat::F32 => F::F32BE,
            #[cfg(target_endian = "little")]
            super::SpaPcmFormat::F64 => F::F64LE,
            #[cfg(target_endian = "big")]
            super::SpaPcmFormat::F64 => F::F64BE,
            super::SpaPcmFormat::U8P => F::U8P,
            super::SpaPcmFormat::S16P => F::S16P,
            super::SpaPcmFormat::S32P => F::S32P,
            super::SpaPcmFormat::F32P => F::F32P,
            super::SpaPcmFormat::F64P => F::F64P,
        }
    }

    fn spa_channel(ch: super::SpaChannel) -> u32 {
        use pw::spa::sys;
        match ch {
            super::SpaChannel::Unknown => sys::SPA_AUDIO_CHANNEL_UNKNOWN,
            super::SpaChannel::Mono => sys::SPA_AUDIO_CHANNEL_MONO,
            super::SpaChannel::FrontLeft => sys::SPA_AUDIO_CHANNEL_FL,
            super::SpaChannel::FrontRight => sys::SPA_AUDIO_CHANNEL_FR,
            super::SpaChannel::FrontCenter => sys::SPA_AUDIO_CHANNEL_FC,
            super::SpaChannel::Lfe => sys::SPA_AUDIO_CHANNEL_LFE,
            super::SpaChannel::RearLeft => sys::SPA_AUDIO_CHANNEL_RL,
            super::SpaChannel::RearRight => sys::SPA_AUDIO_CHANNEL_RR,
            super::SpaChannel::FrontLeftCenter => sys::SPA_AUDIO_CHANNEL_FLC,
            super::SpaChannel::FrontRightCenter => sys::SPA_AUDIO_CHANNEL_FRC,
            super::SpaChannel::RearCenter => sys::SPA_AUDIO_CHANNEL_RC,
            super::SpaChannel::SideLeft => sys::SPA_AUDIO_CHANNEL_SL,
            super::SpaChannel::SideRight => sys::SPA_AUDIO_CHANNEL_SR,
        }
    }

    /// Build the raw-audio format pod (`spa_format_audio_raw_build`,
    /// `ao_pipewire.c:600-628`), following the crate's `tone.rs` example:
    /// `AudioInfoRaw` → `Object(SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat)`
    /// → serialized bytes → `Pod::from_bytes`.
    fn format_pod(adopted: AudioFormat, out: &mut Vec<u8>) -> Result<(), AudioError> {
        use pw::spa::pod::serialize::PodSerializer;
        use pw::spa::pod::{Object, Value};
        let mut info = pw::spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa_format(adopted.format));
        info.set_rate(adopted.sample_rate);
        info.set_channels(adopted.channels);
        let mut position =
            [pw::spa::sys::SPA_AUDIO_CHANNEL_UNKNOWN; pw::spa::param::audio::MAX_CHANNELS];
        for (i, ch) in channel_positions(adopted.channels).iter().enumerate() {
            position[i] = spa_channel(*ch);
        }
        info.set_position(position);
        let values: Vec<u8> = PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &Value::Object(Object {
                type_: pw::spa::sys::SPA_TYPE_OBJECT_Format,
                id: pw::spa::sys::SPA_PARAM_EnumFormat,
                properties: info.into(),
            }),
        )
        .map_err(|e| AudioError::Init(format!("PipeWire format pod build failed: {e}")))?
        .0
        .into_inner();
        out.extend_from_slice(&values);
        Ok(())
    }

    /// Copy the current time sample into shared state (`time()` is RT-safe,
    /// so the process callback refreshes it every graph cycle).
    fn refresh_time(stream: &pw::stream::Stream, shared: &Arc<Shared>) {
        let sample = match stream.time() {
            Ok(t) => super::TimeSample {
                delay_ticks: t.delay(),
                rate_num: t.rate().num,
                rate_denom: t.rate().denom,
                queued_bytes: t.queued(),
            },
            Err(_) => return,
        };
        if let Ok(mut slot) = shared.time.lock() {
            *slot = sample;
        }
    }

    /// Worker entry: full bring-up on the worker thread (every pipewire-rs
    /// object lives and dies here), handshake back, then the command loop.
    /// Ports `pipewire_init_boilerplate` + `init` (`ao_pipewire.c:494-681`).
    /// `target` is the explicit sink (`PW_KEY_TARGET_OBJECT`,
    /// `ao_pipewire.c:580`); `None` keeps the default route.
    pub(super) fn run_worker(
        requested: AudioFormat,
        target: Option<String>,
        cmd_rx: mpsc::Receiver<WorkerCmd>,
        ready_tx: mpsc::Sender<WorkerReady>,
    ) {
        let fail = |e: AudioError| {
            let _ = ready_tx.send(WorkerReady { result: Err(e) });
        };
        let adopted = match negotiate_format(requested) {
            Ok(a) => a,
            Err(e) => {
                fail(e);
                return;
            }
        };
        // SAFETY: `ThreadLoopRc::new` documents no contract beyond a valid
        // name; creation can only fail, never invoke UB.
        let loop_ = unsafe {
            match pw::thread_loop::ThreadLoopRc::new(Some("avio-audio"), None) {
                Ok(l) => l,
                Err(e) => {
                    fail(AudioError::Init(format!(
                        "PipeWire thread loop failed: {e}"
                    )));
                    return;
                }
            }
        };
        loop_.start();
        let context = match pw::context::ContextRc::new(&loop_, None) {
            Ok(c) => c,
            Err(e) => {
                loop_.stop();
                fail(AudioError::Init(format!("PipeWire context failed: {e}")));
                return;
            }
        };
        let core = match context.connect_rc(None) {
            Ok(c) => c,
            Err(e) => {
                loop_.stop();
                fail(AudioError::Init(format!(
                    "PipeWire daemon connect failed: {e}"
                )));
                return;
            }
        };
        let mut props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::NODE_NAME => "avio-engine",
            *pw::keys::NODE_DESCRIPTION => "avio-engine",
            *pw::keys::APP_NAME => "avio-engine",
            *pw::keys::NODE_RATE => format!("1/{}", adopted.sample_rate),
        };
        // Explicit sink target (`PW_KEY_TARGET_OBJECT`, `ao_pipewire.c:580`).
        // Set only when named: the default route is the property absent.
        if let Some(t) = target {
            props.insert(*pw::keys::TARGET_OBJECT, t);
        }
        let stream = match pw::stream::StreamRc::new(core, "avio-audio", props) {
            Ok(s) => s,
            Err(e) => {
                loop_.stop();
                fail(AudioError::Init(format!(
                    "PipeWire stream create failed: {e}"
                )));
                return;
            }
        };
        let shared = Arc::new(Shared::new(adopted));
        let listener = {
            let pump = Arc::clone(&shared);
            let listener = stream
                .add_local_listener_with_user_data(pump)
                .process(move |stream, shared: &mut Arc<Shared>| {
                    // on_process (ao_pipewire.c:167-214): dequeue, fill from
                    // staged bytes, tag chunk, re-queue on drop. try_lock so
                    // a contended staging lock costs one silent cycle, never
                    // a realtime stall.
                    let mut buffer = match stream.dequeue_buffer() {
                        Some(b) => b,
                        None => return,
                    };
                    let datas = buffer.datas_mut();
                    if datas.is_empty() {
                        return;
                    }
                    let stride = current_stride(shared);
                    let data = &mut datas[0];
                    let room = data.data().map(|s| s.len()).unwrap_or(0);
                    let want = (buffer.requested() as usize)
                        .saturating_mul(stride)
                        .min(room);
                    let (bytes, short) = match shared.staging.try_lock() {
                        Ok(mut staging) => staging.drain_bytes(want),
                        Err(_) => (Vec::new(), want),
                    };
                    if short > 0 {
                        shared.underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Some(slice) = data.data() {
                        let n = bytes.len().min(slice.len());
                        slice[..n].copy_from_slice(&bytes[..n]);
                        for b in &mut slice[n..want.min(slice.len())] {
                            *b = 0;
                        }
                        let chunk = data.chunk_mut();
                        *chunk.offset_mut() = 0;
                        *chunk.stride_mut() = stride as i32;
                        *chunk.size_mut() = want as u32;
                    }
                    refresh_time(stream, shared);
                })
                .param_changed(move |_stream, shared: &mut Arc<Shared>, id, _param| {
                    // The Latency event is the link signal
                    // (ao_pipewire.c:224-230).
                    if id == pw::spa::param::ParamType::Latency.0 {
                        if let Ok(mut init) = shared.init.lock() {
                            *init = super::InitState::Success;
                        }
                        shared.ready.notify_one();
                    }
                })
                .state_changed(|_stream, shared: &mut Arc<Shared>, _old, state| {
                    use pw::stream::StreamState;
                    if matches!(state, StreamState::Error(_)) {
                        if let Ok(mut init) = shared.init.lock() {
                            *init = super::InitState::Error;
                        }
                        shared.ready.notify_one();
                    }
                })
                .register();
            match listener {
                Ok(l) => l,
                Err(e) => {
                    loop_.stop();
                    fail(AudioError::Init(format!(
                        "PipeWire stream listener failed: {e}"
                    )));
                    return;
                }
            }
        };
        let mut pod_bytes = Vec::new();
        if let Err(e) = format_pod(adopted, &mut pod_bytes) {
            loop_.stop();
            fail(e);
            return;
        }
        let mut pod = match Pod::from_bytes(&pod_bytes) {
            Ok(p) => p,
            Err(e) => {
                loop_.stop();
                fail(AudioError::Init(format!(
                    "PipeWire format pod parse failed: {e}"
                )));
                return;
            }
        };
        {
            let guard = loop_.lock();
            let r = stream.connect(
                pw::spa::utils::Direction::Output,
                None,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::INACTIVE
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut [&pod],
            );
            drop(guard);
            if let Err(e) = r {
                loop_.stop();
                fail(AudioError::Init(format!(
                    "PipeWire stream connect failed: {e}"
                )));
                return;
            }
        }
        // wait_for_init_done (ao_pipewire.c:545): bounded, never hangs.
        let outcome = {
            let guard = shared
                .init
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let (guard, _wait) = shared
                .ready
                .wait_timeout_while(guard, INIT_WAIT, |s| *s == super::InitState::Pending)
                .unwrap_or_else(|poison| poison.into_inner());
            *guard
        };
        match outcome {
            super::InitState::Success => {}
            _ => {
                let _ = stream.disconnect();
                drop(listener);
                loop_.stop();
                fail(AudioError::Init(
                    "PipeWire stream init timed out or errored (no Latency handshake)".to_owned(),
                ));
                return;
            }
        }
        if ready_tx
            .send(WorkerReady {
                result: Ok((adopted, Arc::clone(&shared))),
            })
            .is_err()
        {
            let _ = stream.disconnect();
            drop(listener);
            loop_.stop();
            return;
        }
        // Command loop: the graph drives feed on its own thread; here only
        // control + stats polling + responsive shutdown.
        loop {
            match cmd_rx.recv_timeout(POLL_WAIT) {
                Ok(WorkerCmd::Start) => {
                    let _ = stream.set_active(true);
                }
                Ok(WorkerCmd::SetPause(p)) => {
                    let _ = stream.set_active(!p);
                }
                Ok(WorkerCmd::Reset) => {
                    let _ = stream.set_active(false);
                    let _ = stream.flush(false);
                }
                Ok(WorkerCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            refresh_time(&stream, &shared);
        }
        let _ = stream.set_active(false);
        let _ = stream.disconnect();
        drop(listener);
        loop_.stop();
    }

    fn current_stride(shared: &Arc<Shared>) -> usize {
        shared
            .staging
            .lock()
            .map(|s| super::stride_bytes(s.adopted.channels, s.adopted.format) as usize)
            .unwrap_or(4)
    }

    /// Walk bound for one enumeration pass. mpv's `for_each_sink`
    /// (`ao_pipewire.c:402-453`) waits for the `done` round-trip with no cap
    /// (its core is already up); this walk brings its own loop, so the total
    /// is capped instead — a wedged daemon costs seconds, never a hang.
    const ENUM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    /// Poll slice inside the walk: `timed_wait` granularity is whole seconds.
    const ENUM_SLICE: std::time::Duration = std::time::Duration::from_secs(1);

    /// Bounded registry walk porting `for_each_sink` (`ao_pipewire.c:402-453`).
    ///
    /// Brings a short-lived thread loop + context + core (the caller,
    /// `list_devs`, runs on the backend thread, not the stream worker), keeps
    /// the registry and core listeners alive for the walk, issues
    /// `core.sync(0)`, and collects every [`super::is_sink_node`] global the
    /// server reports before the `done` signal or the timeout. Any failure —
    /// no daemon, slow graph, poisoned lock — yields what was gathered
    /// (possibly empty), never a hard error. Box-gated: needs system
    /// `libpipewire-0.3` at build and a daemon at runtime.
    fn enumerate_sinks() -> Vec<AudioDeviceInfo> {
        // SAFETY: same contract as the stream worker below (valid name; creation
        // can only fail, never invoke UB).
        let loop_ = unsafe {
            match pw::thread_loop::ThreadLoopRc::new(Some("avio-enum"), None) {
                Ok(l) => l,
                Err(_) => return Vec::new(),
            }
        };
        loop_.start();
        let out = enumerate_on_loop(&loop_).unwrap_or_default();
        loop_.stop();
        out
    }

    /// The walk itself: connect, listen, round-trip, map. Split from
    /// [`enumerate_sinks`](self::enumerate_sinks) so loop teardown is single.
    fn enumerate_on_loop(
        loop_: &pw::thread_loop::ThreadLoopRc,
    ) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let fail = |why: &str| AudioError::Init(format!("PipeWire sink walk failed: {why}"));
        let context = pw::context::ContextRc::new(loop_, None).map_err(|e| fail(&e.to_string()))?;
        let core = context.connect_rc(None).map_err(|e| fail(&e.to_string()))?;
        let collected: Arc<Mutex<Vec<pw::registry::GlobalObject<pw::properties::PropertiesBox>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        // The loop lock guards every PipeWire call below (same rule as the
        // stream worker); `timed_wait` releases it while parked.
        let guard = loop_.lock();
        let registry = core.get_registry_rc().map_err(|e| fail(&e.to_string()))?;
        let _registry_listener = {
            let collected = Arc::clone(&collected);
            registry
                .add_listener_local()
                .global(move |global| {
                    // Stash an owned copy: the borrowed props die with the
                    // event. Filtering runs after the walk, headless-testable
                    // through [`super::is_sink_node`].
                    if let Ok(mut slot) = collected.lock() {
                        slot.push(global.to_owned());
                    }
                })
                .register()
        };
        let _core_listener = {
            let done = Arc::clone(&done);
            let loop_sig = loop_.clone();
            core.add_listener_local()
                .done(move |_id, _seq| {
                    // Any `done` ends the walk (mpv's `for_each_sink_done`
                    // sets its flag unconditionally too).
                    done.store(true, Ordering::SeqCst);
                    loop_sig.signal(false);
                })
                .register()
        };
        core.sync(0).map_err(|e| fail(&e.to_string()))?;
        let deadline = std::time::Instant::now() + ENUM_TIMEOUT;
        while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            loop_.timed_wait(ENUM_SLICE);
        }
        drop(guard);
        let owned = collected
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default();
        Ok(owned
            .iter()
            .filter_map(|obj| {
                let props = obj.props.as_ref()?;
                if !super::is_sink_node(obj.type_.to_str(), props.get(&pw::keys::MEDIA_CLASS)) {
                    return None;
                }
                super::sink_device_info(
                    props.get(&pw::keys::NODE_NAME),
                    props.get(&pw::keys::NODE_DESCRIPTION),
                )
            })
            .collect())
    }

    /// Device list: the default route first (when a daemon socket is present),
    /// then every enumerated sink (`list_devs`, `ao_pipewire.c:882-888`).
    /// Probing never fails — headless just finds nothing, and a daemon with
    /// no walkable registry still yields the default route. Selection order
    /// never changes: selection probes the socket, not this list.
    pub(super) fn list_devs() -> Vec<AudioDeviceInfo> {
        if !super::probe_has_server() {
            return Vec::new();
        }
        let mut devs = vec![AudioDeviceInfo {
            id: "default".to_owned(),
            name: "PipeWire default sink".to_owned(),
            is_default: true,
        }];
        devs.extend(enumerate_sinks());
        devs
    }
}

// ── PipewireBackend ──────────────────────────────────────────────────────────

/// Native PipeWire output backend: Linux primary.
///
/// Lifecycle mirrors the trait contract: `init` negotiates the format and
/// brings the stream up on the worker (feature-gated); `write` stages
/// converted audio and never starts playback; `start` activates the stream;
/// `get_state` reports staged-plus-device delay for A/V sync.
///
/// Without the `pipewire-output` feature — or with it but no daemon — the
/// backend still constructs and runs the lifecycle, but `init` fails
/// gracefully with [`AudioError::Init`] and `list_devs` is empty: the
/// headless contract the unit tests pin.
pub struct PipewireBackend {
    adopted: Option<AudioFormat>,
    playing: bool,
    paused: bool,
    shared: Option<Arc<Shared>>,
    /// Explicit sink target (`PW_KEY_TARGET_OBJECT`, `ao_pipewire.c:580`).
    /// `None` keeps the default route (current behavior, what selection
    /// probes); `Some` steers the next `init` at the named sink. Changing it
    /// needs a re-init, like mpv's `ao->device` (selection itself is
    /// untouched — see `crate::open_default_backend`).
    #[cfg_attr(not(feature = "pipewire-output"), allow(dead_code))]
    target_object: Option<String>,
    /// Feed-worker handle (feature only). The worker owns every pipewire-rs
    /// object — those handles are `!Send`, so only the command sender + join
    /// handle cross the thread boundary, which is what keeps this backend
    /// `Send`.
    #[cfg(feature = "pipewire-output")]
    worker: Option<live::WorkerCtl>,
}

impl PipewireBackend {
    /// Create an unconnected backend (`init` opens the default route).
    pub fn new() -> Self {
        Self {
            adopted: None,
            playing: false,
            paused: false,
            shared: None,
            target_object: None,
            #[cfg(feature = "pipewire-output")]
            worker: None,
        }
    }

    /// Steer the next `init` at the named sink (`PW_KEY_TARGET_OBJECT`).
    /// Builder-style; `None` restores the default route. Pure bookkeeping —
    /// headless-safe, never touches the daemon.
    pub fn set_target_object(&mut self, target: Option<String>) -> &mut Self {
        self.target_object = target;
        self
    }

    /// The explicit sink target, if one is set (see [`set_target_object`](Self::set_target_object)).
    pub fn target_object(&self) -> Option<&str> {
        self.target_object.as_deref()
    }

    fn lock_shared(&self) -> Result<MutexGuard<'_, PipewireStaging>, AudioError> {
        self.shared
            .as_ref()
            .ok_or_else(|| AudioError::Write("backend not initialized".to_owned()))?
            .lock_staging()
    }

    /// Shut the worker down and wait for it (idempotent; feature only).
    /// After this returns no worker thread exists and no stream is held.
    #[cfg(feature = "pipewire-output")]
    fn teardown_worker(&mut self) {
        if let Some(ctl) = self.worker.take() {
            // Best effort: a dead worker must not fail teardown. Bounded in
            // practice: the worker only blocks in 250 ms poll slices.
            let _ = ctl.tx.send(live::WorkerCmd::Shutdown);
            let _ = ctl.join.join();
        }
    }

    /// Platform bring-up, split so the graceful-unavailable path compiles and
    /// tests everywhere while the pipewire-rs worker stays feature-gated.
    #[cfg(feature = "pipewire-output")]
    fn init_platform(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        use std::time::Duration;
        // The properties builder panics on interior NUL bytes; reject an
        // unusable target here with an honest error instead.
        if self
            .target_object
            .as_deref()
            .is_some_and(|t| t.contains('\0'))
        {
            return Err(AudioError::Init(
                "PipeWire target object contains NUL bytes".to_owned(),
            ));
        }
        let target = self.target_object.clone();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<live::WorkerCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<live::WorkerReady>();
        let join = std::thread::spawn(move || {
            live::run_worker(requested, target, cmd_rx, ready_tx);
        });
        // Bounded (worker caps its own handshake at INIT_WAIT): selection and
        // first feed never hang, even against a dead daemon.
        let ready = ready_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| {
                AudioError::Init("PipeWire worker did not report bring-up in time".to_owned())
            })?;
        match ready.result {
            Ok((adopted, shared)) => {
                self.adopted = Some(adopted);
                self.shared = Some(shared);
                self.worker = Some(live::WorkerCtl { tx: cmd_tx, join });
                Ok(adopted)
            }
            Err(e) => {
                // Bring-up failed inside the worker, which already exited
                // after reporting; join it so nothing leaks.
                let _ = join.join();
                Err(e)
            }
        }
    }

    /// Graceful-unavailable path: no PipeWire binding in this build. Honest
    /// `Init` error, never a panic — pinned by headless tests.
    #[cfg(not(feature = "pipewire-output"))]
    fn init_platform(&mut self, _requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        Err(AudioError::Init(
            "pipewire backend unavailable: rebuild with --features pipewire-output on a host with libpipewire-0.3 and a running daemon".to_owned(),
        ))
    }
}

impl Default for PipewireBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Open the default PipeWire backend: the constructor the selection layer
/// (`crate::open_default_backend`) wires on Linux with `pipewire-output`.
pub fn pipewire_backend() -> Box<dyn AudioBackend> {
    Box::new(PipewireBackend::new())
}

impl AudioBackend for PipewireBackend {
    fn name(&self) -> &'static str {
        "pipewire"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // Tear down any previous device first: re-init is a reset.
        self.reset();
        self.init_platform(requested)
    }

    fn uninit(&mut self) {
        #[cfg(feature = "pipewire-output")]
        self.teardown_worker();
        self.shared = None;
        self.adopted = None;
        self.playing = false;
        self.paused = false;
    }

    fn reset(&mut self) {
        // mpv `reset` (ao_pipewire.c:683): deactivate + flush on the device
        // while staging clears synchronously here. Best effort — a dead
        // device must not fail a seek.
        #[cfg(feature = "pipewire-output")]
        if let Some(w) = self.worker.as_ref() {
            let _ = w.tx.send(live::WorkerCmd::Reset);
        }
        if let Some(s) = self.shared.as_ref() {
            if let Ok(mut staging) = s.staging.lock() {
                staging.clear();
            }
            if let Ok(mut time) = s.time.lock() {
                *time = TimeSample::default();
            }
        }
        self.playing = false;
        self.paused = false;
    }

    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
        self.paused = paused;
        // Direct stream toggle (mpv `set_pause`, ao_pipewire.c:700); best
        // effort — the local flag is authoritative for `get_state`, the
        // device follows on the next worker poll. Never fails: a dead worker
        // must not fail UI (same rule as `WasapiBackend::set_pause`).
        #[cfg(feature = "pipewire-output")]
        if let Some(w) = self.worker.as_ref() {
            let _ = w.tx.send(live::WorkerCmd::SetPause(paused));
        }
        Ok(())
    }

    fn start(&mut self) {
        self.playing = true;
        // The worker applies `set_active(true)` on its next poll and the
        // graph begins draining staged audio (mpv `start`, ao_pipewire.c:692).
        #[cfg(feature = "pipewire-output")]
        if let Some(w) = self.worker.as_ref() {
            let _ = w.tx.send(live::WorkerCmd::Start);
        }
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        // Stage only — must NOT start playback (ao_driver::write contract).
        self.lock_shared()?.push_frame(frame)
    }

    fn get_state(&self) -> AudioBackendState {
        match (self.shared.as_ref(), self.adopted) {
            (Some(s), Some(adopted)) => {
                let staged = s.lock_staging().map(|st| st.queued_frames()).unwrap_or(0);
                let time = s.time.lock().map(|t| *t).unwrap_or_default();
                let bpf = adopted.bytes_per_frame() as u64;
                let device_delay = delay_seconds(
                    time.delay_ticks,
                    time.rate_num,
                    time.rate_denom,
                    time.queued_bytes,
                    bpf,
                    adopted.sample_rate,
                );
                let queue_delay = if adopted.sample_rate == 0 {
                    0.0
                } else {
                    staged as f64 / adopted.sample_rate as f64
                };
                AudioBackendState {
                    // A paused stream delivers no samples, so it reports
                    // idle even though the position is retained.
                    playing: self.playing && !self.paused,
                    delay_seconds: queue_delay + device_delay,
                    // Staging is unbounded (the graph drains via the
                    // callback), same contract as `CpalBackend`.
                    free_samples: u64::MAX,
                    queued_samples: staged
                        + if bpf == 0 || adopted.sample_rate == 0 {
                            0
                        } else {
                            time.queued_bytes / bpf
                        },
                }
            }
            _ => AudioBackendState {
                // Flags still track the lifecycle pre-init (start/pause
                // without a device); device numbers are idle zeros.
                playing: self.playing && !self.paused,
                delay_seconds: 0.0,
                free_samples: 0,
                queued_samples: 0,
            },
        }
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        #[cfg(feature = "pipewire-output")]
        return live::list_devs();
        #[cfg(not(feature = "pipewire-output"))]
        return Vec::new();
    }
}

impl Drop for PipewireBackend {
    fn drop(&mut self) {
        // Balanced teardown: `uninit` is idempotent, so dropping an
        // initialized backend releases the worker, the stream, and the loop.
        self.uninit();
    }
}

// ── Tests (all headless; device assertions are box-gated, see above) ─────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SampleFormat;

    fn s16_format() -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::S16,
        }
    }

    fn s16_frame(pts_us: i64, samples: u32) -> AudioFrame {
        AudioFrame {
            pts_us,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: samples,
            data: vec![0u8; samples as usize * 2 * 2],
            frame_number: 0,
        }
    }

    #[test]
    fn spa_format_covers_every_sample_type() {
        assert_eq!(spa_pcm_format(SampleFormat::U8), SpaPcmFormat::U8);
        assert_eq!(spa_pcm_format(SampleFormat::S16), SpaPcmFormat::S16);
        assert_eq!(spa_pcm_format(SampleFormat::S32), SpaPcmFormat::S32);
        assert_eq!(spa_pcm_format(SampleFormat::Float), SpaPcmFormat::F32);
        assert_eq!(spa_pcm_format(SampleFormat::Double), SpaPcmFormat::F64);
        assert_eq!(spa_pcm_format(SampleFormat::U8Planar), SpaPcmFormat::U8P);
        assert_eq!(spa_pcm_format(SampleFormat::S16Planar), SpaPcmFormat::S16P);
        assert_eq!(spa_pcm_format(SampleFormat::S32Planar), SpaPcmFormat::S32P);
        assert_eq!(
            spa_pcm_format(SampleFormat::FloatPlanar),
            SpaPcmFormat::F32P
        );
        assert_eq!(
            spa_pcm_format(SampleFormat::DoublePlanar),
            SpaPcmFormat::F64P
        );
    }

    #[test]
    fn negotiation_adopts_mappable_requests() {
        let adopted = negotiate_format(s16_format()).unwrap();
        assert_eq!(adopted, s16_format());
        // Planar passes through: the graph handles planes natively.
        let planar = AudioFormat {
            sample_rate: 44_100,
            channels: 6,
            format: SampleFormat::FloatPlanar,
        };
        assert_eq!(negotiate_format(planar).unwrap(), planar);
    }

    #[test]
    fn negotiation_rejects_degenerate_requests() {
        let zero_rate = AudioFormat {
            sample_rate: 0,
            channels: 2,
            format: SampleFormat::S16,
        };
        assert!(matches!(
            negotiate_format(zero_rate),
            Err(AudioError::UnsupportedFormat(_))
        ));
        let zero_ch = AudioFormat {
            sample_rate: 48_000,
            channels: 0,
            format: SampleFormat::S16,
        };
        assert!(matches!(
            negotiate_format(zero_ch),
            Err(AudioError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn stride_and_buffer_math_follow_planes() {
        // Packed stereo S16: one plane, 4-byte stride.
        assert_eq!(plane_count(2, SampleFormat::S16), 1);
        assert_eq!(stride_bytes(2, SampleFormat::S16), 4);
        assert_eq!(buffer_bytes(1024, 4), 4096);
        // Planar float stereo: two planes, per-plane stride of one sample.
        assert_eq!(plane_count(2, SampleFormat::FloatPlanar), 2);
        assert_eq!(stride_bytes(2, SampleFormat::FloatPlanar), 4);
        assert_eq!(buffer_bytes(512, 4), 2048);
    }

    #[test]
    fn channel_positions_follow_mpv_layouts() {
        assert!(channel_positions(0).is_empty());
        assert_eq!(channel_positions(1), vec![SpaChannel::Mono]);
        assert_eq!(
            channel_positions(2),
            vec![SpaChannel::FrontLeft, SpaChannel::FrontRight]
        );
        let six = channel_positions(6);
        assert_eq!(six.len(), 6);
        assert_eq!(six[2], SpaChannel::FrontCenter);
        assert_eq!(six[3], SpaChannel::Lfe);
        let eight = channel_positions(8);
        assert_eq!(eight.len(), 8);
        assert_eq!(eight[6], SpaChannel::SideLeft);
        assert_eq!(eight[7], SpaChannel::SideRight);
        // Past 7.1 every tag is unknown, like mpv's default arm.
        assert_eq!(channel_positions(4), vec![SpaChannel::Unknown; 4]);
    }

    #[test]
    fn delay_math_ports_on_process_terms() {
        // 48k ticks at 1/48000 + 4800 queued bytes at 4 B/frame = 1.0 + 0.025.
        let d = delay_seconds(48_000, 1, 48_000, 4800, 4, 48_000);
        assert!((d - 1.025).abs() < 1e-9, "{d}");
        // Negative device ticks clamp at zero; queued term survives.
        assert!((delay_seconds(-100, 1, 48_000, 4800, 4, 48_000) - 0.025).abs() < 1e-9);
        // Zero denom drops the device term (mpv substitutes the rate there).
        assert!((delay_seconds(48_000, 1, 0, 0, 4, 48_000)).abs() < 1e-12);
        // Zero rate/stride drops the queued term.
        assert!((delay_seconds(0, 1, 48_000, 4800, 4, 0)).abs() < 1e-12);
        assert!((delay_seconds(0, 1, 48_000, 4800, 0, 48_000)).abs() < 1e-12);
    }

    #[test]
    fn staging_converts_and_drains_fifo() {
        let mut st = PipewireStaging::new(s16_format());
        assert_eq!(st.queued_frames(), 0);
        st.push_frame(&s16_frame(0, 1024)).unwrap();
        assert_eq!(st.queued_frames(), 1024);
        // Partial drain keeps the remainder.
        let (bytes, short) = st.drain_bytes(1024 * 4 - 100);
        assert_eq!(short, 0);
        assert_eq!(bytes.len(), 1024 * 4 - 100);
        assert_eq!(st.queued_frames(), 25);
        // Over-drain reports the shortfall (caller pads silence).
        let (_, short) = st.drain_bytes(1024 * 4);
        assert_eq!(short, 1024 * 4 - 100);
        assert_eq!(st.queued_frames(), 0);
        st.push_frame(&s16_frame(21_333, 512)).unwrap();
        st.clear();
        assert_eq!(st.queued_frames(), 0);
    }

    #[test]
    fn staging_rejects_foreign_rates() {
        let mut st = PipewireStaging::new(s16_format());
        let frame = AudioFrame {
            pts_us: 0,
            sample_rate: 44_100,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 64,
            data: vec![0u8; 64 * 2 * 2],
            frame_number: 0,
        };
        assert!(matches!(st.push_frame(&frame), Err(AudioError::Write(_))));
    }

    #[test]
    fn staging_roundtrips_sample_values() {
        // Full-scale S16 stereo pair survives the f32 bridge within 1 LSB.
        let mut st = PipewireStaging::new(s16_format());
        let mut frame = s16_frame(0, 1);
        frame.data = 32767i16.to_ne_bytes().to_vec();
        frame.data.extend((-32768i16).to_ne_bytes());
        st.push_frame(&frame).unwrap();
        let (bytes, short) = st.drain_bytes(4);
        assert_eq!(short, 0);
        assert_eq!(bytes.len(), 4);
        let l = i16::from_ne_bytes([bytes[0], bytes[1]]);
        let r = i16::from_ne_bytes([bytes[2], bytes[3]]);
        assert!((l as i32 - 32767).abs() <= 1, "{l}");
        assert!((r as i32 + 32768).abs() <= 1, "{r}");
    }

    #[test]
    fn backend_names_itself_pipewire() {
        assert_eq!(PipewireBackend::new().name(), "pipewire");
        assert_eq!(PipewireBackend::default().name(), "pipewire");
        assert_eq!(pipewire_backend().name(), "pipewire");
    }

    #[test]
    fn backend_without_device_fails_honestly() {
        let mut b = PipewireBackend::new();
        match b.init(s16_format()) {
            Err(AudioError::Init(msg)) => assert!(msg.contains("pipewire"), "{msg}"),
            other => panic!("init must fail honestly, got {other:?}"),
        }
        // write pre-init is a Write error (mirrors WasapiBackend::lock).
        assert!(matches!(
            b.write(&s16_frame(0, 64)),
            Err(AudioError::Write(_))
        ));
        // set_pause never fails (local flag authoritative, device follows).
        b.set_pause(true).unwrap();
        b.start();
        let st = b.get_state();
        assert!(!st.playing);
        assert_eq!(st.delay_seconds, 0.0);
        assert_eq!(st.queued_samples, 0);
        b.reset();
        b.uninit();
    }

    #[test]
    fn backend_contract_holds_behind_trait_object() {
        let mut b: Box<dyn AudioBackend> = pipewire_backend();
        assert_eq!(b.name(), "pipewire");
        assert!(matches!(b.init(s16_format()), Err(AudioError::Init(_))));
        assert!(matches!(
            b.write(&s16_frame(0, 64)),
            Err(AudioError::Write(_))
        ));
        b.set_pause(true).unwrap();
    }

    #[test]
    fn daemon_probe_is_headless_safe() {
        // Never hangs, never panics; on this VM no daemon runs. An absolute
        // PIPEWIRE_REMOTE override is honored for the path math.
        let _ = probe_has_server();
        let tmp = std::env::temp_dir().join("avio-pw-probe-sock");
        unsafe { std::env::set_var("PIPEWIRE_REMOTE", tmp.to_str().unwrap()) };
        assert_eq!(daemon_socket_path(), tmp);
        assert!(!probe_has_server());
        unsafe { std::env::remove_var("PIPEWIRE_REMOTE") };
        assert!(!daemon_socket_path().as_os_str().is_empty());
    }

    #[test]
    fn backend_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PipewireBackend>();
    }

    #[test]
    fn sink_filter_matches_only_audio_sink_nodes() {
        // The mpv `is_sink_node` rule (ao_pipewire.c:351-364).
        assert!(is_sink_node("PipeWire:Interface:Node", Some("Audio/Sink")));
        assert!(!is_sink_node(
            "PipeWire:Interface:Node",
            Some("Audio/Source")
        ));
        assert!(!is_sink_node(
            "PipeWire:Interface:Node",
            Some("Stream/Output/Audio")
        ));
        assert!(!is_sink_node("PipeWire:Interface:Node", None));
        assert!(!is_sink_node(
            "PipeWire:Interface:Client",
            Some("Audio/Sink")
        ));
        assert!(!is_sink_node("PipeWire:Interface:Port", Some("Audio/Sink")));
        assert!(!is_sink_node("", Some("Audio/Sink")));
    }

    #[test]
    fn sink_descriptor_needs_a_node_name() {
        // Nameless globals yield no entry (mpv returns early too).
        assert!(sink_device_info(None, None).is_none());
        assert!(sink_device_info(None, Some("USB Audio")).is_none());
        // The node name is the id (passed back as TARGET_OBJECT); the
        // description replaces the display name when present.
        let bare = sink_device_info(Some("alsa_output.usb"), None).unwrap();
        assert_eq!(bare.id, "alsa_output.usb");
        assert_eq!(bare.name, "alsa_output.usb");
        assert!(!bare.is_default);
        let full = sink_device_info(Some("alsa_output.usb"), Some("USB Audio")).unwrap();
        assert_eq!(full.id, "alsa_output.usb");
        assert_eq!(full.name, "USB Audio");
        assert!(!full.is_default);
    }

    #[test]
    fn target_object_defaults_to_default_route() {
        let mut b = PipewireBackend::new();
        assert_eq!(b.target_object(), None);
        b.set_target_object(Some("alsa_output.usb".to_owned()));
        assert_eq!(b.target_object(), Some("alsa_output.usb"));
        // Clearing restores the default route; neither state affects the
        // headless contract (init still fails honestly, no device listed).
        b.set_target_object(None);
        assert_eq!(b.target_object(), None);
        assert!(matches!(b.init(s16_format()), Err(AudioError::Init(_))));
        assert!(b.list_devs().is_empty());
    }
}
