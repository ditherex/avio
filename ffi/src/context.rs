use std::collections::HashMap;
use std::ffi::CString;
use std::os::raw::c_int;
#[cfg(feature = "libplacebo")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use engine_core::protocols::ProtocolRegistry;
use engine_core::{
    chapters_to_node, tracks_to_node, EngineError, EngineNode as CoreNode, EventBus, LogRegistry,
    MediaInfo, PlaybackParams, PlaybackState, PlaylistQueue, PropertyFormat, PropertyKind,
    PropertyRegistry, PropertyValue,
};
use engine_core::AsyncRequestTable;

use crate::playback::PlaybackSession;
use crate::EngineBackend;
use crate::hooks::{HookRegistration, PendingHook};
use crate::{
    ENGINE_STATE_ENDED, ENGINE_STATE_ERROR, ENGINE_STATE_IDLE, ENGINE_STATE_LOADING,
    ENGINE_STATE_PAUSED, ENGINE_STATE_PLAYING, ENGINE_STATE_SEEKING,
};
use crate::{format_osd_speed, format_osd_time, parse_flag, stringify_double};

#[cfg(all(target_os = "windows", feature = "d3d11"))]
use engine_gpu_d3d::D3dDevice;
#[cfg(all(target_os = "windows", feature = "d3d12"))]
use engine_gpu_d3d::D3d12Device;
use engine_gpu_d3d::{converter::VideoConverter, swapchain::DxgiSwapchain};

// ── Opaque context ───────────────────────────────────────────────────────────

/// Phase 1: the libplacebo render pipeline bound to a Vulkan device.
///
/// The `VulkanDevice` is kept alive inside the handle because the libplacebo
/// `pl_vulkan` import references the underlying `VkInstance`/`VkDevice`, which
/// the device owns. Feature-gated so the default (skeleton) build has no
/// dependency on the render stack.
///
/// Drop order matters: fields drop in declaration order, so `pipeline` (the
/// libplacebo wrappers) must be released before `device` destroys the
/// VkInstance/VkDevice they reference.
#[cfg(feature = "libplacebo")]
#[allow(dead_code)] // fields are held for ownership/Drop only
pub(crate) struct RenderPipelineHandle {
    /// The libplacebo render pipeline (colour / scale / HDR). Drops first.
    pub(crate) pipeline: Box<engine_render::RenderPipeline>,
    /// Owned Vulkan device; must outlive `pipeline` (libplacebo borrows it).
    pub(crate) device: Box<engine_gpu_vulkan::VulkanDevice>,
}

