//! Native Linux audio backend: PipeWire (honest stub).
//!
//! [`PipewireBackend`] implements the full [`AudioBackend`] surface but never
//! touches a device: every fallible device entry returns the established
//! unavailable diagnostic instead of a fake success. Default builds must never
//! need system audio headers, and this VM has no `libpipewire` and no Rust
//! PipeWire binding in the workspace, so the real backend is Phase-5 work
//! gated on the `DEPENDENCY PROPOSAL` below (repo rule: new external crates
//! need user approval — no binding dependency is added here).
//!
//! # mpv shape this stub designs from (`audio/out/ao_pipewire.c`)
//!
//! * **Stream connect** (`init`, `ao_pipewire.c:~645-661`): `pw_stream_new`
//!   + `pw_stream_add_listener` + `pw_stream_connect` with
//!   `AUTOCONNECT | INACTIVE | MAP_BUFFERS | RT_PROCESS`, over a `pw_thread_loop`.
//!   The real `init` builds a raw-audio format pod with
//!   `spa_format_audio_raw_build` (`ao_pipewire.c:~600-625`).
//! * **Buffer negotiation** (`on_param_changed`, `ao_pipewire.c:~216-251`):
//!   on `SPA_PARAM_Format`, answer with a `ParamBuffers` pod
//!   (blocks / size / stride from `device_buffer × sstride`).
//! * **Feed is pull, not push** (`on_process`, `ao_pipewire.c:~171-211`):
//!   the graph dequeues a `pw_buffer` and the driver fills it via
//!   `ao_read_data`, passing an `end_time` computed from
//!   `pw_stream_get_time_n` (`time.delay` + `time.queued` + `time.buffered`,
//!   `ao_pipewire.c:~190-202`). mpv's driver has no `write`/`get_delay` op —
//!   the ao core derives delay from that `end_time`. Our [`AudioBackend`]
//!   trait is push-model, so the real backend needs a push→pull bridge (a
//!   queue drained by the realtime `on_process`, same role as
//!   [`OutputPipeline`](crate::OutputPipeline) in the interim cpal backend).
//! * **Pause/reset** (`ao_pipewire.c:~686-708`): `set_pause` toggles
//!   `pw_stream_set_active`; `reset` deactivates and flushes.
//! * **Device list** (`ao_pipewire.c:~836-889`): registry hotplug
//!   (`hotplug_init`/`hotplug_uninit`) plus `list_devs` over sink nodes.
//!
//! # Wiring
//!
//! Owned exclusively by this file. The Track C integrator wires it with one
//! `mod pipewire;` (+ re-export) in `audio/src/lib.rs`; that file is NOT
//! touched here.
//!
//! DEPENDENCY PROPOSAL: to make this backend real, add the `pipewire` crate
//! (pipewire-rs bindings, 0.8.x) plus its `libspa` re-export behind a new
//! `pipewire-output` cargo feature (default OFF, mirroring `cpal-output`),
//! against the system library `libpipewire-0.3` (pkg-config
//! `libpipewire-0.3`, PipeWire ≥ 0.3). Chosen because it is the safe,
//! maintained binding over the exact C API mpv uses above (`pw_stream_*`,
//! `pw_thread_loop`, SPA format/param pods via `libspa`), whereas
//! `libpipewire-sys` would force hand-rolled unsafe around the realtime
//! thread loop (against the bind-don't-roll rule) and generic FFI helpers
//! expose no stream/registry model at all. Build gate: default builds keep
//! compiling without any PipeWire headers; enabling the feature requires the
//! system lib at build time and a running PipeWire daemon (or PipeWire's
//! PulseAudio-compat socket) at runtime. Delay accuracy then comes from
//! `pw_stream_get_time_n`, not an estimate.

use engine_decode::AudioFrame;

use crate::{AudioBackend, AudioBackendState, AudioDeviceInfo, AudioError, AudioFormat};

/// Diagnostic shared by every device-touching entry while the PipeWire
/// binding is not wired in. Mirrors how feature-off paths report (an honest
/// `AudioError`, never a fake success).
const UNAVAILABLE: &str =
    "pipewire backend unavailable: no PipeWire binding in this build (see DEPENDENCY PROPOSAL in audio/src/pipewire.rs)";

/// Native PipeWire output backend — currently an honest stub.
///
/// Constructor plus the full [`AudioBackend`] surface are present so callers
/// can name the backend today; every entry that would touch the device
/// (`init`, `write`, `set_pause`) returns [`AudioError`] carrying
/// [`UNAVAILABLE`]. Lifecycle entries that cannot fail (`uninit`, `reset`,
/// `start`) are no-ops, `get_state` reports the zero default (nothing is
/// playing, nothing is queued — nothing *can* be queued), and `list_devs`
/// reports no devices, mirroring the headless rule that device probing never
/// fails, it just finds nothing.
pub struct PipewireBackend;

