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