/// Opaque engine context. Created by `engine_create`, destroyed by `engine_destroy`.
pub struct EngineCtx {
    pub(crate) backend: EngineBackend,
    pub(crate) event_bus: Arc<EventBus>,
    /// Playback state machine, shared with the worker threads.
    pub(crate) state: Arc<Mutex<PlaybackState>>,
    pub(crate) last_error: Mutex<Option<CString>>,
    pub(crate) clock: Arc<engine_core::MediaClock>,
    /// Active playback session (decode + render threads), if a file is loaded.
    pub(crate) session: Option<PlaybackSession>,
    /// Shared sink-delay cell grabbed from the audio pump at load time (`None`
    /// when the file carries no audio). Backs `engine_audio_delay`: the decode
    /// thread refreshes it on every `AudioPump::poll_delay`, the caller reads
    /// it lock-free (same mechanism as the pump's progress counter).
    pub(crate) audio_delay_us: Option<Arc<AtomicU64>>,
    /// Property observation registry (mpv `mpv_observe_property` analog). Shared
    /// with the render thread so position ticks flush while playing, and
    /// flushed directly by the state-mutating FFI functions.
    pub(crate) properties: Arc<Mutex<PropertyRegistry>>,
    /// Mutable playback parameters (volume, speed, mute).
    /// Shared with the render thread's `Shared` so both sides see the same
    /// values.
    pub(crate) params: Arc<Mutex<PlaybackParams>>,
    /// Metadata about the loaded file backing the string properties
    /// (`filename`/`path`/`media-title`/`format`/`video-codec`/`audio-codec`).
    /// `Some` exactly when a file is loaded (set by `engine_load_file`
    /// alongside the session).
    pub(crate) media: Option<MediaInfo>,
    /// Last `Warning`/`Error` message surfaced through `engine_wait_event`.
    /// Backs the `message` pointer in the delivered `engine_event_t` (mpv
    /// `mpv_event::data` lifetime: valid until the next `wait_event` call,
    /// which overwrites it — copy before then; never free it).
    pub(crate) event_message: Option<CString>,
    /// Last `Hook` name surfaced through `engine_wait_event`. Backs the
    /// `name` pointer in the delivered `HookData` (same lifetime as
    /// `event_message`).
    pub(crate) event_hook_name: Option<CString>,
    /// Last `LogMessage` triple surfaced through `engine_wait_event`. Backs
    /// the `prefix` / `level` / `text` pointers in the delivered
    /// `LogMessageData` (same lifetime as `event_message`).
    pub(crate) event_log: Option<(CString, CString, CString)>,
    /// Last `GET_PROPERTY_REPLY` string value surfaced through
    /// `engine_wait_event`. Backs the `value_string` pointer in the delivered
    /// `GetPropertyReplyData` (same lifetime as `event_message`; `None` when
    /// the last reply carried a DOUBLE/FLAG value).
    pub(crate) event_get_string: Option<CString>,
    /// Pending async requests (S10, mpv `mpv_command_async` family analog).
    /// Validated + reserved at issue, executed synchronously by the
    /// [`EngineCtx::pump_async`] drain (next `engine_wait_event` or
    /// `engine_wait_async_requests`). Touched only on the calling thread —
    /// like `playlist` and `hooks`, never shared with the decode/render
    /// threads (one threading model: no dispatch thread, ever).
    pub(crate) async_table: AsyncRequestTable,
    /// Log-message subscription queue (S12a, mpv `mpv_request_log_messages`
    /// analog). Default off; level-filtered at push; bounded (1000 entries,
    /// 10000 at `v` or noisier — the `client.c:1894-1897` precedent).
    /// Drained into `LOG_MESSAGE` events by [`EngineCtx::pump_logs`]. Like
    /// `playlist`, touched only on the calling thread — producers
    /// (`push_log`) and the pump both run there, so no lock is needed and no
    /// producer ever blocks (the bridge is `try_send`-only by construction:
    /// a full queue drops + flags overflow).
    pub(crate) logs: LogRegistry,
    /// Custom-protocol registry (S12b, mpv `mpv_stream_cb_add_ro` analog).
    /// Scheme → C-backed handler; consulted by `open_video_decoder` at load
    /// time (caller thread). No removal API by design (registrations die
    /// with the context — mpv `stream_cb.h:224-226` parity, so removal races
    /// cannot exist). No network code lives behind it — transports are
    /// FFmpeg lavf or the consumer's callbacks; this is AVIO-style glue.
    pub(crate) protocols: ProtocolRegistry,
    /// Hook registrations (S9, mpv `mpv_hook_add` analog). Touched only on
    /// the calling thread — like `playlist`, never shared with the
    /// decode/render threads. A load blocked in `fire_hooks` parks without
    /// touching ctx state, so `engine_hook_continue` from another thread
    /// only races the pending table in the benign documented way; embedders
    /// still serialize API calls with a single lock (mpv `client.h:140-145`
    /// parity — "everything is serialized through a single lock").
    pub(crate) hooks: Vec<HookRegistration>,
    /// Registration order counter (ties in priority fire in registration
    /// order, mpv `client.h:1800-1808` parity).
    pub(crate) hook_seq: u64,
    /// Next continuation id (starts at 1; 0 is never issued so a zeroed
    /// struct reads as "no hook").
    pub(crate) next_hook_id: u64,
    /// Hooks currently blocked in `fire_hooks`, by continuation id. Removed
    /// by the first `engine_hook_continue` (exactly-once) or by the 5 s
    /// auto-continue — a racing late continue then reports unknown-id.
    pub(crate) pending_hooks: HashMap<u64, PendingHook>,
    /// Ordered play queue (ABI 0.7). Touched only on the calling thread —
    /// never shared with the decode/render threads (§4): every accessor
    /// (`append`/`next`/`prev`/`clear`/`get`, the property readers, the
    /// `wait_event` advance) runs with `&mut`/`&` access to the ctx, matching
    /// how `media` is owned. The render thread's property flush passes `None`
    /// for the queue (control-plane mutations always flush at the FFI layer).
    pub(crate) playlist: PlaylistQueue,
    /// Phase 1: optional libplacebo render pipeline (Vulkan backend). The
    /// handle is moved into the render thread at `engine_play` so the pipeline
    /// is dropped on that thread.
    #[cfg(feature = "libplacebo")]
    pub(crate) render: Mutex<Option<Box<RenderPipelineHandle>>>,
    /// Set once the render pipeline is initialised; stays true after the handle
    /// is moved into the render thread (so `engine_renderer_ready` stays honest).
    #[cfg(feature = "libplacebo")]
    pub(crate) render_initialized: AtomicBool,
    /// Windows D3D11 shared device (docs/19 §1e/§1f: one device for decode +
    /// present). Stored by `engine_create(D3D11)`; kept alive here so the
    /// device outlives every frame imported from it. Read by the playback.rs
    /// follow-up (the `render_d3d11va` arm borrows the shared device) —
    /// `allow(dead_code)` until that arm lands.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    #[allow(dead_code)]
    pub(crate) d3d11_device: Mutex<Option<D3dDevice>>,
    /// Windows D3D12 wrapped device (2026-10-12 decision: v1 is wrap-only —
    /// decode + staging readback stay on the D3D11 path, committed-resource
    /// upload + present run on D3D12). Stored by
    /// `engine_d3d12_wrap_device`; kept alive here so the device outlives
    /// every resource uploaded to it. Read by the playback.rs follow-up
    /// (the `render_d3d11va` D3D12 Tier-1 arm uploads through the shared
    /// device) — same convention as `d3d11_device`.
    #[cfg(all(target_os = "windows", feature = "d3d12"))]
    #[allow(dead_code)]
    pub(crate) d3d12_device: Mutex<Option<D3d12Device>>,
    /// Pixel-2 present tail (docs/19 §1f): attached DXGI swapchain + cached
    /// video converter, both created by `engine_d3d11_attach_window` /
    /// lazily on first present. Types exist on every config (stubs report
    /// "not built"), so these fields — and the present externs — are
    /// unconditional: one `engine.h` on all platforms. Read only by the
    /// Windows + `d3d11` present path (`allow(dead_code)` until then, same
    /// convention as `d3d11_device`).
    #[allow(dead_code)]
    pub(crate) d3d11_swapchain: Mutex<Option<DxgiSwapchain>>,
    #[allow(dead_code)]
    pub(crate) d3d11_converter: Mutex<Option<VideoConverter>>,
}

