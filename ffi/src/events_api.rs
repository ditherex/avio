use std::ffi::CString;
use std::os::raw::{c_char, c_double, c_int};
use std::time::Duration;

use engine_core::EngineError;
use engine_core::{PlaybackState, PropertyValue};
use once_cell::sync::Lazy;

use crate::context::EngineCtx;
use crate::load::should_auto_advance;
use crate::support::CREATE_ERROR;
use crate::EngineBackend;
use crate::engine_backend_t;
use crate::{EngineEvent, EngineEventData};
use crate::{FileLoadedData, PropertyChangedData, VideoReconfigData};
use crate::{AsyncReplyData, GetPropertyReplyData, HookData, LogMessageData};
use crate::support::ffi_guard;
use crate::{
    ENGINE_EVENT_AUDIO_RECONFIG, ENGINE_EVENT_COMMAND_REPLY, ENGINE_EVENT_END_OF_FILE,
    ENGINE_EVENT_ERROR, ENGINE_EVENT_FILE_LOADED, ENGINE_EVENT_GET_PROPERTY_REPLY,
    ENGINE_EVENT_HOOK, ENGINE_EVENT_LOG_MESSAGE, ENGINE_EVENT_NONE,
    ENGINE_EVENT_PLAYBACK_RESTART, ENGINE_EVENT_PROPERTY_CHANGED, ENGINE_EVENT_QUEUE_OVERFLOW,
    ENGINE_EVENT_SEEK_DONE, ENGINE_EVENT_SEEK_START, ENGINE_EVENT_SET_PROPERTY_REPLY,
    ENGINE_EVENT_SHUTDOWN, ENGINE_EVENT_START_FILE, ENGINE_EVENT_VIDEO_RECONFIG,
    ENGINE_EVENT_WARNING,
};

// ── Event system ─────────────────────────────────────────────────────────────