impl PipewireBackend {
    /// Create an unconnected backend (`init` will report unavailable until
    /// the binding lands).
    pub fn new() -> Self {
        Self
    }
}

impl Default for PipewireBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioBackend for PipewireBackend {
    fn name(&self) -> &'static str {
        "pipewire"
    }

    fn init(&mut self, _requested: AudioFormat) -> Result<AudioFormat, AudioError> {
        // Real impl: pw_stream_new + pw_stream_connect with a
        // spa_format_audio_raw_build pod (ao_pipewire.c:~600-661), echoing the
        // adopted format mpv-style.
        Err(AudioError::Init(UNAVAILABLE.to_owned()))
    }

    fn uninit(&mut self) {
        // Real impl: tear down stream + thread loop (mpv `uninit`). No state
        // exists yet, so there is nothing to release.
    }

    fn reset(&mut self) {
        // Real impl: pw_stream_set_active(false) + pw_stream_flush
        // (ao_pipewire.c:~686-693). No buffers exist yet.
    }

    fn set_pause(&mut self, _paused: bool) -> Result<(), AudioError> {
        // Real impl: pw_stream_set_active(!paused) (ao_pipewire.c:~700-708).
        Err(AudioError::Control(UNAVAILABLE.to_owned()))
    }

    fn start(&mut self) {
        // Real impl: pw_stream_set_active(true) (mpv `start`). No stream yet.
    }

    fn write(&mut self, _frame: &AudioFrame) -> Result<(), AudioError> {
        // Real impl: enqueue into the push→pull bridge drained by on_process
        // (ao_pipewire.c:~171-211). Must NOT start playback.
        Err(AudioError::Write(UNAVAILABLE.to_owned()))
    }

    fn get_state(&self) -> AudioBackendState {
        // Honest zero: nothing queued, nothing playing, no free-space claim.
        AudioBackendState::default()
    }

    fn list_devs(&self) -> Vec<AudioDeviceInfo> {
        // Real impl: registry sink enumeration (ao_pipewire.c:~882-889).
        // Probing never fails — headless just finds nothing.
        Vec::new()
    }
}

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

    fn s16_frame() -> AudioFrame {
        AudioFrame {
            pts_us: 0,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 1024,
            data: vec![0u8; 1024 * 2 * 2],
            frame_number: 0,
        }
    }

    #[test]
    fn stub_names_itself_pipewire() {
        assert_eq!(PipewireBackend::new().name(), "pipewire");
        assert_eq!(PipewireBackend::default().name(), "pipewire");
    }

    #[test]
    fn stub_init_reports_unavailable_init_error() {
        let mut b = PipewireBackend::new();
        match b.init(s16_format()) {
            Err(AudioError::Init(msg)) => assert!(msg.contains("pipewire"), "{msg}"),
            other => panic!("init must fail honestly, got {other:?}"),
        }
    }

    #[test]
    fn stub_write_reports_unavailable_write_error() {
        let mut b = PipewireBackend::new();
        let frame = s16_frame();
        match b.write(&frame) {
            Err(AudioError::Write(msg)) => assert!(msg.contains("pipewire"), "{msg}"),
            other => panic!("write must fail honestly, got {other:?}"),
        }
    }

    #[test]
    fn stub_set_pause_reports_unavailable_control_error() {
        let mut b = PipewireBackend::new();
        for paused in [false, true] {
            match b.set_pause(paused) {
                Err(AudioError::Control(msg)) => assert!(msg.contains("pipewire"), "{msg}"),
                other => panic!("set_pause must fail honestly, got {other:?}"),
            }
        }
    }

    #[test]
    fn stub_lifecycle_never_makes_it_available() {
        // uninit/reset/start are infallible no-ops; they must not flip the
        // stub into a fake-success state afterwards.
        let mut b = PipewireBackend::new();
        b.start();
        assert!(b.write(&s16_frame()).is_err());
        b.reset();
        assert!(b.init(s16_format()).is_err());
        b.uninit();
        assert!(b.write(&s16_frame()).is_err());
        assert!(b.set_pause(false).is_err());
    }

    #[test]
    fn stub_state_is_honest_zero_and_lists_no_devices() {
        let b = PipewireBackend::new();
        let st = b.get_state();
        assert!(!st.playing);
        assert_eq!(st.delay_seconds, 0.0);
        assert_eq!(st.queued_samples, 0);
        assert!(b.list_devs().is_empty());
    }

    #[test]
    fn stub_contract_holds_behind_trait_object() {
        let mut b: Box<dyn AudioBackend> = Box::new(PipewireBackend::new());
        assert_eq!(b.name(), "pipewire");
        assert!(matches!(b.init(s16_format()), Err(AudioError::Init(_))));
        assert!(matches!(b.write(&s16_frame()), Err(AudioError::Write(_))));
        assert!(matches!(b.set_pause(true), Err(AudioError::Control(_))));
        assert!(b.list_devs().is_empty());
    }

    #[test]
    fn stub_backend_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PipewireBackend>();
    }
}