impl EngineCtx {
    pub(crate) fn new(backend: EngineBackend) -> Self {
        Self {
            backend,
            event_bus: Arc::new(EventBus::new(64)),
            state: Arc::new(Mutex::new(engine_core::PlaybackState::Idle)),
            last_error: Mutex::new(None),
            clock: Arc::new(engine_core::MediaClock::new()),
            session: None,
            audio_delay_us: None,
            properties: Arc::new(Mutex::new(PropertyRegistry::new())),
            params: Arc::new(Mutex::new(PlaybackParams::default())),
            media: None,
            event_message: None,
            event_hook_name: None,
            event_log: None,
            event_get_string: None,
            async_table: AsyncRequestTable::new(),
            logs: LogRegistry::new(1000),
            protocols: ProtocolRegistry::new(),
            hooks: Vec::new(),
            hook_seq: 0,
            next_hook_id: 1,
            pending_hooks: HashMap::new(),
            playlist: PlaylistQueue::new(),
            #[cfg(feature = "libplacebo")]
            render: Mutex::new(None),
            #[cfg(feature = "libplacebo")]
            render_initialized: AtomicBool::new(false),
            #[cfg(all(target_os = "windows", feature = "d3d11"))]
            d3d11_device: Mutex::new(None),
            #[cfg(all(target_os = "windows", feature = "d3d12"))]
            d3d12_device: Mutex::new(None),
            d3d11_swapchain: Mutex::new(None),
            d3d11_converter: Mutex::new(None),
        }
    }

    pub(crate) fn set_error(&self, e: &EngineError) {
        let msg = CString::new(e.to_string()).unwrap_or_default();
        *self.last_error.lock() = Some(msg);
    }

    /// Run a property change-detection pass and push any changed values onto
    /// the event bus (mpv `mp_client_send_property_changes`).
    ///
    /// Called after every state transition and by the render thread on each
    /// tick, so an observed property is always flushed promptly — exactly once
    /// per value change.
    pub(crate) fn flush_properties(&self) {
        if self.properties.lock().is_empty() {
            return;
        }
        let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
        let state = *self.state.lock();
        let params = self.params.lock().clone();
        // Authoritative media view for the list/count observers: the loaded
        // snapshot, or an empty stand-in when no file is loaded (mpv reports
        // empty chapter/track lists when idle, so a pre-load observer's
        // initial event reads 0.0 rather than staying silent). The render
        // thread never calls this — it pumps with `None` (no view, skip).
        let no_file = MediaInfo::default();
        let media_view = self.media.as_ref().unwrap_or(&no_file);
        let changes = self.properties.lock().pump(
            &self.clock,
            &state,
            duration_us,
            &params,
            Some(&self.playlist),
            Some(media_view),
        );
        for change in changes {
            self.event_bus
                .push(engine_core::EngineEvent::PropertyChanged {
                    id: change.id,
                    kind: change.kind,
                    value: change.value,
                });
        }
    }

    /// Read a property by name as `f64` (no FFI, no C strings). `None` when
    /// unavailable (unknown name, no session for position/duration, or a
    /// string-typed property — those are not double-readable and return
    /// `None` here; read them via [`EngineCtx::property_typed`]).
    /// NODE-typed properties (`chapter-list`/`track-list`) read here as
    /// their entry count (mpv's `…/count` sub-paths); `track-count` is the
    /// same scalar as a directly observable DOUBLE kind.
    pub(crate) fn property(&self, name: &str) -> Option<f64> {
        let kind = PropertyKind::from_name(name)?;
        if kind.format() == PropertyFormat::String {
            return None;
        }
        if matches!(kind, PropertyKind::Position | PropertyKind::Duration) && self.session.is_none()
        {
            return None;
        }
        let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
        Some(engine_core::value_for(
            kind,
            &self.clock,
            &self.state.lock(),
            duration_us,
            &self.params.lock(),
            &self.playlist,
            self.media.as_ref(),
        ))
    }

