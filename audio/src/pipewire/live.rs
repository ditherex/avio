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
