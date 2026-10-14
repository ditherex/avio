use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::Duration;

use engine_core::{EngineError, LogLevel};

use crate::context::EngineCtx;
use crate::support::ffi_guard;

impl EngineCtx {
    /// Register a hook handler (body of `engine_hook_add`; never re-enters
    /// the extern surface).
    pub(crate) fn hook_add(&mut self, userdata: u64, name: &str, priority: i32) -> c_int {
        let seq = self.hook_seq;
        self.hook_seq = self.hook_seq.wrapping_add(1);
        self.hooks.push(HookRegistration {
            userdata,
            name: name.to_owned(),
            priority,
            seq,
        });
        0
    }

    /// Answer a blocked hook (body of `engine_hook_continue`).
    ///
    /// Removes the pending entry (exactly-once) and wakes the blocked
    /// `load_path` thread. Unknown / already-continued / already-timed-out
    /// ids ⇒ `-6` (mpv `MPV_ERROR_INVALID_PARAMETER` maps to our not-found
    /// code here, matching the unknown-`property_kind` `-6` precedent —
    /// the id names nothing pending).
    pub(crate) fn hook_continue(&mut self, id: u64) -> c_int {
        let Some(entry) = self.pending_hooks.remove(&id) else {
            let e = EngineError::NotFound(format!("unknown hook id {id}"));
            self.set_error(&e);
            return e.c_code();
        };
        let (lock, cvar) = &*entry.done;
        *lock.lock().expect("hook latch poisoned") = true;
        cvar.notify_one();
        0
    }

    /// Run every handler registered for `hook_name`, in (priority, seq)
    /// order, blocking the caller thread until each continues (mpv
    /// `loadfile.c:1201-1212`).
    ///
    /// No registrations ⇒ returns immediately (unknown names never fire, mpv
    /// `client.h:1814-1818` parity). Otherwise flushes pending
    /// observed-property values first (mpv `client.c:922-940`), then per
    /// handler: allocates a continuation id, pushes `HOOK`, and parks on the
    /// latch until `engine_hook_continue` or [`HOOK_CONTINUE_TIMEOUT`].
    /// Timeout auto-continues the load and pushes a `Warning` (documented
    /// divergence: mpv blocks indefinitely). Holds no lock the continuer
    /// needs (plan-11 Step 6½ rule) — while parked, no ctx state is touched.
    pub(crate) fn fire_hooks(&mut self, hook_name: &str) {
        let mut ordered: Vec<u64> = {
            let mut matched: Vec<&HookRegistration> =
                self.hooks.iter().filter(|h| h.name == hook_name).collect();
            matched.sort_by_key(|h| (h.priority, h.seq));
            matched.iter().map(|h| h.userdata).collect()
        };
        if ordered.is_empty() {
            return;
        }
        // Property-drain-first: pending observed values flush before HOOK.
        self.flush_properties();
        for userdata in ordered.drain(..) {
            // Allocate a collision-free continuation id (never 0).
            let mut id = self.next_hook_id;
            while id == 0 || self.pending_hooks.contains_key(&id) {
                id = id.wrapping_add(1);
                if id == 0 {
                    id = 1;
                }
            }
            self.next_hook_id = id.wrapping_add(1);
            if self.next_hook_id == 0 {
                self.next_hook_id = 1;
            }
            let latch: Arc<(StdMutex<bool>, Condvar)> =
                Arc::new((StdMutex::new(false), Condvar::new()));
            self.pending_hooks.insert(
                id,
                PendingHook {
                    name: hook_name.to_owned(),
                    userdata,
                    done: Arc::clone(&latch),
                },
            );
            self.event_bus.push(engine_core::EngineEvent::Hook {
                name: hook_name.to_owned(),
                id,
                userdata,
            });
            let (lock, cvar) = &*latch;
            let guard = lock.lock().expect("hook latch poisoned");
            let (guard, _wait) = cvar
                .wait_timeout_while(guard, HOOK_CONTINUE_TIMEOUT, |done| !*done)
                .expect("hook latch poisoned");
            if *guard {
                // Continued in time: the entry is already gone (removed by
                // `hook_continue`); nothing to do.
            } else {
                drop(guard);
                // Timeout: auto-continue. Drop the entry so a racing late
                // continue reports unknown-id (exactly-once preserved), warn
                // so the stall is visible, and log it for tap subscribers
                // (S12a producer — same text on both channels).
                self.pending_hooks.remove(&id);
                let stall =
                    format!("hook '{hook_name}' id {id} timed out after 5 s — auto-continued");
                self.push_log("hook", LogLevel::Warn, &stall);
                self.event_bus
                    .push(engine_core::EngineEvent::Warning(stall));
            }
        }
    }
}

// ── Hooks (libmpv parity S9) ───────────────────────────────────────────────
// `engine_hook_add` / `engine_hook_continue` + the `HOOK` event.
//
// mpv precedent (`../mpv`, verified 2026-10-10): hook set is load-lifecycle
// only — `on_load` (`loadfile.c:1884`), `on_load_fail` (`:1896`),
// `on_preloaded` (`:1938`), `on_loaded` (`:1986`), `on_unload` (`:2109`),
// `on_before_start_file` (`:1795`), `on_after_end_file` (`:2201`); C API
// `mpv_hook_add` (`client.h:1821`) / `mpv_hook_continue` (`:1840`); unknown
// names never fire but registration succeeds (`:1814-1818`); no removal, only
// auto-remove with the handle (`:1792-1796`); destroyed-mid-hook
// auto-continues (`command.c:206-217`); double/unknown-id continue is
// INVALID_PARAMETER (`command.c:273-298`); no cancel (`:1826-1830`);
// priority: lower first, ties in registration order (`:1800-1808`,
// `command.c:compare_hook`); the load path idles until every handler
// continues (`loadfile.c:1201-1212`, indefinitely); pending observed-property
// values flush before hook delivery (`client.c:922-940`).
//
// v1 shape (gate `04-decisions.md` 2026-10-10): `on_load` / `on_preloaded` /
// `on_loaded` only (`on_load_fail`, `on_unload`, `on_before_start_file` /
// `on_after_end_file` are sequenced follow-ups, no new gate); the
// caller-thread `load_path` blocks on a continuation latch (never
// decode/render threads); 5 s timeout then auto-continue + `WARNING` (mpv
// blocks indefinitely — we do not); continue exactly once; `HOOK` is born
// S7-gated (default ON) and node-serialisable (S5 rule).