    /// Typed read of a property by name (no FFI, no C strings). `None` when
    /// unavailable (unknown name, no session for position/duration, or no
    /// loaded [`MediaInfo`] / absent backing value for string properties).
    pub(crate) fn property_typed(&self, name: &str) -> Option<PropertyValue> {
        let kind = PropertyKind::from_name(name)?;
        if matches!(kind, PropertyKind::Position | PropertyKind::Duration) && self.session.is_none()
        {
            return None;
        }
        let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
        engine_core::value_for_typed(
            kind,
            &self.clock,
            &self.state.lock(),
            duration_us,
            &self.params.lock(),
            self.media.as_ref(),
            &self.playlist,
        )
    }

    /// NODE value of any property (mpv `mpv_get_property` with
    /// `MPV_FORMAT_NODE` semantics: every property is node-readable).
    /// `None` exactly when the name is unknown or the value is unavailable
    /// (no session for position/duration — the [`EngineCtx::property_typed`]
    /// gate, reused here).
    ///
    /// * `chapter-list` / `track-list` build their array-of-maps from the
    ///   session media snapshot ([`chapters_to_node`] / [`tracks_to_node`]);
    ///   no file loaded ⇒ empty array (mpv returns empty lists when idle,
    ///   not `M_PROPERTY_UNAVAILABLE`).
    /// * Every other kind maps through its typed scalar image
    ///   (`Double`→`Double`, `Flag`→`Flag`, `String`→`String` — the
    ///   [`CoreNode::from`] total conversion).
    ///
    /// The caller (`engine_get_property_node`) snapshots into this owned tree
    /// first, then malloc-fills the out-node — one threading model: the
    /// snapshot is a plain clone of calling-thread-owned `media`, no new
    /// threads, no locks beyond the existing `state`/`params` borrows.
    pub(crate) fn property_node(&self, name: &str) -> Option<CoreNode> {
        let kind = PropertyKind::from_name(name)?;
        match kind {
            PropertyKind::ChapterList => Some(chapters_to_node(
                self.media
                    .as_ref()
                    .map(|m| m.chapters.as_slice())
                    .unwrap_or(&[]),
            )),
            PropertyKind::TrackList => Some(tracks_to_node(
                self.media
                    .as_ref()
                    .map(|m| m.tracks.as_slice())
                    .unwrap_or(&[]),
            )),
            _ => self.property_typed(name).map(CoreNode::from),
        }
    }

    /// String value of any property (mpv `M_PROPERTY_GET_STRING` semantics:
    /// DOUBLE → decimal, FLAG → `"yes"`/`"no"`, STRING → passthrough).
    /// `None` exactly when [`EngineCtx::property_typed`] is `None`.
    pub(crate) fn property_string(&self, name: &str) -> Option<String> {
        match self.property_typed(name)? {
            PropertyValue::Double(v) => Some(stringify_double(v)),
            PropertyValue::Flag(b) => Some(if b { "yes" } else { "no" }.to_owned()),
            PropertyValue::String(s) => Some(s),
        }
    }

