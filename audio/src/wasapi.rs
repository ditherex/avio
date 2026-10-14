//! Windows WASAPI backend: shared-mode primary, exclusive-mode opt-in.
//!
//! Compiled only with the `wasapi` cargo feature (default OFF), mirroring the
//! `cpal-output` pattern: an optional dep (the `wasapi` crate v0.26.x,
//! HEnquist/wasapi-rs, plus the pinned workspace `windows` crate for one
//! `HRESULT` constant) behind `dep:wasapi` + `dep:windows`.
//!
//! # Oracle (`../mpv/audio/out/ao_wasapi.c`, `ao_wasapi_utils.c`)
//!
//! * **Init** (`fix_format`, `ao_wasapi.c:init`): `CoInitializeEx(MULTITHREADED)`
//!   → default render endpoint → `IAudioClient` → format negotiation →
//!   `Initialize(mode, EVENTCALLBACK, dur, dur, format)` with `dur = 0` in
//!   shared mode and the default device period in exclusive mode (plus the
//!   `BUFFER_SIZE_NOT_ALIGNED` align-hack retry) → `GetBufferSize` (the
//!   `device_buffer`) → `IAudioRenderClient` + `IAudioClock` services →
//!   `SetEventHandle`.
//! * **Feed** (`thread_feed`): `GetCurrentPadding` → in shared mode fill
//!   `buffer − padding` frames (skip when `buffer ≤ padding`); in exclusive
//!   mode exchange whole buffers (skip when `padding ≥ 2 × buffer`, re-feed
//!   immediately when `padding < buffer`). Delay = device delay
//!   (`sample_count − clock position`, QPC-corrected) + the just-filled
//!   buffer. `GetBuffer` → fill → `ReleaseBuffer` → `sample_count += frames`.
//! * **Negotiation** (`find_formats_shared`): shared mode adopts the mix
//!   format wholesale (WASAPI does no resampling; everything lands in the mix
//!   format, "pretty much always float32"), probing the requested channel
//!   count at the mix rate first (`S_OK` → keep, `S_FALSE` → closest match,
//!   else mix). Exclusive mode (`find_formats_exclusive`) probes exact →
//!   sample-format search → the common-rate table → channel-layout search.
//! * **Reset/pause** (`thread_reset`, `thread_pause`): `Stop` + `Reset` +
//!   `sample_count = 0`; pause is a direct hardware `Stop`/`Start`.
//!
//! # `wasapi`-crate port map (v0.26.0 — behavior stays mpv-shaped, only the
//! # COM plumbing moved onto safe bindings; Phase 0 map, kept in-tree)
//!
//! One line per used item → the raw `windows`-crate code it replaced:
//!
//! * `initialize_mta() -> HRESULT` → `CoInitializeEx(None, COINIT_MULTITHREADED)`
//!   in `co_init` (see below); the raw `HRESULT.0`
//!   still feeds [`classify_coinit_hresult`], so guest/owned/failure semantics
//!   are byte-identical (`initialize_sta` deliberately unused: we always enter
//!   MTA and tolerate a foreign STA as a guest).
//! * `deinitialize()` → `CoUninitialize()` in `co_uninit` (balanced on every
//!   path, guest never uninitializes — the leak fix carries over unchanged).
//! * `DeviceEnumerator::new()` → `CoCreateInstance(&MMDeviceEnumerator, …)`
//!   in bring-up and enumeration.
//! * `get_default_device(&Direction::Render)` → `GetDefaultAudioEndpoint(eRender,
//!   eConsole)` (console role is the crate default; `Role` never named).
//! * `get_device_collection(&Direction::Render)` → `EnumAudioEndpoints(eRender,
//!   DEVICE_STATE_ACTIVE)` — the ACTIVE filter is inside the crate, so
//!   `list_devs` parity holds by construction (`DeviceState`/`get_state`
//!   deliberately unused).
//! * `DeviceCollection::{get_nbr_devices, get_device_at_index}` →
//!   `GetCount`/`Item` in the endpoint loop.
//! * `Device::get_id()` → `GetId` + `take_pwstr`/`CoTaskMemFree` (the whole
//!   `PWSTR` discipline is gone; `get_friendlyname` deliberately unused so
//!   names stay endpoint ids, byte-parity with the old list).
//! * `Device::get_iaudioclient()` → `device.Activate(CLSCTX_ALL, …)`.
//! * `AudioClient::get_mixformat()` → `GetMixFormat` + null check +
//!   `CoTaskMemFree` + tag check (unknown subformats still fail honestly via
//!   `get_subformat`, same `Init` outcome).
//! * `is_supported(&fmt, &ShareMode::Shared)` → the shared
//!   `IsFormatSupported(SHARED, try, &closest)` probe: `Ok(None)` = `S_OK`
//!   (keep requested channels), `Ok(Some(closest))` = `S_FALSE` (adopt its
//!   channels), `Err` = wholesale mix fallback.
//! * `is_supported(&fmt, &ShareMode::Exclusive)` → `try_format_exclusive`
//!   (`IsFormatSupported(EXCLUSIVE, fmt, NULL) == S_OK`); the tier walk
//!   (exact → formats → rates → channels) is unchanged, and
//!   `is_supported_exclusive_with_quirks` is deliberately unused so the
//!   mpv-faithful accept set does not widen.
//! * `WaveFormat::new(…)` → `build_exclusive_format` and the shared
//!   stream-format rebuild (field-identical `WAVEFORMATEXTENSIBLE`, same
//!   `channel_mask()` values, now via the crate's re-exported `SPEAKER_*`).
//!   `make_channelmasks` deliberately unused (same reason: no accept-set
//!   widening).
//! * `WaveFormat::{get_samplespersec, get_nchannels, get_bitspersample,
//!   get_validbitspersample, get_subformat, get_blockalign}` → the packed
//!   `WAVEFORMATEX` field reads (the unaligned-copy discipline is inside the
//!   crate now).
//! * `AudioClient::get_device_period()` → `GetDevicePeriod` (exclusive
//!   `dur`/`per`; shared stays `0`/`0`).
//! * `initialize_client(&fmt, &Direction::Render, &StreamMode::EventsShared
//!   { autoconvert: false, buffer_duration_hns: 0 })` → `Initialize(SHARED,
//!   EVENTCALLBACK, 0, 0, fmt)`; `StreamMode::EventsExclusive { period_hns }`
//!   → `Initialize(EXCLUSIVE, EVENTCALLBACK, per, per, fmt)`
//!   (`Direction::Render`/`ShareMode` replace `eRender`/`AUDCLNT_SHAREMODE_*`
//!   at the call; [`WasapiShareMode`] stays the engine-level driver).
//! * `calculate_period_100ns(frames, rate)` → the align-hack retry arithmetic
//!   (formula-identical); the retry now runs on a fresh `get_iaudioclient`
//!   per the crate's `playnoise_exclusive` example, because the crate contract
//!   forbids `Initialize` twice on one client (outward outcome identical:
//!   aligned init succeeds).
//! * `AudioClient::get_buffer_size()` → `GetBufferSize` (device buffer +
//!   align-hack read).
//! * `set_get_eventhandle() -> Handle` → `CreateEventW` + `SetEventHandle`
//!   (`Handle`'s `Drop` owns `CloseHandle` now — no manual close, no leak).
//! * `Handle::wait_for_event(250)` → `WaitForSingleObject(event, 250)`:
//!   `Ok` = signaled, `EventTimeout` = the normal timeout slice (other errors
//!   degrade to the same slice with a debug log, as `WAIT_FAILED` did).
//! * `AudioClient::get_current_padding()` → `GetCurrentPadding` (error still
//!   maps to `u32::MAX`, so the planner skips the wake).
//! * `get_audiorenderclient()` → `GetService::<IAudioRenderClient>` (verified
//!   at bring-up, re-acquired by the worker — same two-step).
//! * `AudioRenderClient::write_to_device(n, bytes, None)` →
//!   `GetBuffer`/fill/`ReleaseBuffer` (staging drains the same interleaved
//!   f32, viewed as bytes; a `DataLengthMismatch` — reachable only on exotic
//!   integer-mix devices the old code overran — now fails honestly with a
//!   warning instead of overflowing `GetBuffer`).
//! * `get_audioclock()` → `GetService::<IAudioClock>` (same two-step);
//!   `AudioClock::{get_frequency, get_position}` → `GetFrequency`/`GetPosition`
//!   (the u128 clock-units→samples scale is untouched).
//! * `{start,stop,reset}_stream()` → `Start`/`Stop`/`Reset`
//!   (`thread_reset` Stop+Reset and `thread_pause` Stop/Start shapes kept,
//!   same best-effort warn pattern).
//! * `SampleType::{Float, Int}` → the `SubFormat`/tag mapping in mix reading
//!   and probe building.
//! * `WasapiError::Windows` → the HRESULT-logged endpoint diagnostics
//!   (`Display` carries code + message; each enumeration failure point logs
//!   it at debug, as before).
//! * Notification types (`DeviceEventCallbacks`, `NotificationClient`) and
//!   session/meter/capture APIs deliberately unused: hotplug stays
//!   re-enumeration on demand (the `ao_wasapi_changenotify.c` gap is
//!   unchanged), capture is out of scope.
//! * The `IAudioClient`/`IMMDevice` re-exports are an escape hatch only:
//!   `Initialize` is never called directly, per the crate contract (direct
//!   init would leave `bytes_per_frame` unset and corrupt `write_to_device`).
//!
//! # Worker observability (box-driven addendum — logs only, no behavior change)
//!
//! * `WorkerTelemetry` (iterations / signaled / quiet_slices / feeds /
//!   frames_filled / underrun_frames) + `log_heartbeat` every 40 wait slices
//!   (~10 s) → new: the box distinguishes "never started" (no Start ack,
//!   feeds 0), "event quiet" (Start ack, signaled 0, quiet_slices growing),
//!   and "feeding silence" (frames growing with underruns) from logs alone.
//! * Start/pause/reset/shutdown apply acks in `apply_cmd`, a first-feed
//!   proof line, and warns on every previously-silent worker death
//!   (`feed_worker` COM-init failure, feed-error loop exit with totals) →
//!   new: no worker exit is silent anymore.
//! * `send_cmd` (backend side: `join.is_finished()` + send-result warns) →
//!   the old `let _` sends in `start`/`set_pause`/`reset`/`teardown_worker`.
//!   The trait forces `start`/`reset` to `()` and `set_pause` to stay `Ok`
//!   (pause-emulation must not break), so warn is the loud channel.
//!   `teardown_worker` additionally warns on worker panic at join.
//!
//! Version compat (verified, not guessed): `wasapi` 0.26.0 requires
//! `windows ^0.62.2` = the workspace pin (0.62.2, unified by cargo);
//! MSRV 1.85 ≤ our 1.88. Linux: the crate does NOT compile here (its
//! `windows-future` transitive dep fails with E0412/E0425 on
//! `x86_64-unknown-linux-gnu`), so the dep is `cfg(windows)`-gated and the
//! pure negotiation/feed math keeps building and testing everywhere.
//!
//! # Engine mapping
//!
//! The trait is push-model, so the mpv audio thread becomes a small feed
//! worker spawned by [`AudioBackend::start`]: it waits on the WASAPI event,
//! ports the `thread_feed` padding branches exactly ([`plan_feed`]), and
//! drains a staged f32 queue ([`WasapiStaging`]) into `GetBuffer` memory
//! (silence on underrun). [`AudioBackend::write`] only stages converted
//! audio and never starts playback, per the `ao_driver::write` contract.
//! Delay for A/V sync = staged-but-uncommitted frames + the device delay
//! (`committed − clock position`), same two terms mpv adds in `thread_feed`.
//!
//! # Platform split
//!
//! Everything except the `win32` module is platform-independent and
//! headless-testable on Linux: negotiation math on synthetic inputs, the feed
//! planner, delay math, staging/conversion/resampling, and the lifecycle
//! (which degrades gracefully without Windows: `init` returns
//! [`AudioError::Init`], `list_devs` is empty — never a panic). The COM
//! bring-up is `#[cfg(windows)]`-gated; every live-device assertion is
//! box-gated (needs a Windows machine with audible output — see the report).
//!
//! # Limitations (honest v1)
//!
//! * Resampling is linear-interpolation (audible-grade, not transparent); a
//!   native sinc resampler is follow-up work. Channel mixing is the same
//!   naive interim as `cpal_backend` (mono broadcasts, stereo averages).
//! * No volume/session-display wiring (`ISimpleAudioVolume` /
//!   `IAudioEndpointVolume`): the [`AudioBackend`] trait has no volume
//!   methods, so mpv's `init_volume_control` has nothing to attach to.
//! * No hotplug callback (`ao_wasapi_changenotify.c` analog): `list_devs`
//!   re-enumerates on demand; `ENGINE_EVENT_AUDIO_DEVICE_CHANGED` is ABI
//!   follow-up work owned by the coordinator.
//! * Exclusive mode is fully plumbed (negotiation + whole-buffer feed +
//!   period-based `Initialize`) but its audible proof is box-gated.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use engine_decode::AudioFrame;

