use std::ffi::CStr;
use std::os::raw::{c_char, c_double, c_int};

use engine_core::{EngineError, PropertyKind};

use crate::context::EngineCtx;
use crate::support::ffi_guard;

// ── Property queries ─────────────────────────────────────────────────────────
/// Current [`PlaybackState`] as a stable C code (`ENGINE_STATE_*`), or -1 if
/// `ctx` is NULL. Pollable counterpart to `engine_wait_event`, mirroring mpv's
/// `pause`/`core-idle` properties.
#[no_mangle]
pub unsafe extern "C" fn engine_state(ctx: *const EngineCtx) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1;
        };
        engine_core::value_for(
            PropertyKind::State,
            &ctx.clock,
            &ctx.state.lock(),
            None,
            &ctx.params.lock(),
            &ctx.playlist,
            ctx.media.as_ref(),
        ) as c_int
    })
}

/// Read a property by name.
///
/// Supported names: `"position"` / `"time-pos"`, `"duration"`, `"state"`,
/// `"volume"`, `"speed"` / `"playback-speed"`, `"mute"`,
/// `"playlist-pos"`, `"playlist-count"`, `"chapter-list"`, `"track-list"`,
/// `"track-count"`.
///
/// String-typed properties (`"filename"`, `"path"`, `"media-title"`,
/// `"format"`, `"video-codec"`, `"audio-codec"`) are NOT double-readable:
/// they report -1.0 here — read them with `engine_get_property_string`.
/// NODE-typed properties (`"chapter-list"`, `"track-list"`) read here as
/// their entry count (mpv's `…/count` sub-paths); `"track-count"` is the same
/// scalar as a directly observable DOUBLE kind. Full trees come from
/// `engine_get_property_node`.
///
/// Returns the value on success, or -1.0 when the property is unavailable
/// (null ctx, null/unparseable name, no file loaded for position/duration,
/// unknown name).
///
/// The per-property helpers (`engine_position`, `engine_duration`,
/// `engine_state`) remain available for existing consumers.
///
/// **Null-safe from the start** (mpv `mpv_get_property` returns
/// `MPV_ERROR_INVALID_PARAMETER` for a null ctx); do not use `.expect()` here.
#[no_mangle]
pub unsafe extern "C" fn engine_get_property(
    ctx: *const EngineCtx,
    property_name: *const c_char,
) -> c_double {
    ffi_guard(ctx, -1.0, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1.0;
        };
        if property_name.is_null() {
            return -1.0;
        }

        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n,
            Err(_) => return -1.0,
        };

        // Delegate to the internal, non-FFI reader (Step 6½ uses it too).
        ctx.property(name).unwrap_or(-1.0)
    })
}

