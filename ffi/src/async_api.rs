use std::ffi::CStr;
use std::os::raw::{c_char, c_double, c_int};

use engine_core::{AsyncOp, AsyncRequest, EngineError, PropertyKind};
use engine_core::unavailable_placeholder;

use crate::context::EngineCtx;
use crate::support::ffi_guard;
use crate::{command_node_argv, node_c_to_owned, node_read_error};
use crate::commands::read_c_argv;
use crate::EngineNodeC;

// ── Async family (libmpv parity S10) ─────────────────────────────────────────
// `engine_command_async` / `engine_command_node_async` /
// `engine_set_property_async` / `engine_get_property_async` /
// `engine_abort_async_command` / `engine_wait_async_requests` + the
// `COMMAND_REPLY` / `SET_PROPERTY_REPLY` / `GET_PROPERTY_REPLY` events.
//
// mpv precedent (`../mpv`, verified 2026-10-10): async = validate + reserve
// + enqueue + reply-as-event (`run_async`, `client.c:1074-1084`; slot
// reservation fails `MPV_ERROR_EVENT_QUEUE_FULL` when full/choked,
// `client.c:704-712`); abort is command-only and itself asynchronous
// (in-flight work runs to completion, `client.h:1019-1045`); no ordering
// ("asynchronous calls may be reordered arbitrarily", `client.h:127-129`);
// `wait_async_requests` drains pending replies without emptying the queue
// (`client.c:392-397`); reply shapes in the data table (`client.h:1595-1617`)
// with status in `mpv_event::error` (`:1589-1594`); `reply_userdata` echoes
// the request value, 0 is legal but non-replies carry 0 too (`:117-125`).
//
// Gate (`04-decisions.md` 2026-10-10, async): wake-slot dispatch — the work
// executes **synchronously inside the next `engine_wait_event` pump on the
// waiting thread**, posting the reply event and firing the S7 wake slot.
// **No new threads, ever.** Sync externs stay the fast path; async is a
// wrapper that posts a reply event, never a second implementation of the
// operation. Replies route through the `EventBus` under the S7 mask (born
// gated, default ON — a deliberate divergence: mpv's `send_reply` bypasses
// the mask via `append_event`).

impl EngineCtx {
    /// Validate-then-reserve-then-enqueue one async request (S10 issue path).
    ///
    /// The caller validated its arguments and built the owned [`AsyncOp`];
    /// this reserves the reply slot ([`EventBus::reserve_reply`]) and
    /// enqueues — reserve-first, so a choked bus fails the issue instead of
    /// silently dropping the reply later. Returns 0 with the request
    /// pending. No reply event follows an issue failure (mpv
    /// `mpv_command_async` parity: "the only case when you do not receive an
    /// event is when the function call itself fails").
    pub(crate) fn issue_async(&mut self, userdata: u64, op: AsyncOp) -> c_int {
        if !self.event_bus.reserve_reply() {
            // Queue-full mapping note: mpv reports this as
            // `MPV_ERROR_EVENT_QUEUE_FULL` (-1), but our -1 is backend
            // unavailable (frozen since 0.1) — the condition surfaces as
            // -100 with an explicit `last_error`. Drain events and retry.
            let e = EngineError::Other(anyhow::anyhow!(
                "event queue full: async reply cannot be reserved (drain events and retry)"
            ));
            self.set_error(&e);
            return e.c_code();
        }
        self.async_table.push(AsyncRequest::new(userdata, op));
        0
    }