use crate::{AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat};

// ── Share mode ───────────────────────────────────────────────────────────────

/// WASAPI share mode: shared (compositor-friendly, primary) or exclusive
/// (exact, low-latency opt-in). Ports mpv's `AUDCLNT_SHAREMODE_*` choice
/// (`ao_wasapi_utils.c:find_formats`, driven by `opt_exclusive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WasapiShareMode {
    /// `AUDCLNT_SHAREMODE_SHARED` — the primary path.
    #[default]
    Shared,
    /// `AUDCLNT_SHAREMODE_EXCLUSIVE` — opt-in low-latency path.
    Exclusive,
}

impl WasapiShareMode {
    /// Whether this is the exclusive opt-in path.
    pub fn is_exclusive(self) -> bool {
        matches!(self, WasapiShareMode::Exclusive)
    }
}

// ── Negotiation: shared ──────────────────────────────────────────────────────

/// Synthetic device mix format: the `WAVEFORMATEX` subset
/// `find_formats_shared` (`ao_wasapi_utils.c:500`) actually reads —
/// `GetMixFormat` plus the `IsFormatSupported` channel probe outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasapiMixFormat {
    /// Mix rate in Hz (`nSamplesPerSec`).
    pub sample_rate: u32,
    /// Mix channel count (`nChannels`).
    pub channels: u32,
    /// Mix container width in bits (`wBitsPerSample`).
    pub bits_per_sample: u16,
    /// Whether the mix samples are IEEE float (`SubFormat` == float).
    pub is_float: bool,
}

/// Negotiate the shared-mode stream format: adopt the mix rate always (WASAPI
/// performs no resampling of its own), keep the requested channel count when
/// the device accepted it (`S_OK` on the `IsFormatSupported` probe), else fall
/// back to the mix channel count (`S_FALSE`/closest or plain mix fallback).
/// The adopted sample type follows the mix container, exactly like mpv using
/// the mix format ("pretty much always float32") for the convert format.
///
/// `channels_accepted` models the probe outcome so the branch structure is
/// unit-testable without a device; the live probe lives in `win32`.
pub fn negotiate_shared(
    requested: AudioFormat,
    mix: WasapiMixFormat,
    channels_accepted: bool,
) -> Result<AudioFormat, AudioError> {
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
    if mix.channels == 0 || mix.sample_rate == 0 {
        return Err(AudioError::Init(
            "device mix format is degenerate".to_owned(),
        ));
    }
    Ok(AudioFormat {
        sample_rate: mix.sample_rate,
        channels: if channels_accepted {
            requested.channels
        } else {
            mix.channels
        },
        format: mix_sample_format(mix.bits_per_sample, mix.is_float),
    })
}

/// Map a mix container (width + floatness) to the engine sample type the
/// backend converts into.
fn mix_sample_format(bits: u16, is_float: bool) -> crate::SampleFormat {
    use crate::SampleFormat::*;
    if is_float {
        Float
    } else {
        match bits {
            8 => U8,
            16 => S16,
            _ => S32,
        }
    }
}

// ── Negotiation: exclusive ───────────────────────────────────────────────────

/// One exact device format an exclusive-mode client may take: the fields an
/// exclusive `IsFormatSupported` probe (`try_format_exclusive`,
/// `ao_wasapi_utils.c:376`) actually compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExclusiveCandidate {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u32,
    /// Container width in bits.
    pub bits_per_sample: u16,
    /// IEEE-float (`true`) vs PCM-integer (`false`) subtype.
    pub is_float: bool,
}

/// Common rates probed first, in mpv's order (`search_samplerates`,
/// `ao_wasapi_utils.c:406-409`): the popular rates head the table so the
/// search settles early.
const EXCLUSIVE_PROBE_RATES: [u32; 13] = [
    48000, 44100, 96000, 88200, 192000, 176400, 32000, 22050, 11025, 8000, 16000, 352800, 384000,
];

/// Channel counts probed as layouts run out, head-first in mpv's layout order
/// (`search_channels`: stereo, 5.1, 7.1, …, mono, …).
const EXCLUSIVE_FALLBACK_CHANNELS: [u32; 4] = [2, 6, 8, 1];

/// Sample-format preference within one (rate, channels) cell: float32 first
/// (the mpv convert target), then descending integer widths. The device probe
/// is authoritative; this only orders a synthetic supported-set walk.
const EXCLUSIVE_FORMAT_PREFERENCE: [(u16, bool); 4] =
    [(32, true), (32, false), (16, false), (8, false)];

/// Negotiate the exclusive-mode stream format over a synthetic set of device
/// formats, walking mpv's search order (`find_formats_exclusive`,
/// `ao_wasapi_utils.c:474+`): the requested format exact, then alternate
/// sample formats at the requested rate, then the common-rate table at the
/// requested channels, then fallback channel counts. Passthrough/DoP
/// bit-exactness (`S_AC3` lying, `S_DOP` refusal) is out of scope — the engine
/// moves PCM only, so every fallback stays PCM.
///
/// Returns the adopted [`AudioFormat`] (rate × channels × engine sample type
/// mapped from the winning cell), or [`AudioError`] when the request is
/// degenerate or nothing in `supported` fits.
pub fn negotiate_exclusive(
    requested: AudioFormat,
    supported: &[ExclusiveCandidate],
) -> Result<AudioFormat, AudioError> {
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
    let (req_bits, req_float) = engine_format_container(requested.format);

    // Tier 1 — the requested format exact.
    if let Some(hit) = supported.iter().find(|c| {
        c.sample_rate == requested.sample_rate
            && c.channels == requested.channels
            && c.bits_per_sample == req_bits
            && c.is_float == req_float
    }) {
        return Ok(adopt_exclusive(*hit));
    }
    // Tier 2 — same rate + channels, alternate sample formats.
    for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
        if (bits, is_float) == (req_bits, req_float) {
            continue;
        }
        if let Some(hit) = supported.iter().find(|c| {
            c.sample_rate == requested.sample_rate
                && c.channels == requested.channels
                && c.bits_per_sample == bits
                && c.is_float == is_float
        }) {
            return Ok(adopt_exclusive(*hit));
        }
    }
    // Tier 3 — same channels, common rates (requested rate first so an
    // unusual-but-supported rate still wins over the table).
    let mut rates = vec![requested.sample_rate];
    rates.extend(
        EXCLUSIVE_PROBE_RATES
            .iter()
            .copied()
            .filter(|r| *r != requested.sample_rate),
    );
    for rate in rates.iter().copied() {
        for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
            if let Some(hit) = supported.iter().find(|c| {
                c.sample_rate == rate
                    && c.channels == requested.channels
                    && c.bits_per_sample == bits
                    && c.is_float == is_float
            }) {
                return Ok(adopt_exclusive(*hit));
            }
        }
    }
    // Tier 4 — fallback channel counts × rates × formats.
    for channels in EXCLUSIVE_FALLBACK_CHANNELS {
        if channels == requested.channels {
            continue;
        }
        for rate in rates.iter().copied() {
            for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
                if let Some(hit) = supported.iter().find(|c| {
                    c.sample_rate == rate
                        && c.channels == channels
                        && c.bits_per_sample == bits
                        && c.is_float == is_float
                }) {
                    return Ok(adopt_exclusive(*hit));
                }
            }
        }
    }
    Err(AudioError::Init(
        "no supported exclusive-mode format covers the request".to_owned(),
    ))
}

/// Engine sample type → exclusive probe cell (width + floatness). Planar
/// formats probe as their packed width: `write` interleaves on stage.
fn engine_format_container(format: crate::SampleFormat) -> (u16, bool) {
    use crate::SampleFormat::*;
    match format {
        U8 | U8Planar => (8, false),
        S16 | S16Planar => (16, false),
        S32 | S32Planar => (32, false),
        Float | FloatPlanar => (32, true),
        Double | DoublePlanar => (64, true),
    }
}

/// Exclusive probe cell → adopted engine format (device-rate PCM the caller
/// converts into).
fn adopt_exclusive(hit: ExclusiveCandidate) -> AudioFormat {
    AudioFormat {
        sample_rate: hit.sample_rate,
        channels: hit.channels,
        format: mix_sample_format(hit.bits_per_sample, hit.is_float),
    }
}

// ── Feed planner (ports thread_feed padding branches) ────────────────────────

/// How many frames to commit on one feed wake: a direct port of mpv's
/// `thread_feed` (`ao_wasapi.c:88-149`) minus the COM calls, so the branch
/// structure is headless-testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedPlan {
    /// Frames to `GetBuffer`/`ReleaseBuffer` this wake (`0` = nothing to do).
    pub frames_to_fill: u32,
    /// Exclusive-mode catch-up: re-feed immediately instead of waiting for
    /// the next event (mpv's `refill` return).
    pub refill_immediately: bool,
}

/// Plan one feed wake from the device buffer size and current padding.
///
/// * Shared: one ring of `buffer_frames`; never overwrite unplayed samples,
///   so fill `buffer − padding` and skip when `buffer ≤ padding`.
/// * Exclusive: whole buffers are exchanged; skip when two full buffers are
///   already queued (`padding ≥ 2 × buffer`), and re-feed immediately when
///   less than one full buffer is queued (`padding < buffer`) so WASAPI's
///   event pacing cannot cascade into underruns.
pub fn plan_feed(mode: WasapiShareMode, buffer_frames: u32, padding: u32) -> FeedPlan {
    match mode {
        WasapiShareMode::Shared => {
            if buffer_frames <= padding {
                FeedPlan {
                    frames_to_fill: 0,
                    refill_immediately: false,
                }
            } else {
                FeedPlan {
                    frames_to_fill: buffer_frames - padding,
                    refill_immediately: false,
                }
            }
        }
        WasapiShareMode::Exclusive => {
            if padding >= 2 * buffer_frames {
                FeedPlan {
                    frames_to_fill: 0,
                    refill_immediately: false,
                }
            } else {
                FeedPlan {
                    frames_to_fill: buffer_frames,
                    refill_immediately: padding < buffer_frames,
                }
            }
        }
    }
}

// ── Delay math (ports get_device_delay core) ─────────────────────────────────