    /// Display-prettified string value of any property (mpv
    /// `mpv_get_property_osd_string` / `M_PROPERTY_PRINT` semantics — the S8
    /// `ENGINE_FORMAT_OSD_STRING` producer).
    ///
    /// Rules, verified against mpv behaviour (see the `engine_get_property_osd_string`
    /// docs for the evidence trail):
    /// * time (`position`/`duration`) → `H:MM:SS` via [`format_osd_time`]
    ///   (mpv `pretty_print_time`, fractions dropped); unknown duration
    ///   (`-1.0`) and session-less position/duration are unavailable (`None`),
    ///   like mpv's `M_PROPERTY_UNAVAILABLE` — never a fabricated stamp.
    /// * `volume` → `"%.0f"` (mpv `mp_property_volume` PRINT; the `%` glyph
    ///   lives in mpv's OSD *template*, not the property string).
    /// * `speed` → trimmed `%.4f` (mpv `pretty_print_double`).
    /// * `mute` → `"yes"`/`"no"`; `state` → lowercase state name
    ///   (`"playing"`, …); strings pass through; `playlist-pos`/`count` and
    ///   `track-count` render as integers via [`stringify_double`].
    /// * `chapter-list`/`track-list` (NODE) have no OSD string here (`None`):
    ///   mpv's PRINT for these is a multi-line human dump with selection
    ///   styling (`command.c:1094-1127`, `2280-2326`) — out of scope for a
    ///   display-prettified scalar; read the tree via
    ///   `engine_get_property_node`.
    /// * `None` exactly when the value is unavailable (unknown name, no
    ///   session for position/duration, unknown duration, absent backing
    ///   value for string properties).
    pub(crate) fn property_osd_string(&self, name: &str) -> Option<String> {
        let kind = PropertyKind::from_name(name)?;
        if matches!(kind, PropertyKind::Position | PropertyKind::Duration) && self.session.is_none()
        {
            return None;
        }
        let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
        let state = *self.state.lock();
        let params = self.params.lock().clone();
        match kind {
            PropertyKind::Position => {
                let v = engine_core::value_for(
                    kind,
                    &self.clock,
                    &state,
                    duration_us,
                    &params,
                    &self.playlist,
                    self.media.as_ref(),
                );
                Some(format_osd_time(v))
            }
            PropertyKind::Duration => {
                let v = engine_core::value_for(
                    kind,
                    &self.clock,
                    &state,
                    duration_us,
                    &params,
                    &self.playlist,
                    self.media.as_ref(),
                );
                if v < 0.0 {
                    None
                } else {
                    Some(format_osd_time(v))
                }
            }
            PropertyKind::State => {
                let code = engine_core::value_for(
                    kind,
                    &self.clock,
                    &state,
                    duration_us,
                    &params,
                    &self.playlist,
                    self.media.as_ref(),
                ) as c_int;
                Some(
                    match code {
                        ENGINE_STATE_IDLE => "idle",
                        ENGINE_STATE_LOADING => "loading",
                        ENGINE_STATE_PAUSED => "paused",
                        ENGINE_STATE_PLAYING => "playing",
                        ENGINE_STATE_SEEKING => "seeking",
                        ENGINE_STATE_ENDED => "ended",
                        ENGINE_STATE_ERROR => "error",
                        _ => "unknown",
                    }
                    .to_owned(),
                )
            }
            PropertyKind::Volume => Some(format!("{:.0}", params.volume)),
            PropertyKind::Speed => Some(format_osd_speed(params.speed)),
            PropertyKind::Mute => Some(if params.mute { "yes" } else { "no" }.to_owned()),
            PropertyKind::Filename
            | PropertyKind::Path
            | PropertyKind::MediaTitle
            | PropertyKind::Format
            | PropertyKind::VideoCodec
            | PropertyKind::AudioCodec => match self.property_typed(name)? {
                PropertyValue::String(s) => Some(s),
                _ => None,
            },
            PropertyKind::PlaylistPos | PropertyKind::PlaylistCount | PropertyKind::TrackCount => {
                Some(stringify_double(engine_core::value_for(
                    kind,
                    &self.clock,
                    &state,
                    duration_us,
                    &params,
                    &self.playlist,
                    self.media.as_ref(),
                )))
            }
            // NODE lists: no OSD scalar (see doc above).
            PropertyKind::ChapterList | PropertyKind::TrackList => None,
        }
    }

    /// Parse and set a property from a string (mpv `mpv_set_property_string`
    /// analog, `player/client.c:1345`). DOUBLE parses `f64`, FLAG accepts
    /// `yes/no/true/false/1/0` (mpv `mp_parse_yes_no`), STRING passes
    /// through — every 0.6 string property is read-only, so that arm reports
    /// `NotFound` like the double setter does for read-only properties.
    /// Parse failure → `InvalidState` (`-5`). Flushes observers on success.
    pub(crate) fn set_property_str(&mut self, name: &str, value: &str) -> c_int {
        // `"pause"` is an alias, not a `PropertyKind`: flag-shaped, like mpv.
        if name == "pause" {
            return match parse_flag(value) {
                Some(flag) => self.set_property(name, if flag { 1.0 } else { 0.0 }),
                None => {
                    let e = EngineError::InvalidState(format!(
                        "pause: '{value}' is not a flag (yes/no/true/false/1/0)"
                    ));
                    self.set_error(&e);
                    e.c_code()
                }
            };
        }
        let Some(kind) = PropertyKind::from_name(name) else {
            let e = EngineError::NotFound(format!("unknown property '{name}'"));
            self.set_error(&e);
            return e.c_code();
        };
        match kind.format() {
            PropertyFormat::Double => match value.trim().parse::<f64>() {
                Ok(v) => self.set_property(name, v),
                Err(_) => {
                    let e = EngineError::InvalidState(format!(
                        "'{value}' is not a valid number for '{name}'"
                    ));
                    self.set_error(&e);
                    e.c_code()
                }
            },
            PropertyFormat::Flag => match parse_flag(value) {
                Some(flag) => self.set_property(name, if flag { 1.0 } else { 0.0 }),
                None => {
                    let e = EngineError::InvalidState(format!(
                        "'{value}' is not a flag (yes/no/true/false/1/0) for '{name}'"
                    ));
                    self.set_error(&e);
                    e.c_code()
                }
            },
            PropertyFormat::String | PropertyFormat::Node => {
                let e = EngineError::NotFound(format!("property '{name}' is read-only"));
                self.set_error(&e);
                e.c_code()
            }
        }
    }