    /// Execute one pending async op through the sync internals and build its
    /// reply event (S10 pump workhorse).
    ///
    /// The async path posts a reply event around the *same* internals the
    /// sync externs wrap (`command_argv`, `set_property`, `property_typed`)
    /// — never a second implementation (plan-11 Step 6½ rule). Execution
    /// errors (unknown command, bad values, unavailable values) become the
    /// reply's error field; `last_error` records them like the sync path.
    pub(crate) fn exec_async(&mut self, req: AsyncRequest) -> engine_core::EngineEvent {
        let AsyncRequest { userdata, op, .. } = req;
        match op {
            AsyncOp::Command { argv } => {
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let rc = self.command_argv(&refs);
                engine_core::EngineEvent::CommandReply {
                    userdata,
                    error: rc,
                }
            }
            AsyncOp::SetProperty { name, value } => {
                let rc = self.set_property(&name, value);
                engine_core::EngineEvent::SetPropertyReply {
                    userdata,
                    error: rc,
                }
            }
            AsyncOp::GetProperty { name, kind } => match self.property_typed(&name) {
                Some(value) => engine_core::EngineEvent::GetPropertyReply {
                    userdata,
                    kind,
                    value,
                    error: 0,
                },
                None => {
                    // Reachable when the value became unavailable between
                    // issue and pump (e.g. a session-less `time-pos` after
                    // `playlist-clear`); unknown names cannot arrive here
                    // (rejected at issue) but stay checked, never panicking.
                    // Messages mirror `engine_get_property_string`.
                    let e = if PropertyKind::from_name(&name).is_none() {
                        EngineError::NotFound(format!("unknown property '{name}'"))
                    } else {
                        EngineError::InvalidState(format!(
                            "property '{name}' unavailable (no file loaded)"
                        ))
                    };
                    let code = e.c_code();
                    self.set_error(&e);
                    engine_core::EngineEvent::GetPropertyReply {
                        userdata,
                        kind,
                        value: unavailable_placeholder(kind),
                        error: code,
                    }
                }
            },
        }
    }

    /// Drain pending async requests, executing each synchronously and posting
    /// its reply (S10 pump).
    ///
    /// Called at the top of `engine_wait_event` (after [`EngineCtx::pump_logs`];
    /// queued bus events still win per-event — pumped replies append behind
    /// them) and by `engine_wait_async_requests`. Each entry, oldest first:
    /// cancelled ⇒ release the reservation, no execution, no reply;
    /// otherwise execute via [`EngineCtx::exec_async`] and post the reply
    /// with [`EventBus::push_reply`] (S7-mask-gated; the S7 wake slot fires
    /// on every delivered reply). Never consumes the event queue itself, so
    /// `wait_async_requests` does not empty it (mpv `client.c:392-397`
    /// parity).
    pub(crate) fn pump_async(&mut self) {
        while let Some(req) = self.async_table.pop_front() {
            if req.cancelled {
                // Aborted before execution: no side effects, no reply — but
                // the issue-time reservation must be handed back.
                self.event_bus.cancel_reserve();
                continue;
            }
            let reply = self.exec_async(req);
            self.event_bus.push_reply(reply);
        }
    }
}

/// Run a command asynchronously (mpv `mpv_command_async`, `client.h:995`
/// analog).
///
/// Validates `argv[0..argc]` (same codes as `engine_command_argv`),
/// reserves a reply slot, and enqueues. The command executes synchronously
/// inside the next `engine_wait_event` / `engine_wait_async_requests` pump
/// on the waiting thread (wake-slot dispatch — documented divergence from
/// mpv's core-thread-concurrent dispatch; **no new threads**), posting
/// `ENGINE_EVENT_COMMAND_REPLY` with the status in `async_reply.error`
/// (commands return status only — no result payload, the S6 empty-map
/// precedent). `reply_userdata` echoes in the reply (0 is legal but
/// non-replies carry 0 too — check the event id first, mpv
/// `client.h:117-125`).
///
/// No completion order is promised across concurrent async calls (mpv
/// `client.h:127-129` — match replies by `reply_userdata`, never by arrival
/// order). Commands that load (`loadfile`, `playlist-next/prev`) run the
/// hook protocol inline, exactly like their sync form (a blocked hook stalls
/// the pumping thread until continued).
///
/// Returns 0 with the reply pending, or a negative error code with no reply
/// following: `-100` on null ctx / null argv / `argc <= 0` / null element /
/// choked bus (reply slot unreservable — drain events and retry); `-5` on
/// non-UTF-8 element. Dispatch errors (unknown command, bad values) surface
/// in the reply's error field, not here.
///
/// Do not call from inside the S7 wakeup C callback (no ABI calls there).
///
/// mpv reference: `mpv_command_async`, `client.h:975-995` (+ `run_async`
/// `player/client.c:1074-1084`).
#[no_mangle]
pub unsafe extern "C" fn engine_command_async(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
    argv: *const *const c_char,
    argc: c_int,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        let args = match read_c_argv(argv, argc) {
            Ok(args) => args,
            Err(e) => {
                let code = e.c_code();
                ctx.set_error(&e);
                return code;
            }
        };
        ctx.issue_async(reply_userdata, AsyncOp::Command { argv: args })
    })
}