/// Device delay in seconds from committed vs played sample counts: the
/// `(sample_count − position) / rate` core of mpv's `get_device_delay`
/// (`ao_wasapi.c:39-58`). Saturates at zero when the clock runs ahead (mpv
/// logs an underrun there instead of reporting negative delay). The QPC
/// staleness correction mpv applies on top is box-tunable on real hardware
/// and intentionally not modeled here.
pub fn device_delay_seconds(committed_samples: u64, played_samples: u64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        0.0
    } else {
        committed_samples.saturating_sub(played_samples) as f64 / sample_rate as f64
    }
}

// ── Sample conversion + staging (platform-independent) ───────────────────────

/// Decode one native-endian sample to `f32`. Same layout contract as
/// `cpal_backend` (packed = interleaved, planar = plane-concatenated,
/// short-data tail = silence); duplicated locally so the `wasapi` feature
/// stays independent of `cpal-output`.
fn decode_sample(data: &[u8], byte_idx: usize, fmt: crate::SampleFormat) -> f32 {
    use crate::SampleFormat::*;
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

/// Decode one frame to planar `f32` in the frame's own channel layout.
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

/// Mix planar f32 to `out_channels`: identity, mono broadcast, stereo-average
/// downmix, else copy-then-silence/drop. Same naive interim as `cpal_backend`.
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

/// Linear-interpolation resampler carrying fractional position across frames.
/// Interim quality (documented in the module docs); the state that must
/// survive `push_frame` boundaries is the source rate, the fractional cursor,
/// and one previous sample per channel.
#[derive(Debug)]
struct LinearResampler {
    src_rate: u32,
    dst_rate: u32,
    /// Cursor in source-frame units into the not-yet-consumed input,
    /// carried across `push_frame` calls (`[0, step)` on entry).
    pos: f64,
}

impl LinearResampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            src_rate,
            dst_rate,
            pos: 0.0,
        }
    }

    /// Resample one planar chunk (device-channel layout), appending
    /// interleaved device-rate frames to `queue`. Returns frames produced.
    fn push(&mut self, mixed: &[Vec<f32>], channels: usize, queue: &mut VecDeque<f32>) -> u64 {
        if mixed.is_empty() || channels == 0 {
            return 0;
        }
        let n_in = mixed[0].len();
        if self.src_rate == self.dst_rate {
            for f in 0..n_in {
                for ch in 0..channels {
                    queue.push_back(mixed[ch][f]);
                }
            }
            self.pos = 0.0;
            return n_in as u64;
        }
        let step = self.src_rate as f64 / self.dst_rate as f64;
        let mut produced = 0u64;
        let mut cursor = self.pos;
        loop {
            if cursor >= n_in as f64 {
                break;
            }
            let i0 = cursor.floor() as usize;
            let frac = (cursor - i0 as f64) as f32;
            // Tail clamp: the final source frame holds (rather than reading
            // past the chunk); the fractional cursor carries the phase into
            // the next chunk, so no sample is skipped or repeated.
            let i1 = (i0 + 1).min(n_in - 1);
            for ch in 0..channels {
                let a = mixed[ch][i0];
                let b = mixed[ch][i1];
                queue.push_back(a + (b - a) * frac);
            }
            produced += 1;
            cursor += step;
        }
        self.pos = cursor - n_in as f64;
        produced
    }
}

/// Device-rate staging queue: converted/mixed/resampled interleaved f32 plus
/// produced/consumed accounting. Platform-independent; the Windows feed
/// worker drains it into `GetBuffer` memory, and every path is headless-testable.
#[derive(Debug)]
struct WasapiStaging {
    rate: u32,
    channels: usize,
    queue: VecDeque<f32>,
    resampler: Option<LinearResampler>,
}

impl WasapiStaging {
    // Live construction is the Windows `init` path; headless construction is
    // unit tests — same rule as `drain_frames` below.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate,
            channels,
            queue: VecDeque::new(),
            resampler: None,
        }
    }

    fn push_frame(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        if frame.sample_rate == 0 {
            return Err(AudioError::Write("frame has 0 Hz sample rate".to_owned()));
        }
        if self.rate == 0 || self.channels == 0 {
            return Err(AudioError::Write("staging has no device format".to_owned()));
        }
        let planar = frame_to_planar_f32(frame)?;
        let mixed = mix_channels(planar, self.channels);
        if mixed.is_empty() {
            return Err(AudioError::Write("frame has 0 channels".to_owned()));
        }
        let rebuild = self
            .resampler
            .as_ref()
            .map(|r| r.src_rate != frame.sample_rate || r.dst_rate != self.rate)
            .unwrap_or(true);
        if rebuild {
            self.resampler = Some(LinearResampler::new(frame.sample_rate, self.rate));
        }
        let conv = self.resampler.as_mut().expect("just built");
        conv.push(&mixed, self.channels, &mut self.queue);
        Ok(())
    }

    /// Pop up to `frames` device frames, padding shortfall with equilibrium
    /// silence (mpv emits silence past the queued region rather than failing
    /// the `ReleaseBuffer`). Returns the samples plus the underrun frame
    /// count so the feeder can account it.
    // Live use is the Windows feed worker; headless use is unit tests, so
    // allow the headless-normal-build dead-code lint explicitly.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn drain_frames(&mut self, frames: u32) -> (Vec<f32>, u64) {
        let channels = self.channels.max(1);
        let want = frames as usize * channels;
        // Frames actually on hand (pre-drain length — the output is always
        // padded to `want`, so the shortfall must be measured first).
        let have_frames = (self.queue.len().min(want) / channels) as u64;
        let mut out = Vec::with_capacity(want);
        for _ in 0..want {
            out.push(self.queue.pop_front().unwrap_or(0.0));
        }
        (out, frames as u64 - have_frames)
    }

    fn queued_frames(&self) -> u64 {
        self.queue.len() as u64 / self.channels.max(1) as u64
    }

    fn clear(&mut self) {
        self.queue.clear();
        self.resampler = None;
    }
}

// ── Shared pump state ────────────────────────────────────────────────────────

/// State shared between the backend handle and the Windows feed worker:
/// staged audio plus the two commit counters (`sample_count` and the clock
/// position, both in device samples) behind which `get_state` computes delay.
/// Platform-independent so headless tests drive the exact accounting the live
/// backend reports.
#[derive(Debug)]
struct PumpState {
    staging: Mutex<WasapiStaging>,
    /// Frames handed to the device (`sample_count` analog, mpv `ao_wasapi.c`).
    committed: AtomicU64,
    /// Frames the device clock reports as played (`IAudioClock` position).
    played: AtomicU64,
}

impl PumpState {
    // Live construction is the Windows `init` path; headless construction is
    // unit tests — same rule as the staging helpers.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            staging: Mutex::new(WasapiStaging::new(rate, channels)),
            committed: AtomicU64::new(0),
            played: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, WasapiStaging>, AudioError> {
        self.staging
            .lock()
            .map_err(|_| AudioError::Write("audio staging lock poisoned".to_owned()))
    }
}

// ── COM apartment ownership (platform-independent) ──────────────────────────

/// `CoInitializeEx` outcomes as raw `i32` so the classification stays
/// headless-testable where the `windows` crate does not compile (Linux CI).
/// Values from `winerror.h` / `objbase.h`.
#[cfg_attr(not(windows), allow(dead_code))]
const COINIT_S_OK_I32: i32 = 0; // S_OK: this call initialized the apartment.
#[cfg_attr(not(windows), allow(dead_code))]
const COINIT_S_FALSE_I32: i32 = 1; // S_FALSE: already MTA — still refcounted.
/// `RPC_E_CHANGED_MODE` (0x80010106): the thread already lives in an
/// incompatible apartment (STA). The concrete trigger is winit's
/// `OleInitialize` for drag-and-drop (`winit-0.30 window.rs
/// `create_window_data`, default-on): the player harness creates its window
/// — STA-initializing the event-loop thread — *before* calling
/// `engine_load_file` on that same thread, so selection-time
/// `CoInitializeEx(MTA)` deterministically fails there. mpv never hits
/// this: it CoInits only threads it owns (its audio thread), never a
/// foreign UI thread.
#[cfg_attr(not(windows), allow(dead_code))]
const RPC_E_CHANGED_MODE_I32: i32 = 0x80010106u32 as i32;

/// Who owns the COM apartment after [`classify_coinit_hresult`].
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoinitOwnership {
    /// `S_OK`/`S_FALSE`: this call (re)entered MTA — the caller must
    /// `CoUninitialize` exactly once on this thread.
    Owned,
    /// `RPC_E_CHANGED_MODE`: a foreign STA owner lives here (see above) —
    /// proceed as a guest (synchronous endpoint queries marshal fine) and
    /// NEVER `CoUninitialize` (that would tear down someone else's STA).
    Guest,
}

/// Classify a raw `CoInitializeEx` `HRESULT`: success-carrying values map to
/// their teardown obligation, everything else is a hard failure. Pure so
/// Linux CI pins the contract (the `windows` `HRESULT` type never leaves
/// `win32`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn classify_coinit_hresult(hr: i32) -> Result<CoinitOwnership, ()> {
    match hr {
        COINIT_S_OK_I32 | COINIT_S_FALSE_I32 => Ok(CoinitOwnership::Owned),
        RPC_E_CHANGED_MODE_I32 => Ok(CoinitOwnership::Guest),
        _ => Err(()),
    }
}

// ── Windows COM bring-up (cfg-gated; box-gated validation) ──────────────────

#[cfg(windows)]
mod win32 {
    //! Live WASAPI handles over the `wasapi` crate (v0.26.0). Every function
    //! here needs real hardware; the pure decision inputs (mix format, probe
    //! outcomes, padding) stay in the platform-independent layer above so
    //! Linux CI still covers the logic. The per-item replacement map lives in
    //! the module header above.

    use wasapi::{
        calculate_period_100ns, deinitialize, initialize_mta, AudioClient, AudioClock,
        AudioRenderClient, DeviceEnumerator, Direction, Handle, SampleType, ShareMode, StreamMode,
        WasapiError, WaveFormat,
    };
    use wasapi::{
        SPEAKER_BACK_LEFT, SPEAKER_BACK_RIGHT, SPEAKER_FRONT_CENTER, SPEAKER_FRONT_LEFT,
        SPEAKER_FRONT_RIGHT, SPEAKER_LOW_FREQUENCY, SPEAKER_SIDE_LEFT, SPEAKER_SIDE_RIGHT,
    };
    use windows::Win32::Media::Audio::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED;

    use super::{ExclusiveCandidate, WasapiMixFormat, WasapiShareMode};
    use crate::{AudioDeviceInfo, AudioError, AudioFormat};

    /// Tag a `wasapi`-crate failure with the COM call it came from, keeping
    /// the HRESULT text (`WasapiError::Windows` displays code + message).
    fn init_err(ctx: &str, e: WasapiError) -> AudioError {
        AudioError::Init(format!("WASAPI {ctx} failed: {e}"))
    }

    /// Rebuild a stream [`WaveFormat`] from mix-container values with adopted
    /// channels and recomputed block metrics (mpv
    /// `change_waveformat_channels`).
    fn stream_format(mix_wf: &WaveFormat, sample_type: SampleType, channels: u32) -> WaveFormat {
        WaveFormat::new(
            mix_wf.get_bitspersample() as usize,
            mix_wf.get_validbitspersample() as usize,
            &sample_type,
            mix_wf.get_samplespersec() as usize,
            channels as usize,
            None,
        )
    }

