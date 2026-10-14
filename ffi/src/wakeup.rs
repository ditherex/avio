use std::os::raw::{c_int, c_void};
use std::sync::Arc;

use engine_core::EngineError;

use crate::context::EngineCtx;
use crate::support::ffi_guard;
use crate::ENGINE_EVENT_SHUTDOWN;

// ── Wakeup + event mask (libmpv parity S7) ─────────────────────────────────
// `engine_request_event` / `engine_wakeup` / `engine_set_wakeup_callback` /
// `engine_get_wakeup_pipe`.
//
// Mirrors mpv `client.h:1671-1902` (verified 2026-10-10) over the S7 bus:
// the enable mask filters at push time (mpv `send_event`), a wake is not an
// event (`wait_event` returns 0 after a wake, never a fake event), the
// callback fires on every queued push/wake, and the pipe is a Unix
// non-blocking + cloexec pair created lazily (the §4 Q6 resolution: pipe,
// not `eventfd`, for portability and mpv `osdep/io.c` parity — `eventfd` is
// Linux-only with no benefit over the pipe mpv already uses; the Windows
// named-pipe equivalent is a documented follow-up, and the extern signature
// is fixed once so no second slice is needed).

// (The C callback + userdata cross the core boundary as plain `usize`
// addresses captured by the closure below — both are `Send + Sync`, and the
// round-trip is exact. The userdata pointer is never dereferenced on our
// side, only handed back to the C callback on the pushing/waking thread;
// the C contract owns its lifetime: valid until the callback is cleared or
// the context is destroyed. mpv fires its callback from arbitrary core
// threads the same way.)

/// Enable or disable delivery of one event (mpv `mpv_request_event`,
/// `client.h:1671` analog).
///
/// The mask filters at push time: disabling drops the event silently (no
/// queue entry, no callback, no pipe byte); events queued while enabled stay
/// deliverable. The mask defaults all-ON for every `ENGINE_EVENT_*` code, so
/// behaviour is unchanged until a consumer opts out (S8's new events are born
/// gated the same way — default ON, maskable OFF).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx or
/// `enable` not 0/1 (mpv `MPV_ERROR_INVALID_PARAMETER`); `-6` on unknown
/// `event_type` (no `engine_event_name`); `-5` when disabling `SHUTDOWN`
/// (mpv forbids it too — `MPV_ERROR_INVALID_PARAMETER` there; `-5` here so
/// the always-on policy is distinguishable from a generic parameter error).
///
/// mpv reference: `mpv_request_event`, `client.h:1660-1671` (+ mask check
/// `client.c:737-739`, default mask `client.c:294`).
#[no_mangle]
pub unsafe extern "C" fn engine_request_event(
    ctx: *mut EngineCtx,
    event_type: u32,
    enable: c_int,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        if enable != 0 && enable != 1 {
            let e = EngineError::Other(anyhow::anyhow!("enable must be 0 or 1"));
            ctx.set_error(&e);
            return e.c_code();
        }
        if event_type == ENGINE_EVENT_SHUTDOWN && enable == 0 {
            let e = EngineError::InvalidState("ENGINE_EVENT_SHUTDOWN cannot be disabled".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        match ctx.event_bus.set_enabled(event_type, enable == 1) {
            Ok(()) => 0,
            Err(_) => {
                let e = EngineError::NotFound(format!("unknown event {event_type}"));
                ctx.set_error(&e);
                e.c_code()
            }
        }
    })
}