/// Run a NODE command asynchronously (mpv `mpv_command_node_async`,
/// `client.h:1012` analog).
///
/// Same as [`engine_command_async`], but the command arrives as a NODE:
/// `NODE_ARRAY` ⇒ positional argv, `NODE_MAP` ⇒ `_name`/`name` with
/// absent-or-empty `_flags` (the mpv `:948` named-arg caveat — anything else
/// ⇒ `-6`). The tree is validated + reduced to argv at issue (copy-then-use,
/// depth-64 gate); the pump runs the one command implementation. Replies
/// `ENGINE_EVENT_COMMAND_REPLY` (mpv parity — node-async replies are command
/// replies, never a second reply shape).
///
/// Returns 0 with the reply pending, or a negative error code with no reply
/// following: `-100` on null ctx/args, reserved formats 2/6/9, over-deep
/// nesting, null members, `num < 0`, missing/non-string `_name`, non-array
/// `_flags`, non-scalar array elements, or a choked bus; `-5` on non-UTF-8
/// strings; `-6` on named args / non-empty `_flags`.
///
/// Do not call from inside the S7 wakeup C callback (no ABI calls there).
///
/// mpv reference: `mpv_command_node_async`, `client.h:998-1012`.
#[no_mangle]
pub unsafe extern "C" fn engine_command_node_async(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
    args: *const EngineNodeC,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if args.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null node args"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let owned = match node_c_to_owned(args, 0) {
            Ok(n) => n,
            Err(code) => {
                let e = node_read_error(code);
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        let argv = match command_node_argv(&owned) {
            Ok(argv) => argv,
            Err(e) => {
                let code = e.c_code();
                ctx.set_error(&e);
                return code;
            }
        };
        ctx.issue_async(reply_userdata, AsyncOp::Command { argv })
    })
}

/// Set a property asynchronously (mpv `mpv_set_property_async`,
/// `client.h:1357` analog).
///
/// Validates the name is known (unknown ⇒ `-6`, no reply), reserves a reply
/// slot, and enqueues. The write executes through the `set_property`
/// internals in the next pump, posting `ENGINE_EVENT_SET_PROPERTY_REPLY`
/// with the status (no property payload, like mpv). Writable names are the
/// sync set (`volume`, `speed`/`playback-speed`, `mute`, the `pause` alias);
/// read-only names pass validation and fail at execution with `-6` in the
/// reply (mpv validates the value format at issue and the property at
/// execution — ours has no value format to check, so only known-ness gates
/// the issue).
///
/// Divergence from mpv's signature (documented): no `format`/`data` pair —
/// the value is the `double` the sync `engine_set_property` takes (string
/// writes stay sync via `engine_set_property_string`); format negotiation
/// is `engine_get_property_format`'s job.
///
/// Returns 0 with the reply pending, or a negative error code with no reply
/// following: `-100` on null ctx / null name / choked bus; `-5` on
/// non-UTF-8 name; `-6` on unknown name.
///
/// Do not call from inside the S7 wakeup C callback (no ABI calls there).
///
/// mpv reference: `mpv_set_property_async`, `client.h:1357-1380` (+ impl
/// `player/client.c:1382-1405`).
#[no_mangle]
pub unsafe extern "C" fn engine_set_property_async(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
    property_name: *const c_char,
    value: c_double,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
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
        if PropertyKind::from_name(&name).is_none() {
            let e = EngineError::NotFound(format!("property '{name}' is read-only or unknown"));
            ctx.set_error(&e);
            return e.c_code();
        }
        ctx.issue_async(reply_userdata, AsyncOp::SetProperty { name, value })
    })
}