    /// Probe one channel count at the mix rate in shared mode (mpv's
    /// `IsFormatSupported(SHARED, try_format)` call,
    /// `ao_wasapi_utils.c:528`): `Ok(None)` (`S_OK`) → keep the requested
    /// channels, `Ok(Some(closest))` (`S_FALSE`) → adopt the closest match's
    /// channels, anything else → fall back to the mix channels wholesale.
    fn probe_shared_channels(
        client: &AudioClient,
        mix_wf: &WaveFormat,
        sample_type: SampleType,
        mix: WasapiMixFormat,
        requested_channels: u32,
    ) -> u32 {
        let try_fmt = stream_format(mix_wf, sample_type, requested_channels);
        match client.is_supported(&try_fmt, &ShareMode::Shared) {
            Ok(None) => requested_channels,
            Ok(Some(closest)) => {
                let channels = closest.get_nchannels() as u32;
                if channels != 0 {
                    channels
                } else {
                    mix.channels
                }
            }
            Err(_) => mix.channels,
        }
    }

    /// Full shared-mode negotiation over the live device: mix → probe →
    /// [`super::negotiate_shared`], returning the stream format to initialize
    /// plus the adopted engine format (mpv `find_formats_shared`,
    /// `ao_wasapi_utils.c:500-560`).
    fn find_shared_format(
        client: &AudioClient,
        requested: AudioFormat,
    ) -> Result<(WaveFormat, AudioFormat), AudioError> {
        let mix_wf = client
            .get_mixformat()
            .map_err(|e| init_err("GetMixFormat", e))?;
        let sample_type = mix_wf.get_subformat().map_err(|e| {
            AudioError::Init(format!("WASAPI mix format subformat unsupported: {e}"))
        })?;
        let mix = WasapiMixFormat {
            sample_rate: mix_wf.get_samplespersec(),
            channels: mix_wf.get_nchannels() as u32,
            bits_per_sample: mix_wf.get_bitspersample(),
            is_float: sample_type == SampleType::Float,
        };
        let channels = probe_shared_channels(client, &mix_wf, sample_type, mix, requested.channels);
        let adopted = super::negotiate_shared(requested, mix, channels == requested.channels)?;
        Ok((
            stream_format(&mix_wf, sample_type, adopted.channels),
            adopted,
        ))
    }

    /// Standard channel mask for an exclusive candidate (`dwChannelMask`):
    /// mono/stereo/5.1/7.1 per `ksmedia.h`; anything else is silence-mapped
    /// (mask 0 = "no speaker positions assumed"). Values are byte-identical
    /// to the old raw-`windows` version; only the constant source moved to
    /// the crate's re-exports.
    fn channel_mask(channels: u32) -> u32 {
        match channels {
            1 => SPEAKER_FRONT_CENTER,
            2 => SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
            6 => {
                SPEAKER_FRONT_LEFT
                    | SPEAKER_FRONT_RIGHT
                    | SPEAKER_FRONT_CENTER
                    | SPEAKER_LOW_FREQUENCY
                    | SPEAKER_BACK_LEFT
                    | SPEAKER_BACK_RIGHT
            }
            8 => {
                SPEAKER_FRONT_LEFT
                    | SPEAKER_FRONT_RIGHT
                    | SPEAKER_FRONT_CENTER
                    | SPEAKER_LOW_FREQUENCY
                    | SPEAKER_BACK_LEFT
                    | SPEAKER_BACK_RIGHT
                    | SPEAKER_SIDE_LEFT
                    | SPEAKER_SIDE_RIGHT
            }
            _ => 0,
        }
    }