    /// Body of `engine_play`. Never re-enters the extern surface.
    /// Requires `&mut self` (spawns session threads / moves the pipeline).
    pub(crate) fn do_play(&mut self) -> c_int {
        let state = *self.state.lock();
        // Idempotent success: already Playing is a no-op returning 0. mpv's
        // `set_pause_state` (`playloop.c:164`) accepts any pause value
        // unconditionally — setting `pause=no` when already unpaused succeeds
        // without side effects — and re-running the body here would wrongly
        // re-spawn workers and push a spurious `PlaybackRestart`. Kept out of
        // `can_play` so `cycle pause` still toggles (Playing → pause).
        if state == PlaybackState::Playing {
            return 0;
        }
        if !state.can_play() {
            let err = EngineError::InvalidState(format!("cannot play in state {state}"));
            self.set_error(&err);
            return err.c_code();
        }
        if self.session.is_none() {
            let err = EngineError::InvalidState("no file loaded".into());
            self.set_error(&err);
            return err.c_code();
        }

        let session = self.session.as_ref().expect("checked above");
        if state == PlaybackState::Ended {
            // Replay from the start.
            self.clock.seek(Duration::ZERO);
            session.set_seek_target(0);
            session.send_seek(0);
        } else if state == PlaybackState::Seeking {
            // Mid-seek play: leave the clock frozen at the seek target. The first
            // post-seek frame unpauses and re-anchors it, so playback resumes from
            // the seek target once the seek completes (mpv resumes from
            // `last_seek_pts` after `mp_seek`).
        } else {
            match self.clock.now() {
                Some(_) => self.clock.resume(),
                None => self.clock.start(Duration::ZERO),
            }
        }

        session.set_playing(true);
        *self.state.lock() = PlaybackState::Playing;
        session.wake_threads();

        // First play: move the render pipeline (if any) into the render thread and
        // spawn the workers.
        let session = self.session.as_mut().expect("checked above");
        #[cfg(feature = "libplacebo")]
        session.attach_pipeline(self.render.lock().take());
        // Move a clone of the shared D3D11 device into the render thread
        // (the context copy stays alive for the session). Off the Windows +
        // `d3d11` stack there is no device field — attach `None`.
        #[cfg(all(target_os = "windows", feature = "d3d11"))]
        session.attach_d3d11_device(self.d3d11_device.lock().clone());
        #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
        session.attach_d3d11_device(None);
        // Move a clone of the wrapped D3D12 device into the render thread
        // (same shape as the D3D11 attach above). Off the Windows + `d3d12`
        // stack there is no device field — attach `None`, and the D3D12
        // Tier-1 arm fails clean on the missing device, never silent.
        #[cfg(all(target_os = "windows", feature = "d3d12"))]
        session.attach_d3d12_device(self.d3d12_device.lock().clone());
        #[cfg(not(all(target_os = "windows", feature = "d3d12")))]
        session.attach_d3d12_device(None);
        session.spawn();
        // S8: mpv reinitializes playback on (re)start (`MPV_EVENT_PLAYBACK_RESTART`
        // on start of playback and after seeks — the seek leg is pushed by the
        // render thread on the first post-seek frame; this covers first play,
        // resume, and replay).
        self.event_bus
            .push(engine_core::EngineEvent::PlaybackRestart);
        self.flush_properties();
        0
    }

    /// Body of `engine_pause`. `&self` is enough (locks internally).
    pub(crate) fn do_pause(&self) -> c_int {
        let state = *self.state.lock();
        // Idempotent success: the `engine_pause` contract ("A no-op if
        // already paused") and mpv parity (`set_pause_state`,
        // `playloop.c:164`, which never errors on a same-value write) both
        // require 0 with no state/event churn. Kept out of `can_pause` so
        // `cycle pause` still toggles (Paused → play).
        if state == PlaybackState::Paused {
            return 0;
        }
        if !state.can_pause() {
            let err = EngineError::InvalidState(format!("cannot pause in state {state}"));
            self.set_error(&err);
            return err.c_code();
        }
        self.clock.pause();
        *self.state.lock() = PlaybackState::Paused;
        if let Some(session) = &self.session {
            session.set_playing(false);
            session.wake_threads();
        }
        self.flush_properties();
        0
    }