/// Read a property asynchronously (mpv `mpv_get_property_async`,
/// `client.h:1507` analog).
///
/// Validates the name is known (unknown ⇒ `-6`, no reply), reserves a reply
/// slot, and enqueues. The read executes through the typed property readers
/// in the next pump, posting `ENGINE_EVENT_GET_PROPERTY_REPLY` with the
/// value in its natural format (`value_double` for DOUBLE/FLAG kinds —
/// FLAG as `0.0`/`1.0`; `value_string` for STRING kinds, `value_double`
/// `-1.0` beside it) plus the read status in `error`. A value that became
/// unavailable between issue and pump (e.g. session-less `time-pos` after
/// `playlist-clear`) replies the format placeholder with the negative
/// status.
///
/// Divergence from mpv's signature (documented): no `format` parameter —
/// the sync getters carry no format either (negotiation is
/// `engine_get_property_format`'s job); the reply always carries the
/// natural format.
///
/// Returns 0 with the reply pending, or a negative error code with no reply
/// following: `-100` on null ctx / null name / choked bus; `-5` on
/// non-UTF-8 name; `-6` on unknown name.
///
/// Do not call from inside the S7 wakeup C callback (no ABI calls there).
///
/// mpv reference: `mpv_get_property_async`, `client.h:1507-1520` (+ impl
/// `player/client.c:1522-1545`, read path `getproperty_fn`).
#[no_mangle]
pub unsafe extern "C" fn engine_get_property_async(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
    property_name: *const c_char,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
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
        let Some(kind) = PropertyKind::from_name(&name) else {
            let e = EngineError::NotFound(format!("unknown property '{name}'"));
            ctx.set_error(&e);
            return e.c_code();
        };
        ctx.issue_async(reply_userdata, AsyncOp::GetProperty { name, kind })
    })
}

/// Abort pending async commands with a matching id (mpv
/// `mpv_abort_async_command`, `client.h:1045` analog).
///
/// Marks every pending **command** (`command_async` / `command_node_async`)
/// entry with `reply_userdata` cancelled; the pump drops them without
/// execution or reply. Property asyncs register no abort entries (mpv
/// `client.c:1253-1255` parity), so aborting them — like aborting an unknown
/// id — is a silent no-op returning 0. There is no cancel/stop beyond this
/// (mpv `:1826-1830` hooks-analogous rule: abort is the only signal).
///
/// In-flight semantics: ops execute synchronously inside the pump with no
/// preemption point, so an abort landing between issue-return and reply
/// suppresses before execution; an op already picked up by the pump always
/// runs to completion (mpv `client.h:1019-1045` parity — "in-flight work runs
/// to completion", here collapsed to the pump's atomic drain). The effective
/// window is _after_ the issue call returns and _before_ the reply is posted
/// (the mpv `client.h:1038-1042` race note, quoted: "You have to be careful
/// of race conditions" in exactly that window).
///
/// Returns 0 always (silent no-ops included), or `-100` on null ctx.
///
/// mpv reference: `mpv_abort_async_command`, `client.h:1019-1045` (+ filter
/// `player/client.c:1253-1255`, trigger `client.c:403-424`).
#[no_mangle]
pub unsafe extern "C" fn engine_abort_async_command(
    ctx: *mut EngineCtx,
    reply_userdata: u64,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.async_table.abort_commands(reply_userdata);
        0
    })
}

/// Block until all async requests are done — synchronously (mpv
/// `mpv_wait_async_requests`, `client.h:1784` analog).
///
/// The headless test seam: drains the log tap, then executes every pending
/// request via [`EngineCtx::pump_async`] (posting replies) — without
/// consuming the event queue (mpv `client.c:392-397` parity: "the event queue
/// is not emptied"). Returns 0, or `-100` on null ctx.
///
/// Divergence from mpv's signature (documented): mpv returns void; ours
/// returns the uniform return code so a null ctx is distinguishable from
/// success.
///
/// mpv reference: `mpv_wait_async_requests`, `client.h:1776-1784` (+ impl
/// `player/client.c:392-397`).
#[no_mangle]
pub unsafe extern "C" fn engine_wait_async_requests(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.pump_logs();
        ctx.pump_async();
        0
    })
}