    /// Negotiate the exclusive device format, walking the same search order
    /// as [`super::negotiate_exclusive`] but probing the live device instead
    /// of a synthetic set: exact → sample formats → common rates → fallback
    /// channels (mpv `find_formats_exclusive`, `ao_wasapi_utils.c:474-498`;
    /// each cell is `try_format_exclusive`, `:376-385`).
    pub(super) fn find_exclusive_format(
        client: &AudioClient,
        requested: AudioFormat,
    ) -> Result<(WaveFormat, AudioFormat), AudioError> {
        use super::{
            EXCLUSIVE_FALLBACK_CHANNELS, EXCLUSIVE_FORMAT_PREFERENCE, EXCLUSIVE_PROBE_RATES,
        };
        let try_cell = |rate: u32, channels: u32, bits: u16, is_float: bool| {
            let sample_type = if is_float {
                SampleType::Float
            } else {
                SampleType::Int
            };
            // Field-identical to the old `build_exclusive_format`
            // (`set_waveformat`, `ao_wasapi_utils.c:192-218`).
            let fmt = WaveFormat::new(
                bits as usize,
                bits as usize,
                &sample_type,
                rate as usize,
                channels as usize,
                Some(channel_mask(channels)),
            );
            if client.is_supported(&fmt, &ShareMode::Exclusive).is_ok() {
                Some((
                    fmt,
                    super::adopt_exclusive(ExclusiveCandidate {
                        sample_rate: rate,
                        channels,
                        bits_per_sample: bits,
                        is_float,
                    }),
                ))
            } else {
                None
            }
        };
        let (req_bits, req_float) = super::engine_format_container(requested.format);
        // Tier 1 — exact.
        if let Some(hit) = try_cell(
            requested.sample_rate,
            requested.channels,
            req_bits,
            req_float,
        ) {
            return Ok(hit);
        }
        // Tier 2 — alternate sample formats.
        for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
            if (bits, is_float) == (req_bits, req_float) {
                continue;
            }
            if let Some(hit) = try_cell(requested.sample_rate, requested.channels, bits, is_float) {
                return Ok(hit);
            }
        }
        // Tier 3 — common rates at the requested channels.
        let mut rates = vec![requested.sample_rate];
        rates.extend(
            EXCLUSIVE_PROBE_RATES
                .iter()
                .copied()
                .filter(|r| *r != requested.sample_rate),
        );
        for rate in rates.iter().copied() {
            for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
                if let Some(hit) = try_cell(rate, requested.channels, bits, is_float) {
                    return Ok(hit);
                }
            }
        }
        // Tier 4 — fallback channels.
        for channels in EXCLUSIVE_FALLBACK_CHANNELS {
            if channels == requested.channels {
                continue;
            }
            for rate in rates.iter().copied() {
                for (bits, is_float) in EXCLUSIVE_FORMAT_PREFERENCE {
                    if let Some(hit) = try_cell(rate, channels, bits, is_float) {
                        return Ok(hit);
                    }
                }
            }
        }
        Err(AudioError::Init(
            "no supported exclusive-mode format covers the request".to_owned(),
        ))
    }

    /// Event-driven stream modes: shared takes `buffer_duration_hns = 0`
    /// (durations `0/0` per Microsoft, `fix_format`); exclusive takes the
    /// default device period (the `opt_exclusive_buffer == 0` branch — no
    /// custom-duration plumbing in v1). `autoconvert: false` keeps the old
    /// flags (`EVENTCALLBACK` only, no `AUTOCONVERTPCM`).
    fn initial_stream_mode(
        client: &AudioClient,
        mode: WasapiShareMode,
    ) -> Result<StreamMode, AudioError> {
        if !mode.is_exclusive() {
            return Ok(StreamMode::EventsShared {
                autoconvert: false,
                buffer_duration_hns: 0,
            });
        }
        let (def, _min) = client
            .get_device_period()
            .map_err(|e| init_err("GetDevicePeriod", e))?;
        if def <= 0 {
            return Err(AudioError::Init(
                "WASAPI default device period is 0".to_owned(),
            ));
        }
        Ok(StreamMode::EventsExclusive { period_hns: def })
    }

    /// `initialize_client` + `GetBufferSize`, with the align-hack retry
    /// (`fix_format`): on `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`, re-derive the
    /// period from the returned frame count with
    /// [`calculate_period_100ns`](wasapi::calculate_period_100ns) and
    /// initialize once more on a fresh client (the crate forbids `Initialize`
    /// twice on one client; the crate's `playnoise_exclusive` example takes
    /// the same fresh-client path, with the same outward outcome).
    fn initialize_client(
        device_client: &mut AudioClient,
        fresh_client: impl FnOnce() -> Result<AudioClient, AudioError>,
        mode: WasapiShareMode,
        format: &WaveFormat,
    ) -> Result<u32, AudioError> {
        // Keep the (share, flags) pair visible: the `StreamMode` selects both
        // the share branch and the `EVENTCALLBACK` event model.
        let stream_mode = initial_stream_mode(device_client, mode)?;
        match device_client.initialize_client(format, &Direction::Render, &stream_mode) {
            Ok(()) => {}
            Err(WasapiError::Windows(w))
                if mode.is_exclusive() && w.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED =>
            {
                // Align hack: query the (unaligned) size the device wants
                // and re-derive the period from it.
                let frames = device_client
                    .get_buffer_size()
                    .map_err(|e| init_err("GetBufferSize", e))?;
                let retry =
                    calculate_period_100ns(frames as i64, format.get_samplespersec() as i64);
                let mut retry_client = fresh_client()?;
                retry_client
                    .initialize_client(
                        format,
                        &Direction::Render,
                        &StreamMode::EventsExclusive { period_hns: retry },
                    )
                    .map_err(|e| init_err("Initialize (aligned)", e))?;
                *device_client = retry_client;
            }
            Err(e) => {
                return Err(init_err("Initialize", e));
            }
        }
        device_client
            .get_buffer_size()
            .map_err(|e| init_err("GetBufferSize", e))
    }

    /// Full shared/exclusive bring-up returning the adopted format, the
    /// device buffer size, and the client/event handles. Render + clock
    /// services are verified here (fail fast at `init`, like mpv) but owned
    /// by the feed worker while it runs — `start` re-acquires them from the
    /// client, which also keeps start-after-reset correct.
    pub(super) struct OpenedDevice {
        pub adopted: AudioFormat,
        pub buffer_frames: u32,
        pub client: AudioClient,
        pub event: Handle,
    }

    pub(super) fn open_device(
        mode: WasapiShareMode,
        requested: AudioFormat,
    ) -> Result<OpenedDevice, AudioError> {
        // mpv `ao_wasapi_utils.c` device-open sequence: enumerator → default
        // endpoint → `Activate`. The `Device` lives as long as the client
        // needs it (COM refcounting keeps the endpoint alive underneath).
        let enumerator = DeviceEnumerator::new().map_err(|e| init_err("enumerator create", e))?;
        let device = enumerator
            .get_default_device(&Direction::Render)
            .map_err(|e| init_err("default endpoint", e))?;
        let mut client = device
            .get_iaudioclient()
            .map_err(|e| init_err("IAudioClient activate", e))?;
        let (format, adopted) = if mode.is_exclusive() {
            find_exclusive_format(&client, requested)?
        } else {
            find_shared_format(&client, requested)?
        };
        let buffer_frames = initialize_client(
            &mut client,
            || {
                device
                    .get_iaudioclient()
                    .map_err(|e| init_err("IAudioClient activate (aligned retry)", e))
            },
            mode,
            &format,
        )?;
        if buffer_frames == 0 {
            return Err(AudioError::Init(
                "WASAPI GetBufferSize returned 0".to_owned(),
            ));
        }
        // Verify both services now (fail fast at `init`, like mpv);
        // the worker re-acquires them from the client at `start`.
        let _ = client
            .get_audiorenderclient()
            .map_err(|e| init_err("render-client service", e))?;
        let _ = client
            .get_audioclock()
            .map_err(|e| init_err("clock service", e))?;
        let event = client
            .set_get_eventhandle()
            .map_err(|e| init_err("event-handle setup", e))?;
        Ok(OpenedDevice {
            adopted,
            buffer_frames,
            client,
            event,
        })
    }

    /// COM apartment setup for one thread (`initialize_mta`, mpv
    /// `ao_wasapi.c:init`). `S_OK`/`S_FALSE` (already MTA) return
    /// [`Owned`](super::CoinitOwnership::Owned); `RPC_E_CHANGED_MODE` (the
    /// thread is already STA — winit's `OleInitialize` on the player
    /// event-loop thread, which runs before `engine_load_file`) returns
    /// [`Guest`](super::CoinitOwnership::Guest) instead of failing: the
    /// caller proceeds on the foreign apartment and must skip
    /// [`co_uninit`]. Anything else fails honestly. The crate leaves this
    /// caller-responsibility exactly where the raw code had it (see
    /// `AudioClient::from_iaudioclient` docs), so the guest contract is
    /// unchanged — only the call moved.
    pub(super) fn co_init() -> Result<super::CoinitOwnership, AudioError> {
        let hr = initialize_mta();
        match super::classify_coinit_hresult(hr.0) {
            Ok(super::CoinitOwnership::Guest) => {
                tracing::debug!(
                    "WASAPI probe: thread already STA (foreign COM owner); continuing as guest"
                );
                Ok(super::CoinitOwnership::Guest)
            }
            Ok(owned) => Ok(owned),
            Err(()) => Err(AudioError::Init(format!(
                "WASAPI CoInitializeEx failed: {hr:?}"
            ))),
        }
    }

    /// Balanced teardown for [`co_init`]. Only call with
    /// [`Owned`](super::CoinitOwnership::Owned) on the same thread — a
    /// `Guest` must never uninitialize someone else's apartment.
    pub(super) fn co_uninit() {
        deinitialize();
    }

    /// Feed-worker state: COM handles owned by the worker thread plus the
    /// shared pump both sides account through.
    pub(super) struct WorkerState {
        pub client: AudioClient,
        pub render: AudioRenderClient,
        pub clock: AudioClock,
        pub clock_frequency: u64,
        pub event: Handle,
        pub mode: WasapiShareMode,
        pub buffer_frames: u32,
        pub sample_rate: u32,
        pub channels: usize,
        pub pump: Arc<super::PumpState>,
    }

    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    /// One feed wake: padding → plan → `write_to_device` → commit. Returns
    /// the frames committed, or `None` when a hard device error asks the
    /// worker to stop (mpv requests an AO reload there; we surface it as
    /// silence plus a warn log and keep the client usable). Counts into
    /// `tel` so the box can tell feeding from quiet from dead.
    fn feed_once(st: &WorkerState, tel: &mut WorkerTelemetry) -> Option<u32> {
        let padding = st.client.get_current_padding().unwrap_or(u32::MAX);
        let plan = super::plan_feed(st.mode, st.buffer_frames, padding);
        if plan.frames_to_fill == 0 {
            refresh_played(st);
            return Some(0);
        }
        tel.feeds += 1;
        let (samples, short) = match st.pump.lock() {
            Ok(mut staging) => staging.drain_frames(plan.frames_to_fill),
            Err(_) => (
                vec![0.0f32; plan.frames_to_fill as usize * st.channels],
                plan.frames_to_fill as u64,
            ),
        };
        if short > 0 {
            tel.underrun_frames += short;
            tracing::debug!(target: "engine_audio", "WASAPI underrun: {short} silent frames");
        }
        // Staging always drains interleaved f32 (planar→packed interleave on
        // `write`); view the samples as bytes for the device write. The
        // slice is valid for exactly `samples.len() * 4` bytes (f32 alignment
        // outranks u8, same lifetime as `samples`).
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(samples.as_ptr().cast(), samples.len() * 4) };
        match st
            .render
            .write_to_device(plan.frames_to_fill as usize, bytes, None)
        {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(target: "engine_audio", "WASAPI write_to_device failed: {e}");
                return None;
            }
        }
        st.pump
            .committed
            .fetch_add(plan.frames_to_fill as u64, Ordering::Release);
        tel.frames_filled += plan.frames_to_fill as u64;
        refresh_played(st);
        Some(plan.frames_to_fill)
    }

    /// Refresh the played-sample counter from `AudioClock` (the position
    /// half of `get_device_delay`): clock units → device samples with a u128
    /// multiply (mpv's overflow-careful `uint64_scale`).
    fn refresh_played(st: &WorkerState) {
        if st.clock_frequency == 0 || st.sample_rate == 0 {
            return;
        }
        if let Ok((pos, _)) = st.clock.get_position() {
            let played = (pos as u128 * st.sample_rate as u128 / st.clock_frequency as u128) as u64;
            st.pump
                .played
                .store(played.min(u64::MAX), Ordering::Release);
        }
    }

    /// Event-wait slice (ms): bounds shutdown latency and keeps the played
    /// counter fresh on quiet stretches.
    const FEED_WAIT_MS: u32 = 250;

    /// Feed-worker telemetry: cumulative counters, worker-thread-local (no
    /// atomics — nothing here crosses threads). Logged at debug on a
    /// heartbeat so the box can distinguish "never started" (no Start ack,
    /// feeds 0), "event quiet" (Start ack, signaled 0, quiet_slices growing),
    /// and "feeding silence" (frames growing, underruns growing) from logs
    /// alone. Pure counters: headless-safe, no device needed.
    #[derive(Debug, Default)]
    struct WorkerTelemetry {
        /// Event-wait loop iterations.
        iterations: u64,
        /// Waits that returned signaled (device wants data).
        signaled: u64,
        /// Timeout slices with no signal.
        quiet_slices: u64,
        /// `feed_once` executions that reached the device write.
        feeds: u64,
        /// Frames committed to the device (cumulative).
        frames_filled: u64,
        /// Silent frames emitted on staging underrun (cumulative).
        underrun_frames: u64,
    }

    /// Heartbeat cadence in wait slices (≈ this many × 250 ms): the worker
    /// summarizes itself this often even when the event stays quiet, so a
    /// live-but-quiet worker still proves liveness in the log.
    const TELEMETRY_HEARTBEAT_SLICES: u64 = 40;

    /// One heartbeat line: the full worker state in numbers. `started` /
    /// `paused` are the command-driven flags the transitions below mutate.
    fn log_heartbeat(tel: &WorkerTelemetry, started: bool, paused: bool) {
        tracing::debug!(
            target: "engine_audio",
            iterations = tel.iterations,
            started,
            paused,
            signaled = tel.signaled,
            quiet_slices = tel.quiet_slices,
            feeds = tel.feeds,
            frames_filled = tel.frames_filled,
            underrun_frames = tel.underrun_frames,
            "WASAPI worker heartbeat",
        );
    }

    /// Exclusive catch-up predicate, evaluated after a feed: re-enter the
    /// feed immediately while less than one full buffer is queued (mpv's
    /// `refill` return from `thread_feed`).
    fn needs_catch_up(st: &WorkerState) -> bool {
        st.mode.is_exclusive()
            && st
                .client
                .get_current_padding()
                .map(|p| p < st.buffer_frames)
                .unwrap_or(false)
    }
    /// The feed worker: mpv's audio thread (`wasapi_thread`), ported to a
    /// `std::thread`. Waits on the registered event in slices so shutdown
    /// stays responsive; re-feeds immediately when the exclusive planner
    /// asks for catch-up. COM is MTA-initialized on this thread (balanced
    /// `deinitialize` at the end).
    /// Apply one queued backend command. Returns `false` when the worker
    /// must exit (Shutdown).
    fn apply_cmd(
        st: &WorkerState,
        started: &mut bool,
        paused: &mut bool,
        cmd: super::WorkerCmd,
    ) -> bool {
        match cmd {
            super::WorkerCmd::Start => {
                if let Err(e) = st.client.start_stream() {
                    tracing::warn!(target: "engine_audio", "WASAPI Start failed: {e}");
                }
                *started = true;
                *paused = false;
                // Start-apply ack: the box telling "never started" from
                // "started but quiet" hinges on this line.
                tracing::debug!(target: "engine_audio", "WASAPI worker: Start applied, streaming live");
                true
            }
            super::WorkerCmd::SetPause(p) => {
                *paused = p;
                if p {
                    let _ = st.client.stop_stream();
                } else if *started {
                    // Unpausing a never-started client would start
                    // callbacks early (same guard as the backend side).
                    if let Err(e) = st.client.start_stream() {
                        tracing::warn!(target: "engine_audio", "WASAPI resume failed: {e}");
                    }
                }
                tracing::debug!(target: "engine_audio", "WASAPI worker: pause={p} applied");
                true
            }
            super::WorkerCmd::Reset => {
                let _ = st.client.stop_stream();
                let _ = st.client.reset_stream();
                tracing::debug!(target: "engine_audio", "WASAPI worker: Reset applied (Stop+Reset)");
                true
            }
            super::WorkerCmd::Shutdown => {
                tracing::debug!(target: "engine_audio", "WASAPI worker: Shutdown received, exiting");
                false
            }
        }
    }

    /// Drain all pending commands without blocking.
    fn poll_cmds(
        st: &WorkerState,
        rx: &std::sync::mpsc::Receiver<super::WorkerCmd>,
        started: &mut bool,
        paused: &mut bool,
    ) -> bool {
        while let Ok(cmd) = rx.try_recv() {
            if !apply_cmd(st, started, paused, cmd) {
                return false;
            }
        }
        true
    }

    /// The feed worker: mpv's audio thread (`wasapi_thread`), ported to a
    /// `std::thread`. Owns every COM object and the event (none cross to the
    /// backend thread); waits on the registered event in slices so commands
    /// and shutdown stay responsive; re-feeds immediately when the exclusive
    /// planner asks for catch-up. COM is MTA-initialized on this thread
    /// (balanced `deinitialize` at the end).
    pub(super) fn feed_worker(st: WorkerState, rx: std::sync::mpsc::Receiver<super::WorkerCmd>) {
        let ownership = match co_init() {
            Ok(o) => o,
            Err(e) => {
                // Was a silent early return: a worker that never enters its
                // loop leaves `start()` sends failing with no other trace.
                tracing::warn!(target: "engine_audio", "WASAPI worker: COM init failed, exiting before feed loop: {e}");
                return;
            }
        };
        let mut started = false;
        let mut paused = false;
        let mut tel = WorkerTelemetry::default();
        tracing::debug!(target: "engine_audio", "WASAPI worker: feed loop entered, awaiting Start");
        loop {
            if !poll_cmds(&st, &rx, &mut started, &mut paused) {
                break;
            }
            tel.iterations += 1;
            // `Ok` = the device signaled (old `WAIT_OBJECT_0`);
            // `EventTimeout` = the normal 250 ms timeout slice; any other
            // wait error degrades to the same slice with a debug log, exactly
            // as non-`WAIT_OBJECT_0` returns did.
            let waited = match st.event.wait_for_event(FEED_WAIT_MS) {
                Ok(()) => {
                    tel.signaled += 1;
                    true
                }
                Err(WasapiError::EventTimeout) => {
                    tel.quiet_slices += 1;
                    false
                }
                Err(e) => {
                    tel.quiet_slices += 1;
                    tracing::debug!(target: "engine_audio", "WASAPI event wait failed: {e}");
                    false
                }
            };
            if !poll_cmds(&st, &rx, &mut started, &mut paused) {
                break;
            }
            if tel.iterations % TELEMETRY_HEARTBEAT_SLICES == 0 {
                log_heartbeat(&tel, started, paused);
            }
            if !started || paused {
                // Not delivering: keep the clock fresh, feed nothing.
                refresh_played(&st);
                continue;
            }
            if !waited {
                // Timeout slice: keep the device clock fresh for delay math
                // even when the event stays quiet.
                refresh_played(&st);
                continue;
            }
            match feed_once(&st, &mut tel) {
                None => {
                    tracing::warn!(
                        target: "engine_audio",
                        feeds = tel.feeds,
                        frames_filled = tel.frames_filled,
                        "WASAPI worker: feed error, exiting feed loop (stream silent from here)",
                    );
                    break;
                }
                Some(_) if tel.feeds == 1 => {
                    // First-feed proof: the device accepted frames at least
                    // once (audible flow starts here, barring staging
                    // silence — see underrun_frames in the heartbeat).
                    tracing::debug!(
                        target: "engine_audio",
                        frames_filled = tel.frames_filled,
                        "WASAPI worker: first feed committed",
                    );
                }
                Some(_) => {}
            }
            // Exclusive catch-up: loop without waiting (mpv's `refill`). A
            // catch-up feed error exits the whole loop, not just the inner
            // one — re-waiting after a hard device error only spams.
            let mut feed_fatal = false;
            while needs_catch_up(&st) {
                if !poll_cmds(&st, &rx, &mut started, &mut paused) {
                    break;
                }
                if feed_once(&st, &mut tel).is_none() {
                    tracing::warn!(
                        target: "engine_audio",
                        feeds = tel.feeds,
                        frames_filled = tel.frames_filled,
                        "WASAPI worker: catch-up feed error, exiting feed loop",
                    );
                    feed_fatal = true;
                    break;
                }
            }
            if feed_fatal {
                break;
            }
        }
        let _ = st.client.stop_stream();
        // Final numbers: whatever ended the loop, the totals show whether
        // this worker ever fed (frames_filled 0 + started true = the box's
        // flat-meter signature — event quiet or Start never applied).
        log_heartbeat(&tel, started, paused);
        tracing::debug!(target: "engine_audio", "WASAPI worker: feed loop exited, stream stopped");
        // `event: Handle` closes itself on drop (`CloseHandle`); COM balance
        // below is the only manual teardown left.
        if ownership == super::CoinitOwnership::Owned {
            co_uninit();
        }
    }

    /// Worker entry: full bring-up on the worker thread (COM lives and dies
    /// here), handshake back to the backend, then the feed loop. Ports
    /// `wasapi_thread_init` + `fix_format` minus volume/session.
    pub(super) fn run_worker(
        mode: WasapiShareMode,
        requested: AudioFormat,
        cmd_rx: std::sync::mpsc::Receiver<super::WorkerCmd>,
        ready_tx: std::sync::mpsc::Sender<super::WorkerReady>,
    ) {
        let ownership = match co_init() {
            Ok(o) => o,
            Err(_) => {
                let _ = ready_tx.send(super::WorkerReady {
                    result: Err(AudioError::Init("WASAPI CoInitializeEx failed".to_owned())),
                });
                return;
            }
        };
        let opened = match open_device(mode, requested) {
            Ok(o) => o,
            Err(e) => {
                if ownership == super::CoinitOwnership::Owned {
                    co_uninit();
                }
                let _ = ready_tx.send(super::WorkerReady { result: Err(e) });
                return;
            }
        };
        let pump = Arc::new(super::PumpState::new(
            opened.adopted.sample_rate,
            opened.adopted.channels as usize,
        ));
        // Re-acquire the per-run services from the client for the worker's
        // own lifetime (fresh after any `Reset`, exactly when mpv re-feeds).
        let worker = {
            let render = match opened.client.get_audiorenderclient() {
                Ok(r) => r,
                Err(e) => {
                    if ownership == super::CoinitOwnership::Owned {
                        co_uninit();
                    }
                    let _ = ready_tx.send(super::WorkerReady {
                        result: Err(init_err("render-client service", e)),
                    });
                    return;
                }
            };
            let clock = match opened.client.get_audioclock() {
                Ok(c) => c,
                Err(e) => {
                    if ownership == super::CoinitOwnership::Owned {
                        co_uninit();
                    }
                    let _ = ready_tx.send(super::WorkerReady {
                        result: Err(init_err("clock service", e)),
                    });
                    return;
                }
            };
            let clock_frequency = clock.get_frequency().unwrap_or(0);
            WorkerState {
                client: opened.client,
                render,
                clock,
                clock_frequency,
                event: opened.event,
                mode,
                buffer_frames: opened.buffer_frames,
                sample_rate: opened.adopted.sample_rate,
                channels: opened.adopted.channels as usize,
                pump: pump.clone(),
            }
        };
        let sent = ready_tx.send(super::WorkerReady {
            result: Ok((opened.adopted, pump)),
        });
        if sent.is_err() {
            // Backend vanished during bring-up: unwind everything locally
            // (`Handle` and the COM clients drop themselves).
            let _ = worker.client.stop_stream();
            if ownership == super::CoinitOwnership::Owned {
                co_uninit();
            }
            return;
        }
        feed_worker(worker, cmd_rx);
        // Balance this thread's own init (#1); the feed loop balanced its
        // nested init (#2) before returning. Previously this leaked one
        // apartment reference per bring-up on the success path.
        if ownership == super::CoinitOwnership::Owned {
            co_uninit();
        }
    }

    /// Enumerate active render endpoints (mpv `list_devs` /
    /// `wasapi_list_devs`): id + default flag. Names come back as endpoint
    /// ids (friendly-name property-store lookup is deferred with volume).
    /// Only `DEVICE_STATE_ACTIVE` endpoints enumerate — disabled,
    /// unplugged, and not-present devices are invisible by design (mpv
    /// `create_enumerator` parity, `ao_wasapi_utils.c:858`); a box whose
    /// speakers sit on a disabled device correctly selects past WASAPI.
    /// Any failure yields an empty list, never a hard error — the same
    /// graceful rule as `cpal_backend::probe_output_devices`.
    pub(super) fn list_render_endpoints() -> Vec<AudioDeviceInfo> {
        // COM is per-thread: the backend thread never initializes it (the
        // worker owns its own apartment), so enumerate under this call's own
        // init — or as an STA guest when a foreign owner (winit drag-drop
        // `OleInitialize` on the player event-loop thread) got here first.
        // Every failure below is debug-logged with its HRESULT: an empty
        // list must be diagnosable as "no endpoints" vs "COM failed" from
        // the log alone.
        let ownership = match co_init() {
            Ok(o) => o,
            Err(e) => {
                tracing::debug!(error = %e, "WASAPI endpoint probe: COM init failed");
                return Vec::new();
            }
        };
        let out = enumerate_endpoints();
        if ownership == super::CoinitOwnership::Owned {
            co_uninit();
        }
        out
    }

    fn enumerate_endpoints() -> Vec<AudioDeviceInfo> {
        let enumerator = match DeviceEnumerator::new() {
            Ok(e) => e,
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "WASAPI endpoint probe: DeviceEnumerator::new failed"
                );
                return Vec::new();
            }
        };
        let default_id = enumerator
            .get_default_device(&Direction::Render)
            .and_then(|d| d.get_id())
            .unwrap_or_default();
        let collection = match enumerator.get_device_collection(&Direction::Render) {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "WASAPI endpoint probe: get_device_collection(Render) failed"
                );
                return Vec::new();
            }
        };
        let count = collection.get_nbr_devices().unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..count {
            let device = match collection.get_device_at_index(i) {
                Ok(d) => d,
                Err(_) => continue,
            };
            let id = device.get_id().unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            out.push(AudioDeviceInfo {
                is_default: id == default_id,
                name: id.clone(),
                id,
            });
        }
        if !out.is_empty() && !out.iter().any(|d| d.is_default) {
            out[0].is_default = true;
        }
        tracing::debug!(
            endpoints = out.len(),
            has_default = out.iter().any(|d| d.is_default),
            "WASAPI endpoint probe done"
        );
        out
    }
}