/// Register an observer for a property (mpv `mpv_observe_property` analog).
///
/// `id` is an opaque caller-chosen value that is echoed back on every
/// `ENGINE_EVENT_PROPERTY_CHANGED` event (mpv `reply_userdata`). `property_name`
/// is one of: `"position"` / `"time-pos"`, `"duration"`, `"state"`,
/// `"volume"`, `"speed"` / `"playback-speed"`, `"mute"`, `"filename"`,
/// `"path"`, `"media-title"`, `"format"`, `"video-codec"`, `"audio-codec"`,
/// `"playlist-pos"`, `"playlist-count"`, `"chapter-list"`, `"track-list"`,
/// `"track-count"`.
/// String-typed properties observe as a constant 0.0 placeholder (events stay
/// `f64`); read their text with `engine_get_property_string`. NODE-typed
/// properties (`chapter-list`/`track-list`) observe as their entry count —
/// the scalar mpv exposes as the `…/count` sub-paths — so a length change
/// fires; same-length content swaps do not (compare the NODE for identity).
/// `track-count` is the directly observable DOUBLE form of that scalar.
/// The observer receives an
/// initial event with the current value, then an event on every subsequent
/// change. Events are delivered over the same bounded bus as `engine_wait_event`.
///
/// Returns 0 on success, or a negative error code (unknown property = -6
/// `ENGINE_ERR_NOT_FOUND`; id already in use = -5 `ENGINE_ERR_INVALID_STATE`).
#[no_mangle]
pub unsafe extern "C" fn engine_observe_property(
    ctx: *mut EngineCtx,
    id: u64,
    property_name: *const c_char,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if property_name.is_null() {
            // No ctx-independent channel exists for this error, but ctx is live
            // here so the diagnostic is recorded.
            let err = EngineError::InvalidState("null property name".into());
            ctx.set_error(&err);
            return err.c_code();
        };

        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n.to_owned(),
            Err(_) => {
                let err = EngineError::InvalidState("property name is not valid UTF-8".into());
                ctx.set_error(&err);
                return err.c_code();
            }
        };
        let Some(kind) = PropertyKind::from_name(&name) else {
            let err = EngineError::NotFound(format!("unknown property '{name}'"));
            ctx.set_error(&err);
            return err.c_code();
        };

        if !ctx.properties.lock().observe(id, kind) {
            let err = EngineError::InvalidState(format!("observer id {id} already in use"));
            ctx.set_error(&err);
            return err.c_code();
        }

        // Force the initial event (mpv sets `change_ts = 1 // force initial event`,
        // `client.c:1560`) so a consumer that observes then waits never hangs on
        // the current value.
        ctx.flush_properties();
        0
    })
}

/// Remove every observer registered with `id` (mpv `mpv_unobserve_property`
/// analog). Pass `id = 0` to remove all observers.
///
/// Returns the number of observers removed (>= 0), or a negative error code if
/// `ctx` is NULL.
#[no_mangle]
pub unsafe extern "C" fn engine_unobserve_property(ctx: *mut EngineCtx, id: u64) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return EngineError::InvalidState("null ctx".into()).c_code();
        };
        ctx.properties.lock().unobserve(id) as c_int
    })
}

/// Set a property by name.
///
/// Supported writable properties:
/// - `"volume"` — soft volume 0.0–200.0, default 100.0 (mpv `volume`)
/// - `"speed"` / `"playback-speed"` — playback rate 0.01–100.0 (mpv `speed`)
/// - `"mute"` — 0.0 = unmuted, non-zero = muted (mpv `mute`)
/// - `"pause"` — 0.0 = play, non-zero = pause (alias; calls `do_play`/`do_pause`)
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (e.g. set pause with no file loaded)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
/// -100  out-of-range value, or null ctx
///
/// mpv reference: `mpv_set_property`, `player/client.c:1311`;
/// property table `player/command.c:4653–4888`.
#[no_mangle]
pub unsafe extern "C" fn engine_set_property(
    ctx: *mut EngineCtx,
    property_name: *const c_char,
    value: c_double,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        // A null ctx cannot be reported through `set_error`; return the code.
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if property_name.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null property name"));
            ctx.set_error(&e);
            return e.c_code();
        }

        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n.to_owned(),
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };

        ctx.set_property(&name, value)
    })
}

/// Reset a writable property to its default (mpv `mpv_del_property`,
/// `client.h:1096` analog).
///
/// Writable DOUBLE/FLAG properties reset to defaults (`volume → 100`,
/// `speed → 1`, `mute → false`); read-only kinds (position/duration/state,
/// all STRING properties), the `"pause"` alias, and unknown names ⇒ `-6`
/// `ENGINE_ERR_NOT_FOUND`; null ctx ⇒ `-100`.
///
/// mpv reference: `mpv_del_property`, `client.h:1096` ("equivalent to running
/// the command `del [name]`").
#[no_mangle]
pub unsafe extern "C" fn engine_del_property(
    ctx: *mut EngineCtx,
    property_name: *const c_char,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        // A null ctx cannot be reported through `set_error`; return the code.
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if property_name.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null property name"));
            ctx.set_error(&e);
            return e.c_code();
        }

        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n.to_owned(),
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };

        ctx.del_property(&name)
    })
}