    /// Body of `engine_seek`. `&self` is enough (locks internally).
    pub(crate) fn do_seek(&self, seconds: f64) -> c_int {
        if !seconds.is_finite() {
            let err = EngineError::InvalidState("seek target must be a finite number".into());
            self.set_error(&err);
            return err.c_code();
        }
        let state = *self.state.lock();
        if !state.can_seek() {
            let err = EngineError::InvalidState(format!("cannot seek in state {state}"));
            self.set_error(&err);
            return err.c_code();
        }
        let Some(session) = &self.session else {
            let err = EngineError::InvalidState("no file loaded".into());
            self.set_error(&err);
            return err.c_code();
        };

        let target_us = crate::playback::clamp_seek_us(
            seconds,
            self.session.as_ref().and_then(|s| s.duration_us),
        );
        // Freeze the clock at the target for the duration of the seek. mpv reports
        // `last_seek_pts` (the target) as position while seeking and only advances
        // it once the first post-seek frame is displayed (`get_playback_time`,
        // `playloop.c:550-552`); without the freeze the runaway clock would report
        // a position past the target by the time the seek completes.
        self.clock
            .seek(Duration::from_micros(target_us.max(0) as u64));
        self.clock.pause();
        session.set_seek_target(target_us);
        *self.state.lock() = PlaybackState::Seeking;
        // Gate the render thread's pacing until the seek's flush marker is
        // processed (see `Shared::seek_in_flight`): pre-seek frames past the
        // frozen clock must be discarded, not paced.
        session.begin_seek();
        session.send_seek(target_us);
        // S8: seek-start edge (mpv `MPV_EVENT_SEEK`; completion keeps
        // `SEEK_DONE` + `PLAYBACK_RESTART` from the render thread).
        self.event_bus.push(engine_core::EngineEvent::SeekStart);
        self.flush_properties();
        0
    }

    /// Set a property by name (no FFI, no C strings). Returns the ABI error code (0 on success).
    /// Flushes observers so `PropertyChanged` events fire immediately, like mpv.
    ///
    /// `&mut self` (not `&self`): the `"pause"` alias delegates to `do_play`,
    /// which spawns/attaches the session threads.
    pub(crate) fn set_property(&mut self, name: &str, value: f64) -> c_int {
        match name {
            "volume" => {
                if !(0.0..=200.0).contains(&value) {
                    let e = EngineError::Other(anyhow::anyhow!("volume out of range [0, 200]"));
                    self.set_error(&e);
                    return e.c_code();
                }
                self.params.lock().volume = value;
                self.flush_properties();
                0
            }
            "speed" | "playback-speed" => {
                if !(0.01..=100.0).contains(&value) {
                    let e = EngineError::Other(anyhow::anyhow!("speed out of range [0.01, 100]"));
                    self.set_error(&e);
                    return e.c_code();
                }
                self.params.lock().speed = value;
                // Apply immediately to the clock so position advances at the new
                // rate (mirrors mpv `mp_property_playback_speed` →
                // `handle_playback_time`, `player/command.c`).
                self.clock.set_rate(value);
                self.flush_properties();
                0
            }
            "mute" => {
                self.params.lock().mute = value != 0.0;
                self.flush_properties();
                0
            }
            "pause" => {
                // Alias for the `pause` property: non-zero pauses, 0 plays.
                // Delegates to the internal methods so the state machine and clock
                // update identically to `engine_pause`/`engine_play` — and does NOT
                // re-enter the extern surface (see Step 6½).
                if value != 0.0 {
                    self.do_pause()
                } else {
                    self.do_play()
                }
            }
            _ => {
                // Read-only or unknown.
                let e = EngineError::NotFound(format!("property '{name}' is read-only or unknown"));
                self.set_error(&e);
                e.c_code()
            }
        }
    }

    /// Reset a writable property to its default (mpv `mpv_del_property`,
    /// `client.h:1096` analog — "equivalent to running the command
    /// `del [name]`"). Writable DOUBLE/FLAG kinds reset to
    /// [`PlaybackParams::default`] (`volume → 100`, `speed → 1` with the
    /// clock rate re-applied, `mute → false`); every other name — read-only
    /// kinds, the `"pause"` alias (no stored value to reset), unknown names —
    /// reports `NotFound` (`-6`), like the setter does for read-only
    /// properties. Flushes observers on success. Returns the ABI error code.
    pub(crate) fn del_property(&mut self, name: &str) -> c_int {
        let defaults = PlaybackParams::default();
        match name {
            "volume" => {
                self.params.lock().volume = defaults.volume;
                self.flush_properties();
                0
            }
            "speed" | "playback-speed" => {
                self.params.lock().speed = defaults.speed;
                self.clock.set_rate(defaults.speed);
                self.flush_properties();
                0
            }
            "mute" => {
                self.params.lock().mute = defaults.mute;
                self.flush_properties();
                0
            }
            _ => {
                let e = EngineError::NotFound(format!("property '{name}' is read-only or unknown"));
                self.set_error(&e);
                e.c_code()
            }
        }
    }

    /// Run a command from argv tokens (mpv `mpv_command` argv form,
    /// `client.h:908` analog, no FFI). Joins the tokens with single spaces and
    /// delegates to [`EngineCtx::command`] — never re-enters the extern
    /// surface (Step 6½ rule). An empty slice joins to `""`, which `command`
    /// treats as a no-op success; the extern guards `argc <= 0` to `-100`
    /// before reaching here (Q1 divergence, pinned by test).
    pub(crate) fn command_argv(&mut self, args: &[&str]) -> c_int {
        self.command(&args.join(" "))
    }