// ── WasapiBackend ────────────────────────────────────────────────────────────

/// Native Windows output backend: shared-mode WASAPI first (primary),
/// exclusive-mode opt-in.
///
/// Lifecycle mirrors the trait contract: `init` opens the default render
/// endpoint and echoes the adopted format; `write` stages converted audio
/// (never starts playback); `start` starts the client and the event-driven
/// feed worker; `get_state` reports the delay-exposing clock (`staged +
/// committed − played`, the two terms mpv adds in `thread_feed`).
///
/// Off Windows the backend still constructs and runs the lifecycle, but
/// `init` fails gracefully with [`AudioError::Init`] and `list_devs` is
/// empty — the headless contract the unit tests pin.
pub struct WasapiBackend {
    mode: WasapiShareMode,
    adopted: Option<AudioFormat>,
    playing: bool,
    paused: bool,
    pump: Option<Arc<PumpState>>,
    /// Feed-worker handle (Windows only). The worker owns every COM object
    /// and the event `Handle` — the `wasapi`-crate wrappers hold the raw
    /// `!Send` COM pointers, so none can ever live here; only the command
    /// sender + join handle cross the thread boundary, which is what keeps
    /// this backend `Send`.
    #[cfg(windows)]
    worker: Option<WorkerCtl>,
}

// ── Worker protocol (Windows only; plain `Send` values across threads) ───────

/// Commands from the backend handle to the feed worker.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerCmd {
    /// `IAudioClient::Start` + begin feeding on event wakes.
    Start,
    /// Hardware `Stop` / conditional `Start` (mpv `thread_pause/unpause`).
    SetPause(bool),
    /// Hardware `Stop` + `Reset` (mpv `thread_reset`); staging is cleared
    /// synchronously by the caller, the device asynchronously here.
    Reset,
    /// Stop the client, close the event, `CoUninitialize`, exit.
    Shutdown,
}

/// The worker handle kept on the backend: a command sender plus the join
/// handle. Both are `Send`; no COM crosses the thread boundary.
#[cfg(windows)]
struct WorkerCtl {
    tx: std::sync::mpsc::Sender<WorkerCmd>,
    join: std::thread::JoinHandle<()>,
}

/// Bring-up handshake from the worker: the negotiated format plus the shared
/// pump it feeds from. Both are `Send`.
#[cfg(windows)]
struct WorkerReady {
    result: Result<(AudioFormat, Arc<PumpState>), AudioError>,
}

impl WasapiBackend {
    /// Create an uninitialized backend in shared mode (`init` opens the
    /// default render endpoint).
    pub fn new() -> Self {
        Self::with_mode(WasapiShareMode::Shared)
    }

    /// Create an uninitialized backend in `mode` (exclusive = opt-in
    /// low-latency path; audible proof is box-gated).
    pub fn with_mode(mode: WasapiShareMode) -> Self {
        Self {
            mode,
            adopted: None,
            playing: false,
            paused: false,
            pump: None,
            #[cfg(windows)]
            worker: None,
        }
    }

    /// The share mode this backend was created with.
    pub fn mode(&self) -> WasapiShareMode {
        self.mode
    }