/// Interrupt the blocking `engine_wait_event` (mpv `mpv_wakeup`,
/// `client.h:1735` analog).
///
/// Wakes the thread currently waiting in `engine_wait_event`, which then
/// returns 0 (never a fake event — a queued event still wins the race). If no
/// thread is waiting, the token pends and the next `wait_event` returns
/// immediately (no lost wakeups). Fires the wakeup callback and appends one
/// pipe byte, like every other wake source.
///
/// NULL-safe no-op (mpv would fault on a null handle; teardown races wake a
/// possibly-dead context, so hardening beats parity here — documented).
///
/// One threading model: no new threads — the waiter is already blocked in
/// `wait_event`; this only posts a coalesced token.
///
/// mpv reference: `mpv_wakeup`, `client.h:1735-1750` + `client.c:956-961`.
#[no_mangle]
pub unsafe extern "C" fn engine_wakeup(ctx: *mut EngineCtx) {
    ffi_guard(ctx as *const EngineCtx, (), || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return;
        };
        ctx.event_bus.wake();
    })
}

/// Set the wakeup callback (mpv `mpv_set_wakeup_callback`, `client.h:1773`
/// analog).
///
/// The callback fires on every queued event push and every wake. Only one
/// callback can be set (setting replaces). `cb == NULL` clears. Installing a
/// non-NULL callback invokes it once immediately (mpv parity,
/// `client.c:375-379`).
///
/// Restrictions, mpv `:1773` verbatim as they apply to us: the callback is
/// invoked from the pushing/waking thread (including the render thread) —
/// make no assumptions about the environment and return as soon as possible
/// (no long blocking waits; no unwinding out of the callback; do not change
/// thread-local state such as the floating-point environment). **You are not
/// allowed to call any engine API function inside the callback** — in
/// particular, do no processing in it; wake another thread that drains
/// `engine_wait_event` with no timeout until it returns 0. The callback is
/// strictly for notification. Note at most one invocation may cover multiple
/// queued events.
///
/// NULL ctx is a no-op (same hardening as [`engine_wakeup`]).
///
/// mpv reference: `mpv_set_wakeup_callback`, `client.h:1753-1773` +
/// `client.c:369-380`.
#[no_mangle]
pub unsafe extern "C" fn engine_set_wakeup_callback(
    ctx: *mut EngineCtx,
    cb: Option<extern "C" fn(*mut c_void)>,
    userdata: *mut c_void,
) {
    ffi_guard(ctx as *const EngineCtx, (), || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return;
        };
        match cb {
            None => ctx.event_bus.set_callback(None),
            Some(f) => {
                let faddr = f as usize;
                let uaddr = userdata as usize;
                ctx.event_bus.set_callback(Some(Arc::new(move || {
                    // SAFETY: `faddr` round-trips the valid fn pointer above
                    // (same type, exact size); `uaddr` is opaque handoff, never
                    // dereferenced here — only passed back to the C callback.
                    let g: extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(faddr) };
                    g(uaddr as *mut c_void);
                })));
            }
        }
    })
}

/// Read end of the wakeup pipe (mpv `mpv_get_wakeup_pipe`, `client.h:1902`
/// analog).
///
/// Unix `pipe` created lazily on first call (non-blocking + cloexec, mpv
/// `osdep/io.c:141` parity); the same fd on every later call; closed when the
/// context is destroyed. Every queued push/wake appends one byte (a full pipe
/// coalesces instead of blocking). Poll for `POLLIN`, then drain with `read`
/// and call `engine_wait_event(ctx, &ev, 0)` until it returns 0 — the pipe
/// contents are meaningless single bytes, and there is not necessarily one
/// byte per event (mpv example pattern, `:1902` docs).
///
/// Returns the fd, or `-1` on null ctx, on creation failure, or on non-Unix
/// platforms (Windows named-pipe equivalent is a documented follow-up; mpv
/// marks this deprecated upstream in favour of the callback — we keep it for
/// foreign-loop interop and say so).
///
/// Headless-test seam (no fd needed in unit tests): `engine_wakeup` then
/// `engine_wait_event(ctx, &ev, 0)` returns 0.
///
/// mpv reference: `mpv_get_wakeup_pipe`, `client.h:1786-1902` (deprecated
/// upstream) + `client.c:1934-1942`.
#[no_mangle]
pub unsafe extern "C" fn engine_get_wakeup_pipe(ctx: *const EngineCtx) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1;
        };
        ctx.event_bus.wake_pipe()
    })
}