/// Wait for an event, blocking for at most `timeout_seconds`.
///
/// Writes the event into `*out`. Returns 1 if an event was available, 0 on
/// timeout, negative on error (-100 on null ctx/out).
///
/// Timeout mapping: NaN and negative values poll (zero wait); infinite or
/// overflowing values wait without bound. No input panics.
///
/// EOF auto-advance (ABI 0.7): the call that dequeues an `EndOfFile` also
/// performs the playlist advance — when the state is still `Ended` (the
/// stale-EOF guard, §4c) and a next entry exists, that entry is loaded and
/// auto-played *before* the `EndOfFile` is mapped into `*out`, so the
/// consumer-visible sequence is `END_OF_FILE` (entry N) → `FILE_LOADED`
/// (entry N+1, already `Playing`). This is a documented divergence from mpv
/// (whose core thread drives the advance; `loadfile.c:2281–2294`): the
/// one-threading-model rule forbids a background advance thread and the
/// render thread must never open a demuxer, so the advance executes on the
/// thread that dequeues the EOF. Consequences, stated plainly:
/// * **Event delivery drives the advance** — a consumer that only pops frames
///   and never drains events sees no advance (the bounded bus already
///   requires draining).
/// * The dequeuing call pays a synchronous demux open (same cost class as
///   `engine_load_file`); `timeout == 0` polling callers pay it too.
/// * An advance target that fails to open leaves state `Error` with an `Error`
///   event queued behind the in-hand `EndOfFile` (no skip-broken-entry).
/// * Frames acquired but not released across an advance hit the pre-existing
///   cross-session release hazard (same as an `engine_load_file` reload):
///   drain or release all frames before advancing; behaviour on violation is
///   best-effort recycle, never memory-unsafety.
#[no_mangle]
pub unsafe extern "C" fn engine_wait_event(
    ctx: *mut EngineCtx,
    out: *mut EngineEvent,
    timeout_seconds: c_double,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        let Some(out) = (unsafe { out.as_mut() }) else {
            let e = EngineError::Other(anyhow::anyhow!("engine_wait_event: null out"));
            ctx.set_error(&e);
            return e.c_code();
        };
        // S12a: drain the log tap first so subscribed messages surface on this
        // call, ahead of whatever the bus wait returns (queued bus events still
        // win per-event — pumped messages append behind them). S10: then execute
        // pending async requests the same way (replies append behind log events
        // and queued bus events — sync stays the fast path, async rides along).
        ctx.pump_logs();
        ctx.pump_async();
        // `from_secs_f64` panics on NaN, negative, infinite, and overflowing
        // input, and a panic must never cross this boundary. Saturate instead:
        // NaN and negative poll (zero wait, the historical `.max(0.0)` mapping),
        // infinite and overflowing wait without bound.
        let timeout = Duration::try_from_secs_f64(timeout_seconds).unwrap_or_else(|_| {
            if timeout_seconds.is_nan() || timeout_seconds < 0.0 {
                Duration::ZERO
            } else {
                Duration::MAX
            }
        });
        match ctx.event_bus.wait(timeout) {
            None => 0, // timeout
            Some(ev) => {
                // EOF auto-advance (§4b): only the current session's EOF advances
                // (stale-EOF guard — see `should_auto_advance`).
                if matches!(ev, engine_core::EngineEvent::EndOfFile)
                    && should_auto_advance(*ctx.state.lock(), ctx.playlist.next_index().is_some())
                {
                    // `next_index` was `Some` above; `move_to` cannot fail.
                    if let Some(path) = ctx
                        .playlist
                        .next_index()
                        .and_then(|idx| ctx.playlist.move_to(idx))
                        .map(|e| e.path.clone())
                    {
                        let rc = ctx.load_path(&path, /* autoplay */ true);
                        if rc != 0 {
                            *ctx.state.lock() = PlaybackState::Error;
                            let msg = ctx
                                .last_error
                                .lock()
                                .as_ref()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "playlist auto-advance failed".to_owned());
                            ctx.event_bus.push(engine_core::EngineEvent::Error(msg));
                        }
                    }
                }
                out._pad = 0;
                // Zero the whole union before mapping: each arm below writes one
                // member, and the remaining bytes would otherwise stay
                // uninitialized (up to 63 of 64). Zero is a valid bit pattern for
                // every member (0, 0.0, NULL).
                // SAFETY: all-zero reads as valid for every union member.
                out.data = unsafe { std::mem::zeroed() };
                // Map internal event to C struct.
                match ev {
                    engine_core::EngineEvent::EndOfFile => {
                        out.event_type = ENGINE_EVENT_END_OF_FILE;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::Shutdown => {
                        out.event_type = ENGINE_EVENT_SHUTDOWN;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::FileLoaded {
                        duration,
                        video_streams,
                        audio_streams,
                    } => {
                        out.event_type = ENGINE_EVENT_FILE_LOADED;
                        out.data = EngineEventData {
                            file_loaded: FileLoadedData {
                                duration_seconds: duration.map(|d| d.as_secs_f64()).unwrap_or(-1.0),
                                video_streams,
                                audio_streams,
                            },
                        };
                    }
                    engine_core::EngineEvent::SeekComplete { position } => {
                        out.event_type = ENGINE_EVENT_SEEK_DONE;
                        out.data = EngineEventData {
                            seek_position_seconds: position.as_secs_f64(),
                        };
                    }
                    engine_core::EngineEvent::Warning(message) => {
                        out.event_type = ENGINE_EVENT_WARNING;
                        // Back the `message` pointer with context-owned storage so
                        // it stays valid until the next `wait_event` (mpv
                        // `mpv_event::data` lifetime). NUL-lossy: a message with
                        // an interior NUL is truncated rather than rejected.
                        let owned = CString::new(message.as_str()).unwrap_or_default();
                        let ptr = owned.as_ptr();
                        ctx.event_message = Some(owned);
                        out.data = EngineEventData { message: ptr };
                    }
                    engine_core::EngineEvent::Error(message) => {
                        out.event_type = ENGINE_EVENT_ERROR;
                        let owned = CString::new(message.as_str()).unwrap_or_default();
                        let ptr = owned.as_ptr();
                        ctx.event_message = Some(owned);
                        out.data = EngineEventData { message: ptr };
                    }
                    engine_core::EngineEvent::EventQueueOverflow => {
                        out.event_type = ENGINE_EVENT_QUEUE_OVERFLOW;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::PropertyChanged { id, kind, value } => {
                        out.event_type = ENGINE_EVENT_PROPERTY_CHANGED;
                        out.data = EngineEventData {
                            property: PropertyChangedData {
                                property_id: id,
                                property_kind: kind.to_c_code(),
                                property_value: value,
                            },
                        };
                    }
                    engine_core::EngineEvent::StartFile => {
                        out.event_type = ENGINE_EVENT_START_FILE;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::PlaybackRestart => {
                        out.event_type = ENGINE_EVENT_PLAYBACK_RESTART;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::VideoReconfig { width, height } => {
                        out.event_type = ENGINE_EVENT_VIDEO_RECONFIG;
                        out.data = EngineEventData {
                            video_reconfig: VideoReconfigData { width, height },
                        };
                    }
                    engine_core::EngineEvent::AudioReconfig => {
                        out.event_type = ENGINE_EVENT_AUDIO_RECONFIG;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::SeekStart => {
                        out.event_type = ENGINE_EVENT_SEEK_START;
                        out.data = EngineEventData { none: 0 };
                    }
                    engine_core::EngineEvent::LogMessage(msg) => {
                        out.event_type = ENGINE_EVENT_LOG_MESSAGE;
                        // Back all three pointers with context-owned storage (mpv
                        // `mpv_event::data` lifetime); NUL-lossy, never an error.
                        let prefix = CString::new(msg.prefix.as_str()).unwrap_or_default();
                        let level = CString::new(msg.level_str()).unwrap_or_default();
                        let text = CString::new(msg.text.as_str()).unwrap_or_default();
                        let (p_ptr, l_ptr, t_ptr) =
                            (prefix.as_ptr(), level.as_ptr(), text.as_ptr());
                        ctx.event_log = Some((prefix, level, text));
                        out.data = EngineEventData {
                            log_message: LogMessageData {
                                prefix: p_ptr,
                                level: l_ptr,
                                text: t_ptr,
                                log_level: c_int::from(msg.level_numeric()),
                            },
                        };
                    }
                    engine_core::EngineEvent::Hook { name, id, userdata } => {
                        out.event_type = ENGINE_EVENT_HOOK;
                        // Back the `name` pointer with context-owned storage (mpv
                        // `mpv_event::data` lifetime); NUL-lossy, never an error.
                        let owned = CString::new(name.as_str()).unwrap_or_default();
                        let ptr = owned.as_ptr();
                        ctx.event_hook_name = Some(owned);
                        out.data = EngineEventData {
                            hook: HookData {
                                name: ptr,
                                id,
                                reply_userdata: userdata,
                            },
                        };
                    }
                    engine_core::EngineEvent::CommandReply { userdata, error } => {
                        out.event_type = ENGINE_EVENT_COMMAND_REPLY;
                        out.data = EngineEventData {
                            async_reply: AsyncReplyData {
                                reply_userdata: userdata,
                                error,
                                _pad: 0,
                            },
                        };
                    }
                    engine_core::EngineEvent::SetPropertyReply { userdata, error } => {
                        out.event_type = ENGINE_EVENT_SET_PROPERTY_REPLY;
                        out.data = EngineEventData {
                            async_reply: AsyncReplyData {
                                reply_userdata: userdata,
                                error,
                                _pad: 0,
                            },
                        };
                    }
                    engine_core::EngineEvent::GetPropertyReply {
                        userdata,
                        kind,
                        value,
                        error,
                    } => {
                        out.event_type = ENGINE_EVENT_GET_PROPERTY_REPLY;
                        // Flatten the natural format onto the double/string pair
                        // (FLAG as 0.0/1.0, the observe-channel convention;
                        // STRING beside a -1.0 sentinel, the `engine_get_property`
                        // not-double-readable rule). The string pointer rides
                        // context-owned storage (mpv `mpv_event::data` lifetime);
                        // NUL-lossy, never an error.
                        let is_string = matches!(value, PropertyValue::String(_));
                        let (value_double, value_string) = match value {
                            PropertyValue::Double(v) => (v, std::ptr::null()),
                            PropertyValue::Flag(b) => (if b { 1.0 } else { 0.0 }, std::ptr::null()),
                            PropertyValue::String(s) => {
                                let owned = CString::new(s.as_str()).unwrap_or_default();
                                let ptr = owned.as_ptr();
                                ctx.event_get_string = Some(owned);
                                (-1.0, ptr)
                            }
                        };
                        if !is_string {
                            ctx.event_get_string = None;
                        }
                        out.data = EngineEventData {
                            get_property_reply: GetPropertyReplyData {
                                reply_userdata: userdata,
                                property_kind: kind.to_c_code(),
                                error,
                                value_double,
                                value_string,
                            },
                        };
                    }
                    _ => {
                        out.event_type = ENGINE_EVENT_NONE;
                        out.data = EngineEventData { none: 0 };
                    }
                }
                1
            }
        }
    })
}

// ── Error reporting ───────────────────────────────────────────────────────────

/// Return a null-terminated UTF-8 string describing the last error on `ctx`.
///
/// When `ctx` is NULL, returns the last `engine_create` failure message (or a
/// static fallback when no create has failed yet).
/// The returned pointer is valid until the next call on this context.
#[no_mangle]
pub unsafe extern "C" fn engine_last_error(ctx: *const EngineCtx) -> *const c_char {
    ffi_guard(ctx, std::ptr::null(), || {
        static FALLBACK: Lazy<CString> = Lazy::new(|| CString::new("no context").unwrap());

        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            // Creation-time failure (if any) outlives the ctx that never existed.
            // Same aliasing caveat as the ctx path below: the pointer is valid
            // until the next failed create overwrites it.
            let guard = CREATE_ERROR.lock();
            return match &*guard {
                Some(s) => s.as_ptr(),
                None => FALLBACK.as_ptr(),
            };
        };

        let guard = ctx.last_error.lock();
        match &*guard {
            Some(s) => s.as_ptr(),
            None => {
                static NO_ERROR: Lazy<CString> = Lazy::new(|| CString::new("(no error)").unwrap());
                NO_ERROR.as_ptr()
            }
        }
    })
}

/// Return the string name of a backend enum value (e.g. "vulkan", "d3d11").
/// Returns "unknown" for unrecognised values.
#[no_mangle]
pub extern "C" fn engine_backend_name(backend: engine_backend_t) -> *const c_char {
    ffi_guard(std::ptr::null(), std::ptr::null(), || {
        static VULKAN: Lazy<CString> = Lazy::new(|| CString::new("vulkan").unwrap());
        static D3D11: Lazy<CString> = Lazy::new(|| CString::new("d3d11").unwrap());
        static D3D12: Lazy<CString> = Lazy::new(|| CString::new("d3d12").unwrap());
        static METAL: Lazy<CString> = Lazy::new(|| CString::new("metal").unwrap());
        static UNKNOWN: Lazy<CString> = Lazy::new(|| CString::new("unknown").unwrap());

        let s = match backend {
            EngineBackend::Vulkan => &*VULKAN,
            EngineBackend::D3D11 => &*D3D11,
            EngineBackend::D3D12 => &*D3D12,
            EngineBackend::Metal => &*METAL,
            // Defensive: a C caller may pass an out-of-range discriminant.
            #[allow(unreachable_patterns)]
            _ => &*UNKNOWN,
        };
        s.as_ptr()
    })
}

// ── Introspection names (libmpv parity S1) ───────────────────────────────────

/// Static client name (mpv `mpv_client_name`, `client.h:408` analog).
///
/// Single-ctx model: every context reports the same static `"avio-engine"`
/// (mpv gives each client a unique name; we have exactly one client per
/// context, so the name is a constant). `ctx` is accepted for mpv call-shape
/// parity and ignored — NULL-safe, still returns the static. The pointer is
/// valid forever; never free it.
#[no_mangle]
pub extern "C" fn engine_client_name(_ctx: *const EngineCtx) -> *const c_char {
    ffi_guard(_ctx, std::ptr::null(), || {
        static NAME: Lazy<CString> = Lazy::new(|| CString::new("avio-engine").unwrap());
        NAME.as_ptr()
    })
}

/// Static client id (mpv `mpv_client_id`, `client.h:425` analog).
///
/// Single-ctx model: the id is the constant 1 (mpv ids are never 0 or
/// negative, and never reused; with one client per context a constant
/// satisfies both). `ctx` is accepted for mpv call-shape parity and ignored —
/// NULL-safe, still returns 1.
#[no_mangle]
pub extern "C" fn engine_client_id(_ctx: *const EngineCtx) -> i64 {
    ffi_guard(_ctx, 1, || 1)
}

/// Static symbolic name for an `ENGINE_EVENT_*` code (mpv `mpv_event_name`,
/// `client.h:1392` analog).
///
/// Kebab-case names (`"file-loaded"`, `"seek-done"`, `"property-change"`,
/// `"start-file"`, `"playback-restart"`, `"video-reconfig"`, `"hook"`, …); see
/// [`engine_core::event_name`] for the full table. Returns NULL for
/// unknown codes (mpv parity — never a placeholder). The pointer is valid
/// forever; never free it.
#[no_mangle]
pub extern "C" fn engine_event_name(event_type: u32) -> *const c_char {
    ffi_guard(std::ptr::null(), std::ptr::null(), || {
        // One static per code: the table is fixed (14 events), so every returned
        // pointer is stable forever. Keyed by the ENGINE_EVENT_* constants (not
        // by the core table's strings) so a mistyped name fails the
        // `event_name_matches_core_table` test rather than drifting silently.
        static NONE: Lazy<CString> = Lazy::new(|| CString::new("none").unwrap());
        static EOF: Lazy<CString> = Lazy::new(|| CString::new("end-of-file").unwrap());
        static SHUTDOWN: Lazy<CString> = Lazy::new(|| CString::new("shutdown").unwrap());
        static LOADED: Lazy<CString> = Lazy::new(|| CString::new("file-loaded").unwrap());
        static SEEK: Lazy<CString> = Lazy::new(|| CString::new("seek-done").unwrap());
        static WARNING: Lazy<CString> = Lazy::new(|| CString::new("warning").unwrap());
        static ERROR: Lazy<CString> = Lazy::new(|| CString::new("error").unwrap());
        static OVERFLOW: Lazy<CString> = Lazy::new(|| CString::new("queue-overflow").unwrap());
        static PROP: Lazy<CString> = Lazy::new(|| CString::new("property-change").unwrap());
        static START: Lazy<CString> = Lazy::new(|| CString::new("start-file").unwrap());
        static RESTART: Lazy<CString> = Lazy::new(|| CString::new("playback-restart").unwrap());
        static VRECONFIG: Lazy<CString> = Lazy::new(|| CString::new("video-reconfig").unwrap());
        static ARECONFIG: Lazy<CString> = Lazy::new(|| CString::new("audio-reconfig").unwrap());
        static SEEKSTART: Lazy<CString> = Lazy::new(|| CString::new("seek-start").unwrap());
        static HOOK: Lazy<CString> = Lazy::new(|| CString::new("hook").unwrap());
        static LOGMSG: Lazy<CString> = Lazy::new(|| CString::new("log-message").unwrap());
        static CMDREPLY: Lazy<CString> = Lazy::new(|| CString::new("command-reply").unwrap());
        static SETREPLY: Lazy<CString> = Lazy::new(|| CString::new("set-property-reply").unwrap());
        static GETREPLY: Lazy<CString> = Lazy::new(|| CString::new("get-property-reply").unwrap());
        let s = match event_type {
            ENGINE_EVENT_NONE => &*NONE,
            ENGINE_EVENT_END_OF_FILE => &*EOF,
            ENGINE_EVENT_SHUTDOWN => &*SHUTDOWN,
            ENGINE_EVENT_FILE_LOADED => &*LOADED,
            ENGINE_EVENT_SEEK_DONE => &*SEEK,
            ENGINE_EVENT_WARNING => &*WARNING,
            ENGINE_EVENT_ERROR => &*ERROR,
            ENGINE_EVENT_QUEUE_OVERFLOW => &*OVERFLOW,
            ENGINE_EVENT_PROPERTY_CHANGED => &*PROP,
            ENGINE_EVENT_START_FILE => &*START,
            ENGINE_EVENT_PLAYBACK_RESTART => &*RESTART,
            ENGINE_EVENT_VIDEO_RECONFIG => &*VRECONFIG,
            ENGINE_EVENT_AUDIO_RECONFIG => &*ARECONFIG,
            ENGINE_EVENT_SEEK_START => &*SEEKSTART,
            ENGINE_EVENT_HOOK => &*HOOK,
            ENGINE_EVENT_LOG_MESSAGE => &*LOGMSG,
            ENGINE_EVENT_COMMAND_REPLY => &*CMDREPLY,
            ENGINE_EVENT_SET_PROPERTY_REPLY => &*SETREPLY,
            ENGINE_EVENT_GET_PROPERTY_REPLY => &*GETREPLY,
            _ => return std::ptr::null(),
        };
        s.as_ptr()
    })
}

// ── Wall clock (libmpv parity S4) ────────────────────────────────────────────

/// Monotonic microseconds (mpv `mpv_get_time_us`, `client.h:623` analog).
///
/// The *global* clock, not the playback position (use `engine_position` for
/// that). Null ctx ⇒ `-1` — a documented divergence: mpv returns the time
/// regardless of handle validity, but without a context we report no clock
/// rather than fabricate instance-independent state.
#[no_mangle]
pub extern "C" fn engine_get_time_us(ctx: *const EngineCtx) -> i64 {
    ffi_guard(ctx, -1, || {
        if ctx.is_null() {
            return -1;
        }
        engine_core::monotonic_us()
    })
}

/// Monotonic nanoseconds (mpv `mpv_get_time_ns`, `client.h:618` analog).
///
/// Same epoch as [`engine_get_time_us`]; equals `us * 1000` ± scheduling
/// jitter. Null ctx ⇒ `-1` (same divergence as `engine_get_time_us`).
#[no_mangle]
pub extern "C" fn engine_get_time_ns(ctx: *const EngineCtx) -> i64 {
    ffi_guard(ctx, -1, || {
        if ctx.is_null() {
            return -1;
        }
        engine_core::monotonic_ns()
    })
}