    /// Lock the staging queue, mapping absence (pre-`init`) and poisoning to
    /// write errors — mirroring `CpalBackend::lock`.
    fn lock(&self) -> Result<MutexGuard<'_, WasapiStaging>, AudioError> {
        self.pump
            .as_ref()
            .ok_or_else(|| AudioError::Write("backend not initialized".to_owned()))?
            .lock()
    }

    /// Shut the feed worker down and wait for it (idempotent; Windows only).
    /// After this returns no worker thread exists and no COM is held.
    #[cfg(windows)]
    fn teardown_worker(&mut self) {
        if let Some(ctl) = self.worker.take() {
            // Best effort: a dead worker must not fail teardown, but a dead
            // worker is always worth a warn (it means an earlier feed error
            // already ended the stream — see the worker's exit lines).
            if ctl.join.is_finished() {
                tracing::debug!(target: "engine_audio", "WASAPI teardown: worker already exited");
            }
            if ctl.tx.send(WorkerCmd::Shutdown).is_err() {
                tracing::warn!(target: "engine_audio", "WASAPI teardown: worker gone, Shutdown send failed");
            }
            // Bounded in practice: the worker only blocks in 250 ms wait
            // slices (`FEED_WAIT_MS`), polling commands between wakes.
            match ctl.join.join() {
                Ok(()) => {}
                Err(_) => {
                    tracing::warn!(target: "engine_audio", "WASAPI teardown: worker thread panicked");
                }
            }
        }
    }

    /// Send one command to the feed worker, failing loudly when the worker
    /// is gone. Previously every send site used `let _`, so a dead worker
    /// meant silently-flat audio (live session, flat meter, no logs). The
    /// trait's `start`/`reset` return `()` and cannot propagate the failure,
    /// so a warn is the loud channel there; `set_pause` keeps returning
    /// `Ok` (pause-emulation paths must not break) and warns the same way.
    #[cfg(windows)]
    fn send_cmd(&self, ctx: &str, cmd: WorkerCmd) {
        if let Some(w) = self.worker.as_ref() {
            if w.join.is_finished() {
                tracing::warn!(target: "engine_audio", "WASAPI {ctx}: worker thread already exited, audio will stay silent");
            }
            if w.tx.send(cmd).is_err() {
                tracing::warn!(target: "engine_audio", "WASAPI {ctx}: worker gone (command send failed), audio will stay silent");
            }
        }
    }

    /// Platform bring-up, split so the graceful-unavailable path compiles
    /// and tests everywhere while COM stays `cfg`-gated.
    #[cfg(windows)]
    fn init_platform(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        if requested.channels == 0 || requested.sample_rate == 0 {
            return Err(AudioError::UnsupportedFormat(format!(
                "degenerate request {requested}"
            )));
        }
        // The worker owns every COM object (`!Send` types never cross
        // threads): it brings the device up and reports back the negotiated
        // format plus the shared pump. Blocking here mirrors mpv waiting on
        // `hInitDone` after spawning its audio thread (`ao_wasapi.c:init`).
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WorkerCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<WorkerReady>();
        let mode = self.mode;
        let join = std::thread::spawn(move || {
            win32::run_worker(mode, requested, cmd_rx, ready_tx);
        });
        let ready = ready_rx
            .recv()
            .map_err(|_| AudioError::Init("WASAPI worker exited during bring-up".to_owned()))?;
        match ready.result {
            Ok((adopted, pump)) => {
                self.adopted = Some(adopted);
                self.pump = Some(pump);
                self.worker = Some(WorkerCtl { tx: cmd_tx, join });
                tracing::debug!(target: "engine_audio", "WASAPI init: adopted {adopted}, worker live");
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

    /// Graceful-unavailable path: WASAPI exists only on Windows. Honest
    /// `Init` error, never a panic — pinned by headless tests.
    #[cfg(not(windows))]
    fn init_platform(&mut self, _requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        Err(AudioError::Init(
            "WASAPI is a Windows-only backend".to_owned(),
        ))
    }
}

impl Default for WasapiBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Open the default WASAPI backend (shared mode): the constructor the
/// coordinator wires into backend selection later.
pub fn wasapi_backend() -> Box<dyn AudioBackend> {
    Box::new(WasapiBackend::new())
}

impl AudioBackend for WasapiBackend {
    fn name(&self) -> &'static str {
        "wasapi"
    }

    fn init(&mut self, requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // Tear down any previous device first: re-init is a reset.
        self.reset();
        self.init_platform(requested)
    }

    fn uninit(&mut self) {
        #[cfg(windows)]
        self.teardown_worker();
        self.pump = None;
        self.adopted = None;
        self.playing = false;
        self.paused = false;
    }

    fn reset(&mut self) {
        // mpv `thread_reset`: the device does Stop + Reset while staging +
        // counters clear synchronously here. A dead device must not fail a
        // seek, but it must not die quietly either (see `send_cmd`).
        #[cfg(windows)]
        self.send_cmd("reset", WorkerCmd::Reset);
        if let Some(p) = self.pump.as_ref() {
            if let Ok(mut s) = p.lock() {
                s.clear();
            }
            p.committed.store(0, Ordering::Release);
            p.played.store(0, Ordering::Release);
        }
        self.playing = false;
        self.paused = false;
    }

    fn set_pause(&mut self, paused: bool) -> Result<(), AudioError> {
        self.paused = paused;
        // Direct hardware pause (mpv `thread_pause/unpause`); best effort —
        // the local flag is authoritative for `get_state`, the device
        // follows on the next worker poll. Never fails: push backends may
        // emulate pause via `reset`, and a dead worker must not fail UI —
        // but it warns loudly via `send_cmd` instead of `let _` silence.
        #[cfg(windows)]
        self.send_cmd("set_pause", WorkerCmd::SetPause(paused));
        Ok(())
    }

    fn start(&mut self) {
        self.playing = true;
        // The worker applies `IAudioClient::Start` on its next poll and
        // begins feeding staged audio (mpv `thread_resume` without the
        // reset, which the caller pairs with seeks explicitly). The trait
        // returns `()`, so a dead worker cannot fail here — `send_cmd`
        // warns instead of dropping the command into the void. The call
        // line below names whether a worker exists to receive it, so the
        // box can tell "start() never ran" from "Start sent but unapplied".
        #[cfg(windows)]
        tracing::debug!(
            target: "engine_audio",
            has_worker = self.worker.is_some(),
            "WASAPI start() called"
        );
        #[cfg(not(windows))]
        tracing::debug!(target: "engine_audio", "WASAPI start() called");
        #[cfg(windows)]
        self.send_cmd("start", WorkerCmd::Start);
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), AudioError> {
        self.lock()?.push_frame(frame)
    }

    fn get_state(&self) -> AudioBackendState {
        match (self.pump.as_ref(), self.adopted) {
            (Some(p), Some(adopted)) => {
                let staged = p.lock().map(|s| s.queued_frames()).unwrap_or(0);
                let committed = p.committed.load(Ordering::Acquire);
                let played = p.played.load(Ordering::Acquire);
                let delay = device_delay_seconds(committed, played, adopted.sample_rate);
                let queue_delay = if adopted.sample_rate == 0 {
                    0.0
                } else {
                    staged as f64 / adopted.sample_rate as f64
                };
                AudioBackendState {
                    // A paused device delivers no samples, so it reports
                    // idle even though the stream position is retained.
                    playing: self.playing && !self.paused,
                    delay_seconds: queue_delay + delay,
                    // Staging is unbounded (device drains via the worker),
                    // same contract as `CpalBackend`.
                    free_samples: u64::MAX,
                    queued_samples: staged + committed.saturating_sub(played),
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
        #[cfg(windows)]
        return win32::list_render_endpoints();
        #[cfg(not(windows))]
        return Vec::new();
    }
}

impl Drop for WasapiBackend {
    fn drop(&mut self) {
        // Balanced teardown: `uninit` is idempotent, so dropping an
        // initialized backend releases the worker, the event, and COM.
        self.uninit();
    }
}

// ── Tests (all headless; device assertions are box-gated, see below) ─────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioBackend, AudioError, AudioFormat, SampleFormat};

    fn mix(rate: u32, ch: u32) -> WasapiMixFormat {
        WasapiMixFormat {
            sample_rate: rate,
            channels: ch,
            bits_per_sample: 32,
            is_float: true,
        }
    }

    fn req(rate: u32, ch: u32) -> AudioFormat {
        AudioFormat {
            sample_rate: rate,
            channels: ch,
            format: SampleFormat::S16,
        }
    }

    fn cand(rate: u32, ch: u32, bits: u16, float: bool) -> ExclusiveCandidate {
        ExclusiveCandidate {
            sample_rate: rate,
            channels: ch,
            bits_per_sample: bits,
            is_float: float,
        }
    }

    // ── shared negotiation ───────────────────────────────────────────

    #[test]
    fn shared_exact_match_adopts_mix_rate_with_requested_channels() {
        let adopted = negotiate_shared(req(44_100, 2), mix(48_000, 2), true).unwrap();
        // WASAPI performs no resampling: the mix rate always wins (mpv
        // `find_formats_shared`); the probed channel count is kept.
        assert_eq!(adopted.sample_rate, 48_000);
        assert_eq!(adopted.channels, 2);
        assert_eq!(adopted.format, SampleFormat::Float);
    }

    #[test]
    fn shared_channel_probe_rejection_falls_back_to_mix_channels() {
        let adopted = negotiate_shared(req(48_000, 6), mix(48_000, 2), false).unwrap();
        assert_eq!(adopted.channels, 2);
        assert_eq!(adopted.sample_rate, 48_000);
    }

    #[test]
    fn shared_rejects_degenerate_requests_and_mix() {
        assert!(matches!(
            negotiate_shared(req(0, 2), mix(48_000, 2), true),
            Err(AudioError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            negotiate_shared(req(48_000, 0), mix(48_000, 2), true),
            Err(AudioError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            negotiate_shared(req(48_000, 2), mix(0, 2), true),
            Err(AudioError::Init(_))
        ));
    }

    #[test]
    fn shared_integer_mix_adopts_integer_format() {
        let int_mix = WasapiMixFormat {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 16,
            is_float: false,
        };
        let adopted = negotiate_shared(req(48_000, 2), int_mix, true).unwrap();
        assert_eq!(adopted.format, SampleFormat::S16);
    }

    // ── exclusive negotiation ────────────────────────────────────────

    #[test]
    fn exclusive_exact_match_wins() {
        let supported = vec![cand(48_000, 2, 16, false), cand(48_000, 2, 32, true)];
        let adopted = negotiate_exclusive(req(48_000, 2), &supported).unwrap();
        assert_eq!(adopted.sample_rate, 48_000);
        assert_eq!(adopted.channels, 2);
        assert_eq!(adopted.format, SampleFormat::S16);
    }

    #[test]
    fn exclusive_falls_back_across_sample_formats() {
        // Device takes float32 only; S16 stereo @ 48 kHz must still adopt.
        let supported = vec![cand(48_000, 2, 32, true)];
        let adopted = negotiate_exclusive(req(48_000, 2), &supported).unwrap();
        assert_eq!(adopted.format, SampleFormat::Float);
        assert_eq!(adopted.sample_rate, 48_000);
    }

    #[test]
    fn exclusive_falls_back_across_rates() {
        // No 44.1 kHz anywhere; 48 kHz heads the common-rate table.
        let supported = vec![cand(48_000, 2, 32, true)];
        let adopted = negotiate_exclusive(
            AudioFormat {
                sample_rate: 44_100,
                channels: 2,
                format: SampleFormat::S16,
            },
            &supported,
        )
        .unwrap();
        assert_eq!(adopted.sample_rate, 48_000);
        assert_eq!(adopted.channels, 2);
    }

    #[test]
    fn exclusive_falls_back_across_channels() {
        // 6-channel request, stereo-only device.
        let supported = vec![cand(48_000, 2, 32, true)];
        let adopted = negotiate_exclusive(
            AudioFormat {
                sample_rate: 48_000,
                channels: 6,
                format: SampleFormat::Float,
            },
            &supported,
        )
        .unwrap();
        assert_eq!(adopted.channels, 2);
    }

    #[test]
    fn exclusive_no_match_or_degenerate_errors() {
        assert!(matches!(
            negotiate_exclusive(req(48_000, 2), &[]),
            Err(AudioError::Init(_))
        ));
        let supported = vec![cand(48_000, 2, 32, true)];
        assert!(matches!(
            negotiate_exclusive(req(48_000, 0), &supported),
            Err(AudioError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            negotiate_exclusive(req(0, 2), &supported),
            Err(AudioError::UnsupportedFormat(_))
        ));
    }

    // ── feed planner ─────────────────────────────────────────────────

    #[test]
    fn shared_feed_fills_free_space_only() {
        // Full buffer → nothing to do (never overwrite unplayed samples).
        assert_eq!(
            plan_feed(WasapiShareMode::Shared, 1024, 1024),
            FeedPlan {
                frames_to_fill: 0,
                refill_immediately: false,
            }
        );
        // Half played → fill exactly the free half.
        assert_eq!(
            plan_feed(WasapiShareMode::Shared, 1024, 512),
            FeedPlan {
                frames_to_fill: 512,
                refill_immediately: false,
            }
        );
        // Empty device → whole buffer.
        assert_eq!(
            plan_feed(WasapiShareMode::Shared, 1024, 0).frames_to_fill,
            1024
        );
    }

    #[test]
    fn exclusive_feed_exchanges_whole_buffers() {
        // Two full buffers queued → nothing to do.
        let p = plan_feed(WasapiShareMode::Exclusive, 512, 1024);
        assert_eq!(p.frames_to_fill, 0);
        assert!(!p.refill_immediately);
        // Less than one buffer queued → whole buffer + immediate re-feed
        // (mpv's underrun-avoidance `refill`).
        let p = plan_feed(WasapiShareMode::Exclusive, 512, 100);
        assert_eq!(p.frames_to_fill, 512);
        assert!(p.refill_immediately);
        // Between one and two buffers → whole buffer, no rush.
        let p = plan_feed(WasapiShareMode::Exclusive, 512, 700);
        assert_eq!(p.frames_to_fill, 512);
        assert!(!p.refill_immediately);
    }

    // ── delay math ───────────────────────────────────────────────────

    #[test]
    fn device_delay_is_committed_minus_played_over_rate() {
        assert_eq!(device_delay_seconds(48_000, 0, 48_000), 1.0);
        assert_eq!(device_delay_seconds(48_000, 24_000, 48_000), 0.5);
        // Clock ahead of commits saturates at zero (mpv's underrun branch).
        assert_eq!(device_delay_seconds(100, 200, 48_000), 0.0);
        assert_eq!(device_delay_seconds(100, 0, 0), 0.0);
    }

    // ── COM apartment classification (the audio-null root cause) ──────
    //
    // `d3d11_player` creates its winit window (STA via `OleInitialize`,
    // drag-drop default-on) on the event-loop thread *before* calling
    // `engine_load_file` there, so selection-time `CoInitializeEx(MTA)`
    // returns `RPC_E_CHANGED_MODE`. The backend must proceed as a guest —
    // never fail the probe, never uninitialize. These pin the pure
    // classifier headless (the `windows` `HRESULT` type never leaves
    // `win32`); the COM calls themselves stay box-gated.

    #[test]
    fn coinit_success_codes_take_ownership() {
        // S_OK: this call initialized MTA; S_FALSE: already MTA. Both are
        // refcounted, so both owe exactly one `CoUninitialize`.
        assert_eq!(classify_coinit_hresult(0), Ok(CoinitOwnership::Owned));
        assert_eq!(classify_coinit_hresult(1), Ok(CoinitOwnership::Owned));
    }

    #[test]
    fn coinit_changed_mode_is_a_guest_not_a_failure() {
        // RPC_E_CHANGED_MODE (0x80010106): a foreign STA owner lives on this
        // thread — enumerate anyway, skip `CoUninitialize`. Treating this as
        // a failure is what forced every player load onto the null backend.
        assert_eq!(
            classify_coinit_hresult(0x80010106u32 as i32),
            Ok(CoinitOwnership::Guest)
        );
        assert_ne!(
            classify_coinit_hresult(0x80010106u32 as i32),
            Ok(CoinitOwnership::Owned),
            "a guest must never uninitialize the foreign apartment"
        );
    }

    #[test]
    fn coinit_other_failures_stay_failures() {
        // E_FAIL / E_ACCESSDENIED / E_INVALIDARG / E_OUTOFMEMORY: honest
        // errors — the probe still yields an empty list, never a guest pass.
        for hr in [
            0x80004005u32 as i32,
            0x80070005u32 as i32,
            0x80070057u32 as i32,
            0x8007000Eu32 as i32,
        ] {
            assert_eq!(classify_coinit_hresult(hr), Err(()), "hr {hr:#x}");
        }
    }

    // ── staging: conversion, mixing, resampling ──────────────────────

    fn s16_frame(rate: u32, ch: u32, nb: u32) -> AudioFrame {
        AudioFrame {
            pts_us: 0,
            sample_rate: rate,
            channels: ch,
            sample_fmt: 1, // AV_SAMPLE_FMT_S16
            nb_samples: nb,
            data: vec![0u8; nb as usize * ch as usize * 2],
            frame_number: 0,
        }
    }

    fn float_frame(rate: u32, nb: u32, l: f32, r: f32) -> AudioFrame {
        let mut data = Vec::with_capacity(nb as usize * 8);
        for _ in 0..nb {
            data.extend_from_slice(&l.to_ne_bytes());
            data.extend_from_slice(&r.to_ne_bytes());
        }
        AudioFrame {
            pts_us: 0,
            sample_rate: rate,
            channels: 2,
            sample_fmt: 3, // AV_SAMPLE_FMT_FLT
            nb_samples: nb,
            data,
            frame_number: 0,
        }
    }

    #[test]
    fn staging_push_drain_roundtrips_exactly() {
        let mut staging = WasapiStaging::new(48_000, 2);
        staging
            .push_frame(&float_frame(48_000, 1024, 0.5, -0.5))
            .unwrap();
        assert_eq!(staging.queued_frames(), 1024);
        let (out, short) = staging.drain_frames(1024);
        assert_eq!(short, 0);
        assert_eq!(out.len(), 2048);
        assert_eq!(staging.queued_frames(), 0);
        for (i, &v) in out.iter().enumerate() {
            let expect = if i % 2 == 0 { 0.5 } else { -0.5 };
            assert_eq!(v, expect, "interleaved order at sample {i}");
        }
    }

    #[test]
    fn staging_mono_broadcasts_to_device_channels() {
        let mut staging = WasapiStaging::new(48_000, 2);
        let frame = AudioFrame {
            channels: 1,
            ..s16_frame(48_000, 1, 4)
        };
        staging.push_frame(&frame).unwrap();
        let (out, short) = staging.drain_frames(4);
        assert_eq!(short, 0);
        // S16 zeros → f32 silence on both channels.
        assert_eq!(out, vec![0.0f32; 8]);
    }

    #[test]
    fn staging_resamples_44100_to_48000() {
        let mut staging = WasapiStaging::new(48_000, 2);
        for _ in 0..43 {
            staging
                .push_frame(&float_frame(44_100, 1024, 0.25, 0.25))
                .unwrap();
        }
        // 44032 in → ~47902 ideal; linear interpolation lands within a
        // small tolerance (phase carry, no startup transient).
        let queued = staging.queued_frames();
        let ideal = 44032.0 * 48_000.0 / 44_100.0;
        assert!(
            (queued as f64 - ideal).abs() < 1500.0,
            "queued {queued} vs ideal {ideal:.0}"
        );
        // DC in → DC out everywhere (no filter warmup to skip).
        let (out, _) = staging.drain_frames(queued as u32);
        for &v in &out {
            assert!((v - 0.25).abs() < 1e-6, "DC resample drifted: {v}");
        }
    }

    #[test]
    fn staging_underrun_pads_silence_and_reports_shortfall() {
        let mut staging = WasapiStaging::new(48_000, 2);
        staging
            .push_frame(&float_frame(48_000, 16, 0.5, 0.5))
            .unwrap();
        let (out, short) = staging.drain_frames(64);
        assert_eq!(out.len(), 128);
        assert_eq!(short, 48);
        assert_eq!(&out[..32], &[0.5f32; 32]);
        assert_eq!(&out[32..], &[0.0f32; 96]);
    }

    #[test]
    fn staging_clear_returns_to_post_init_state() {
        let mut staging = WasapiStaging::new(48_000, 2);
        staging
            .push_frame(&float_frame(48_000, 64, 0.5, 0.5))
            .unwrap();
        assert!(staging.queued_frames() > 0);
        staging.clear();
        assert_eq!(staging.queued_frames(), 0);
        // Usable immediately after.
        staging
            .push_frame(&float_frame(48_000, 16, 0.1, 0.1))
            .unwrap();
        assert_eq!(staging.queued_frames(), 16);
    }

    #[test]
    fn staging_rejects_degenerate_frames() {
        let mut staging = WasapiStaging::new(48_000, 2);
        let zero_rate = AudioFrame {
            sample_rate: 0,
            ..s16_frame(48_000, 2, 8)
        };
        assert!(matches!(
            staging.push_frame(&zero_rate),
            Err(AudioError::Write(_))
        ));
        let unknown_fmt = AudioFrame {
            sample_fmt: 99,
            ..s16_frame(48_000, 2, 8)
        };
        assert!(matches!(
            staging.push_frame(&unknown_fmt),
            Err(AudioError::UnsupportedFormat(_))
        ));
    }

    // ── backend lifecycle (headless) ─────────────────────────────────

    #[test]
    fn backend_reports_name_and_mode() {
        let shared = WasapiBackend::new();
        assert_eq!(shared.name(), "wasapi");
        assert_eq!(shared.mode(), WasapiShareMode::Shared);
        let exclusive = WasapiBackend::with_mode(WasapiShareMode::Exclusive);
        assert!(exclusive.mode().is_exclusive());
        let boxed = wasapi_backend();
        assert_eq!(boxed.name(), "wasapi");
    }

    #[test]
    fn backend_write_before_init_errors_without_panicking() {
        let mut b = WasapiBackend::new();
        assert!(matches!(
            b.write(&s16_frame(48_000, 2, 8)),
            Err(AudioError::Write(_))
        ));
        // Pre-init state is idle zeros, never garbage.
        let st = b.get_state();
        assert!(!st.playing);
        assert_eq!(st.delay_seconds, 0.0);
        assert_eq!(st.queued_samples, 0);
    }

    #[test]
    fn backend_lifecycle_flags_work_without_a_device() {
        let mut b = WasapiBackend::new();
        b.start();
        assert!(b.get_state().playing);
        b.set_pause(true).unwrap();
        // A paused device delivers no samples (see `get_state`).
        assert!(!b.get_state().playing);
        b.set_pause(false).unwrap();
        assert!(b.get_state().playing);
        b.reset();
        let st = b.get_state();
        assert!(!st.playing);
        assert_eq!(st.delay_seconds, 0.0);
        b.uninit();
        assert!(!b.get_state().playing);
    }

    // Graceful-unavailable pins: off Windows there is no WASAPI, so `init`
    // must fail honestly and enumeration must be empty. On Windows these
    // compile out — the live-device equivalents are box-gated (audible
    // proof + sync timing belong to a Windows machine, not this VM).
    #[cfg(not(windows))]
    #[test]
    fn headless_init_fails_gracefully_off_windows() {
        let mut b = WasapiBackend::new();
        assert!(matches!(b.init(req(48_000, 2)), Err(AudioError::Init(_))));
    }

    #[cfg(not(windows))]
    #[test]
    fn headless_list_devs_is_empty_off_windows() {
        let b = WasapiBackend::new();
        assert!(b.list_devs().is_empty());
    }
}