/// v1 hook points (gate: max 3 to start; unknown names register but never
/// fire — mpv `client.h:1814-1818` parity).
pub(crate) const HOOK_POINTS: [&str; 3] = ["on_load", "on_preloaded", "on_loaded"];

/// Bound on a blocked hook: 5 s, then auto-continue + `WARNING` (gate Q4
/// resolution — far above normal sub-second continue latency, below the 30 s
/// harness `ENTRY_TIMEOUT`; the soak test pins it).
const HOOK_CONTINUE_TIMEOUT: Duration = Duration::from_secs(5);

/// One `engine_hook_add` registration.
pub(crate) struct HookRegistration {
    /// Echoed in the `HOOK` event (`mpv_event::reply_userdata`); 0 is legal
    /// (consumers must check the event id first — non-replies carry 0 too,
    /// mpv `client.h:117-125` caveat).
    userdata: u64,
    /// Hook point name (only [`HOOK_POINTS`] ever fire).
    name: String,
    /// Lower runs first (mpv `client.h:1800-1808`).
    priority: i32,
    /// Registration order (ties run in registration order).
    seq: u64,
}

/// One hook currently blocked in [`EngineCtx::fire_hooks`].
#[allow(dead_code)] // `name`/`userdata` are debug attribution, read by a debugger only
pub(crate) struct PendingHook {
    /// Hook point name (for diagnostics).
    name: String,
    /// Echo of the registration userdata (unused after push; kept so a
    /// debugger can attribute a stuck hook).
    userdata: u64,
    /// Set + notified by the first `engine_hook_continue`; waited on (with
    /// [`HOOK_CONTINUE_TIMEOUT`]) by the blocked `load_path` thread.
    done: Arc<(StdMutex<bool>, Condvar)>,
}

// ── Hooks (libmpv parity S9) ─────────────────────────────────────────────────
// `engine_hook_add` / `engine_hook_continue`.
//
// One threading model: the thread driving `load_path` (the caller's extern
// thread) blocks on the continuation latch — never the decode/render
// threads. The embedder continues from whichever thread drains
// `engine_wait_event` (typically another thread).

/// Register a hook handler (mpv `mpv_hook_add`, `client.h:1821` analog).
///
/// The next load reaching the named point emits one `ENGINE_EVENT_HOOK` per
/// matching registration (lower `priority` first, ties in registration order
/// — mpv `client.h:1800-1808` parity; use 0 as a neutral default) and blocks
/// until `engine_hook_continue`. v1 points: `"on_load"` (before the demux
/// open), `"on_preloaded"` (after probing, before session spawn),
/// `"on_loaded"` (after the session is built, before first play).
///
/// Unknown names register successfully but never fire (mpv `:1814-1818`
/// parity — a typo costs silence, not an error; `engine_event_name` will not
/// help you here). Registrations cannot be removed (mpv `:1792-1796`); they
/// die with the context. `reply_userdata` echoes in the `HOOK` event (0 is
/// legal but non-replies carry 0 too — check the event id first, mpv
/// `client.h:117-125`).
///
/// Do not call from inside the S7 wakeup C callback (no ABI calls there, full
/// stop). Destroying the context mid-hook is a caller bug — serialize API
/// calls (mpv's destroyed-mid-hook auto-continue is a multi-client nicety our
/// single-ctx model does not mirror).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx / null
/// name, `-5` on non-UTF-8 name.
///
/// mpv reference: `mpv_hook_add`, `client.h:1790-1821` (+ hook list
/// `DOCS/man/input.rst:2040-2093`, call sites `player/loadfile.c`).
#[no_mangle]
pub unsafe extern "C" fn engine_hook_add(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
    name: *const c_char,
    priority: c_int,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if name.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("hook_add: null name"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let name = match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(n) => n,
            Err(_) => {
                let e = EngineError::InvalidState("hook name is not valid UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        ctx.hook_add(reply_userdata, name, priority)
    })
}

/// Answer a blocked hook (mpv `mpv_hook_continue`, `client.h:1840` analog).
///
/// Pass the `id` from the `HOOK` event's `hook` member. Resumes the blocked
/// `load_path` exactly once; there is no cancel or stop (mpv `:1826-1830`).
/// Calling twice for one `HOOK`, passing an unknown id (including one that
/// already timed out — the 5 s auto-continue preserves exactly-once), or
/// answering on the wrong context is an error (mpv: "explicitly undefined
/// behavior" — ours is a checked `-6`, never UB).
///
/// A hook that is never continued blocks its load for 5 s, then auto-continues
/// with an `ENGINE_EVENT_WARNING` (documented divergence: mpv blocks
/// indefinitely; a dead embedder must not wedge a load forever).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx, `-6`
/// on unknown / already-answered id.
///
/// mpv reference: `mpv_hook_continue`, `client.h:1840-1848` (+
/// `player/command.c:273-298`).
#[no_mangle]
pub unsafe extern "C" fn engine_hook_continue(ctx: *mut EngineCtx, id: u64) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.hook_continue(id)
    })
}