    /// Parse and run a command string (no FFI). Returns the ABI error code.
    pub(crate) fn command(&mut self, cmd: &str) -> c_int {
        // Tokenise: split on ASCII whitespace, same as mpv's `bstr_split_tok`.
        let tokens: Vec<&str> = cmd.split_ascii_whitespace().collect();
        if tokens.is_empty() {
            return 0; // no-op, matches mpv behaviour on empty string
        }

        match tokens[0] {
            "cycle" if tokens.len() == 2 => match tokens[1] {
                "pause" => {
                    // Same decision tree as mpv's `cycle` on a flag property.
                    let state = *self.state.lock();
                    if state.can_pause() {
                        self.do_pause()
                    } else if state.can_play() {
                        self.do_play()
                    } else {
                        0 // no-op in Idle/Loading/Error
                    }
                }
                "mute" => {
                    let cur = self.property("mute").unwrap_or(0.0);
                    self.set_property("mute", if cur == 0.0 { 1.0 } else { 0.0 })
                }
                other => {
                    // mpv's numeric `cycle` uses per-property cycle ranges
                    // (min/step/max, `m_option.c`); not defined in our ABI yet.
                    let e =
                        EngineError::NotFound(format!("cycle: '{other}' is not a flag property"));
                    self.set_error(&e);
                    e.c_code()
                }
            },

            "set" if tokens.len() == 3 => {
                let prop_val: f64 = match tokens[2].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        let e = EngineError::InvalidState(format!(
                            "set: '{}' is not a valid number",
                            tokens[2]
                        ));
                        self.set_error(&e);
                        return e.c_code();
                    }
                };
                self.set_property(tokens[1], prop_val)
            }

            "add" if tokens.len() == 3 => {
                let delta: f64 = match tokens[2].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        let e = EngineError::InvalidState(format!(
                            "add: '{}' is not a valid number",
                            tokens[2]
                        ));
                        self.set_error(&e);
                        return e.c_code();
                    }
                };
                // Read current → add delta → write back (mpv `cmd_add`).
                let Some(cur) = self.property(tokens[1]) else {
                    let e =
                        EngineError::NotFound(format!("add: property '{}' unavailable", tokens[1]));
                    self.set_error(&e);
                    return e.c_code();
                };
                self.set_property(tokens[1], cur + delta)
            }

            "seek" if tokens.len() >= 2 => {
                let secs: f64 = match tokens[1].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        let e = EngineError::InvalidState("seek: invalid seconds".into());
                        self.set_error(&e);
                        return e.c_code();
                    }
                };
                let relative = tokens.get(2).map(|t| *t == "relative").unwrap_or(false);
                let target = if relative {
                    (self.property("position").unwrap_or(0.0) + secs).max(0.0)
                } else {
                    secs
                };
                self.do_seek(target)
            }

            "stop" => {
                // Pause + seek to 0 (mpv `cmd_stop`: sets `stop_play = PT_STOP`,
                // which flushes the queue and seeks to 0; `command.c:6644`).
                self.do_pause();
                self.do_seek(0.0)
            }

            // --- ABI 0.7 playlist commands (thin delegates to the same
            // internals the `engine_playlist_*` externs wrap) ---
            "playlist-next" => self.playlist_next_internal(),
            "playlist-prev" => self.playlist_prev_internal(),
            "playlist-clear" => self.playlist_clear_internal(),
            "loadfile" if tokens.len() >= 2 => {
                // mpv `loadfile <path> [append]` (subset: paths with spaces are
                // unsupported through the ASCII-whitespace tokeniser — C callers
                // use `engine_load_file` / `engine_playlist_append`).
                let path = tokens[1];
                if tokens.get(2) == Some(&"append") {
                    if path.is_empty() {
                        let e = EngineError::InvalidState("loadfile: empty path".into());
                        self.set_error(&e);
                        e.c_code()
                    } else {
                        self.playlist.append(path.to_owned());
                        self.flush_properties();
                        0
                    }
                } else {
                    // Default `replace`: keep the current index pointing at
                    // what is playing (§3c).
                    if self.playlist.is_empty() {
                        self.playlist.append(path.to_owned());
                    } else if self.playlist.replace_current(path.to_owned()).is_none() {
                        // Unreachable (non-empty implies pos is Some), but never
                        // panic on a command path — fall back to append.
                        self.playlist.append(path.to_owned());
                    }
                    self.load_path(path, false)
                }
            }
            "loadfile" => {
                let e = EngineError::InvalidState("loadfile: missing path".into());
                self.set_error(&e);
                e.c_code()
            }

            other => {
                let e = EngineError::NotFound(format!("unknown command '{other}'"));
                self.set_error(&e);
                e.c_code()
            }
        }
    }
}
