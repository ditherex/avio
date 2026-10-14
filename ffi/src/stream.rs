use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Arc;

use engine_core::protocols::{ByteSource, ProtocolError, ProtocolHandler};
use engine_core::{EngineError, LogLevel, LogRegistry};

use crate::context::EngineCtx;
use crate::support::ffi_guard;

impl EngineCtx {
    /// Ingest one internal log message (S12a producer choke point).
    ///
    /// Shape guarantee (mpv `client.h:1456-1460` parity): single line +
    /// exactly one trailing newline — interior newlines fold to spaces,
    /// missing/excess trailing newlines normalize to exactly one, interior
    /// NULs (which would truncate the C string) fold to `?`. Filtered at push
    /// when disabled or below the subscribed level ([`LogRegistry::log`]);
    /// never blocks.
    pub(crate) fn push_log(&mut self, prefix: &str, level: LogLevel, text: &str) {
        let mut line = text
            .trim_end_matches('\n')
            .replace('\n', " ")
            .replace('\0', "?");
        line.push('\n');
        self.logs.log(prefix, level, &line);
    }

    /// Drain the log queue into `LOG_MESSAGE` events (S12a pump).
    ///
    /// Called at the top of `engine_wait_event` (and the S10
    /// `wait_async_requests` pump): every queued message becomes one
    /// `LogMessage` event in order, and a pending overflow becomes one
    /// synthesized `prefix = "overflow"` message (mpv `client.h:1440-1445`
    /// parity — informative text, suggested level `warn`). The overflow
    /// marker accounts the *log* queue only: it is never also reported as
    /// `QUEUE_OVERFLOW` (that event accounts the *event* queue). Delivery
    /// itself goes through the bus, so the S7 mask applies (a masked-off
    /// `LOG_MESSAGE` drops the pumped events silently, like every other
    /// event).
    pub(crate) fn pump_logs(&mut self) {
        let drained = self.logs.drain();
        for msg in drained.messages {
            self.event_bus
                .push(engine_core::EngineEvent::LogMessage(msg));
        }
        if drained.overflowed {
            self.event_bus.push(engine_core::EngineEvent::LogMessage(
                engine_core::LogMessage::new(
                    "overflow",
                    LogLevel::Warn,
                    "log message buffer overflowed, messages were dropped\n",
                ),
            ));
        }
    }

    /// Subscribe/unsubscribe the log tap (body of
    /// `engine_request_log_messages`; never re-enters the extern surface).
    ///
    /// * `"no"` disables and clears queue + overflow flag.
    /// * A *different* level clears and re-subscribes with the level's bound
    ///   (1000 entries, 10000 at `v` or noisier — `client.c:1894-1897`).
    /// * Re-requesting the *current* level keeps the queue (no-op).
    /// Returns 0, or `-100` for an unknown level string (mpv
    /// `MPV_ERROR_INVALID_PARAMETER`; notably `"terminal-default"` — the
    /// option layer it depends on does not exist here).
    pub(crate) fn request_logs(&mut self, level: &str) -> c_int {
        let Some(parsed) = LogLevel::from_str(level) else {
            let e = EngineError::Other(anyhow::anyhow!("unknown log level '{level}'"));
            self.set_error(&e);
            return e.c_code();
        };
        if parsed == LogLevel::None {
            self.logs.disable();
            return 0;
        }
        let want_cap = if parsed.numeric() >= LogLevel::Verbose.numeric() {
            10_000
        } else {
            1_000
        };
        if !self.logs.is_enabled() || self.logs.min_level() != parsed {
            // Level change clears the queue anyway — a fresh registry with
            // the level's bound is equivalent and keeps the bound honest.
            self.logs = LogRegistry::new(want_cap);
        }
        match self.logs.request(level) {
            Ok(()) => 0,
            Err(_) => {
                // Unreachable (validated above) — never panic on an FFI path.
                let e = EngineError::Other(anyhow::anyhow!("unknown log level '{level}'"));
                self.set_error(&e);
                e.c_code()
            }
        }
    }
}

// ── Custom stream protocols (libmpv parity S12b) ────────────────────────────
// `engine_stream_cb_add_ro` + the decode-side registry dispatch.
//
// Mirrors mpv `mpv_stream_cb_add_ro` (`../mpv/include/mpv/stream_cb.h:233`,
// verified 2026-10-10) with the `mpv_stream_cb_info` table (`:169-190`):
// `read_fn` + `close_fn` mandatory; `seek_fn` / `size_fn` / `cancel_fn`
// (since API 1.106) optional with defined absent-behaviour; `open_fn`
// receives the full URI *with* protocol prefix and fills the table during
// the call only (`:196-214`); duplicate protocol ⇒ INVALID_PARAMETER
// (`:225-231`); read-only only (`:216-218`).

/// Read callback for a custom-protocol stream instance (mpv
/// `mpv_stream_cb_read_fn`, `stream_cb.h:106`).
///
/// Semantics match `read(2)` in blocking mode: short reads allowed (fewer
/// bytes than requested — the demuxer retries for the rest); return 0 for
/// final EOF (the demuxer may retry or seek); negative for an error.
/// Runs on the decode thread. Must not call any `engine_*` function (flat
/// prohibition — with our single-ctx model mpv's cross-instance exception
/// cannot occur), must not unwind, must not block indefinitely.
pub type engine_stream_read_fn =
    Option<extern "C" fn(cookie: *mut c_void, buf: *mut c_char, nbytes: u64) -> i64>;
/// Seek callback (mpv `mpv_stream_cb_seek_fn`, `stream_cb.h:121-126`).
/// Absolute byte offset in, resulting offset out, negative on failure.
/// NULL ⇒ unseekable (the demuxer probes seek-to-0 right after open to
/// test seekability). Same thread/ABI rules as `read_fn`.
pub type engine_stream_seek_fn = Option<extern "C" fn(cookie: *mut c_void, offset: i64) -> i64>;
/// Size callback (mpv `mpv_stream_cb_size_fn`, `stream_cb.h:131-140`).
/// Total size in bytes, negative when unknown (a normal case, not an
/// error). NULL ⇒ unknown. Same thread/ABI rules as `read_fn`.
pub type engine_stream_size_fn = Option<extern "C" fn(cookie: *mut c_void) -> i64>;
/// Close callback (mpv `mpv_stream_cb_close_fn`, `stream_cb.h:146-148`).
/// Mandatory — *"the close callback will terminate the stream instance"*.
/// Runs when the demuxer drops the stream (never call it yourself); the
/// cookie is dead afterwards. Same thread/ABI rules as `read_fn`.
pub type engine_stream_close_fn = Option<extern "C" fn(cookie: *mut c_void)>;
/// Cancel callback (mpv `mpv_stream_cb_cancel_fn`, `stream_cb.h:153-155`,
/// since API 1.106). Invoked when shutdown is observed before a read;
/// may run on any thread; must not block. NULL ⇒ nothing to cancel
/// (in-memory sources need nothing). Same ABI rules as `read_fn`.
pub type engine_stream_cancel_fn = Option<extern "C" fn(cookie: *mut c_void)>;
/// Open callback for a read-only custom protocol (mpv
/// `mpv_stream_cb_open_ro_fn`, `stream_cb.h:208-215`).
///
/// Receives the full URI *with* protocol prefix and fills `info` (cookie +
/// callback table) during the call only. Return 0 on success, negative
/// (`MPV_ERROR_LOADING_FAILED` analog) to refuse the URL. Each stream
/// instance may carry different callbacks. Same ABI rules as `read_fn`.
pub type engine_stream_open_fn = Option<
    extern "C" fn(user_data: *mut c_void, uri: *const c_char, info: *mut EngineStreamInfo) -> c_int,
>;

/// Per-stream callback table (mpv `mpv_stream_cb_info`, `stream_cb.h:169-190`
/// analog). Filled by `open_fn` during the open call; `read_fn` + `close_fn`
/// are mandatory (missing either refuses the URL).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EngineStreamInfo {
    /// Opaque cookie passed to every other callback (mpv: *"doesn't even
    /// need to be a valid pointer"* — never interpreted by us). Valid until
    /// *we* call `close_fn` (`stream_cb.h:56-57`).
    pub cookie: *mut c_void,
    /// Mandatory read callback (see [`engine_stream_read_fn`]).
    pub read_fn: engine_stream_read_fn,
    /// Optional seek callback (NULL ⇒ unseekable).
    pub seek_fn: engine_stream_seek_fn,
    /// Optional size callback (NULL ⇒ unknown size).
    pub size_fn: engine_stream_size_fn,
    /// Mandatory close callback (see [`engine_stream_close_fn`]).
    pub close_fn: engine_stream_close_fn,
    /// Optional cancel callback (NULL ⇒ nothing to cancel).
    pub cancel_fn: engine_stream_cancel_fn,
}

/// Stable C ABI name for the stream callback table.
#[allow(non_camel_case_types)]
pub type engine_stream_info_t = EngineStreamInfo;

/// A registered custom protocol: the C `open_fn` + `user_data` behind a
/// core [`ProtocolHandler`] (open runs on the demux thread via
/// `Demuxer::open_custom`; register/lookup run on the calling thread).
///
/// Addresses only, never dereferenced here (the S7 wakeup-callback handoff
/// pattern): the C side owns the `user_data` lifetime (valid until context
/// destroy — registrations die with the context, mpv `stream_cb.h:224-226`
/// parity, so no removal API exists to race).
struct CProtocolOpener {
    user_data: usize,
    open_fn: extern "C" fn(*mut c_void, *const c_char, *mut EngineStreamInfo) -> c_int,
}

// SAFETY: address-only state; the open call itself runs on a single thread
// at a time per stream (demux-thread contract), and registration lives
// behind the session lock like every other ctx field.
unsafe impl Send for CProtocolOpener {}
unsafe impl Sync for CProtocolOpener {}

impl ProtocolHandler for CProtocolOpener {
    fn open(&self, url: &str) -> Result<Box<dyn ByteSource>, ProtocolError> {
        let uri = CString::new(url).map_err(|_| ProtocolError::OpenFailed)?;
        let mut info = EngineStreamInfo {
            cookie: std::ptr::null_mut(),
            read_fn: None,
            seek_fn: None,
            size_fn: None,
            close_fn: None,
            cancel_fn: None,
        };
        // `user_data` is opaque handoff, never dereferenced here. The
        // provider must fill `info` during the call and must not call back
        // into the ABI, unwind, or block indefinitely (documented on the
        // extern).
        let rc = (self.open_fn)(
            self.user_data as *mut c_void,
            uri.as_ptr(),
            &mut info as *mut EngineStreamInfo,
        );
        if rc != 0 {
            return Err(ProtocolError::OpenFailed);
        }
        let (Some(read_fn), Some(close_fn)) = (info.read_fn, info.close_fn) else {
            // Mandatory callbacks missing (stream_cb.h:169-190) — refuse.
            return Err(ProtocolError::OpenFailed);
        };
        Ok(Box::new(CByteSource {
            cookie: info.cookie as usize,
            read_fn,
            seek_fn: info.seek_fn,
            size_fn: info.size_fn,
            close_fn,
            cancel_fn: info.cancel_fn,
        }))
    }
}

/// One open custom-protocol stream: the C callback table behind a core
/// [`ByteSource`] (the `read`/`seek`/`size` side of `mpv_stream_cb_info`).
///
/// Dropping this **is** close (calls `close_fn` exactly once — the mandatory
/// `close_fn` analog); the cookie is dead afterwards (`stream_cb.h:56-57`).
struct CByteSource {
    cookie: usize,
    read_fn: extern "C" fn(*mut c_void, *mut c_char, u64) -> i64,
    seek_fn: engine_stream_seek_fn,
    size_fn: engine_stream_size_fn,
    close_fn: extern "C" fn(*mut c_void),
    cancel_fn: engine_stream_cancel_fn,
}

// SAFETY: address + function-pointer state only; all use happens on the
// demux thread (decode-thread callback contract).
unsafe impl Send for CByteSource {}

impl ByteSource for CByteSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        // SAFETY: the provider contract guarantees a readable `nbytes`
        // buffer; `cookie` is opaque handoff. Short reads allowed, 0 = EOF,
        // negative = error (`stream_cb.h:96-111`).
        let n = unsafe {
            (self.read_fn)(
                self.cookie as *mut c_void,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as u64,
            )
        };
        if n < 0 {
            return Err(ProtocolError::ReadFailed);
        }
        // Clamp a lying provider (more than requested) to the buffer.
        Ok((n as usize).min(buf.len()))
    }

    fn seek(&mut self, offset: u64) -> Result<(), ProtocolError> {
        let Some(seek_fn) = self.seek_fn else {
            return Err(ProtocolError::SeekFailed);
        };
        // SAFETY: same handoff as `read`.
        let got = unsafe { seek_fn(self.cookie as *mut c_void, offset as i64) };
        if got < 0 {
            return Err(ProtocolError::SeekFailed);
        }
        Ok(())
    }

    fn size(&self) -> Option<u64> {
        let size_fn = self.size_fn?;
        // SAFETY: same handoff as `read`.
        let n = unsafe { size_fn(self.cookie as *mut c_void) };
        if n < 0 {
            None
        } else {
            Some(n as u64)
        }
    }

    fn cancel(&self) {
        // Non-blocking by contract; may run on any thread.
        if let Some(cancel_fn) = self.cancel_fn {
            // SAFETY: same handoff as `read`.
            unsafe {
                cancel_fn(self.cookie as *mut c_void);
            }
        }
    }
}

impl Drop for CByteSource {
    fn drop(&mut self) {
        // SAFETY: `close_fn` is mandatory (checked at open); called exactly
        // once here — the stream terminates with this call (`:146-148`).
        unsafe {
            (self.close_fn)(self.cookie as *mut c_void);
        }
    }
}

// ── Log subscription (libmpv parity S12a) ──────────────────────────────────
// `engine_request_log_messages` + the `LOG_MESSAGE` event.
//
// mpv precedent (`../mpv`, verified 2026-10-10): wire strings `no fatal
// error warn info v debug trace` (default `no` = off, `client.h:1680-1683`),
// unknown ⇒ INVALID_PARAMETER (`client.c:1871-1889`); backing tables
// `mp_log_levels` / `mp_mpv_log_levels` (`msg.c:1198-1221`); `status`/`stats`
// map to numeric 0, never emitted; buffer 1000 entries, 10000 at `V` or
// noisier (`client.c:1894-1897`); delivery through the bounded per-client
// queue with the `choked` overflow protocol; overflow re-tags the prefix as
// `"overflow"` (`client.h:1442-1445`); payload = single line + trailing
// newline, `prefix`/`level`/`text` + numeric level (`:1447-1456`,
// `client.c:1911-1934`).
//
// Gate (`04-decisions.md` 2026-10-10, log): same wire strings minus
// `terminal-default` (no terminal/options layer — requesting it ⇒
// invalid-parameter); `tracing` mapping documented on the extern; default
// `no` (today's `WARNING`/`ERROR` + `last_error` coverage unchanged —
// enabling the tap never re-routes internal logging); 1000/10000 bound;
// overflow through the existing bus flag + single `QUEUE_OVERFLOW`-style
// marker is NOT reused — instead the log queue's own marker synthesizes one
// `prefix = "overflow"` message (core handoff rule: never double-report via
// the generic event); filter at push; payload owned under the `engine_free`
// contract; `try_send`-only bridge (no producer blocks); URLs redact to
// scheme+host.

/// Enable or disable receiving log messages (mpv `mpv_request_log_messages`,
/// `client.h:1687` analog).
///
/// `min_level` is one of `"no" fatal error warn info v debug trace`
/// (case-sensitive, like mpv). `"no"` (the default) disables and clears the
/// queue + overflow flag; a *different* level clears and re-subscribes with
/// that level's bound (1000 entries, 10000 at `"v"` or noisier);
/// re-requesting the current level keeps the queue. Subscribed messages
/// surface as `ENGINE_EVENT_LOG_MESSAGE` on the next `engine_wait_event`
/// (level-filtered at push — verbose messages arriving while unsubscribed or
/// below the level leave no trace, not even an overflow flag).
///
/// `tracing` mapping (documented, mpv `msg.c` parity): `fatal`/`error` map
/// from `ERROR`-and-above internals, `warn` from warnings, `info` from
/// informational records, `v`/`debug` from debug records, `trace` from trace
/// records. Enabling the tap never re-routes internal logging — today the
/// producers are the demux-open failure (`"demux"`, error) and the hook
/// auto-continue (`"hook"`, warn); a global `tracing` subscriber is
/// deliberately NOT installed (core handoff: no global state, session-layer
/// work if ever needed).
///
/// Performance note (binding): the bridge never blocks a producer — a full
/// queue drops + flags overflow (surfaced once as `prefix = "overflow"` after
/// the drain). Verbose levels can choke the queue; enable `debug`/`trace`
/// only while draining (`client.h:287-294`, `:1697` caveat).
///
/// Security note (binding): log text never carries full URLs — producers
/// redact to scheme+host (see [`redact_url`]); custom schemes receive no
/// sandboxing (a malicious provider runs with host privileges — the embedder
/// vets providers).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx / null
/// level / non-UTF-8 level / unknown level string (mpv
/// `MPV_ERROR_INVALID_PARAMETER` — including `"terminal-default"`,
/// `"status"`, `"stats"`, and `""`).
///
/// mpv reference: `mpv_request_log_messages`, `client.h:1674-1692` (+ impl
/// `player/client.c:1871-1936`, levels `common/msg.c:1198-1221`).
#[no_mangle]
pub unsafe extern "C" fn engine_request_log_messages(
    ctx: *mut EngineCtx,
    min_level: *const c_char,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if min_level.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("request_log_messages: null level"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let level = match unsafe { CStr::from_ptr(min_level) }.to_str() {
            Ok(l) => l,
            Err(_) => {
                let e = EngineError::InvalidState("log level is not valid UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        ctx.request_logs(level)
    })
}

/// Register a custom read-only stream protocol (mpv `mpv_stream_cb_add_ro`,
/// `stream_cb.h:233` analog).
///
/// After this call, loads of `protocol://…` URLs open through `open_fn`
/// (which receives the full URI *with* prefix and fills the per-stream
/// callback table during the call) instead of the file path, and decode
/// through the normal demux path (custom `AVIOContext`) — EOF/seek semantics
/// stay mpv-faithful. The seek-to-0 probe runs right after open (mpv
/// `stream_cb.h:114-128`): unseekable is a normal outcome, never open
/// failure.
///
/// Rules (mpv parity): `protocol` is a URI scheme (lowercase
/// `a–z` first, then `a–z 0–9 + - .` — uppercase is rejected, not folded,
/// because mpv matches with `strcmp`); duplicates keep the previous handler
/// and fail; any scheme FFmpeg already serves (`file`, `http(s)`, … —
/// asked of lavf itself, not a hardcoded list) is rejected; `open_fn` is
/// mandatory. There is no removal API (registrations die with the context —
/// `stream_cb.h:224-226`); there are no writable protocols (`ro` only —
/// `:216-218`).
///
/// Thread-safety contract (binding): callbacks run on the decode thread;
/// they must not call any `engine_*` function (flat — no cross-instance
/// exception under our single-ctx model), must not unwind, and must not
/// block indefinitely. `cancel_fn` (when set) is non-blocking and may run on
/// any thread. The cookie lives until *we* call `close_fn` — never close it
/// yourself (`:56-57`).
///
/// Security notes (binding): no network code lives in-tree — transports are
/// FFmpeg lavf or the consumer's callbacks; custom schemes receive no
/// sandboxing (a malicious `open_fn` runs with host privileges — vet
/// providers); loads and errors redact URLs to scheme+host (never userinfo,
/// query, or fragment).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx /
/// null protocol / null `open_fn` / ill-formed scheme / duplicate protocol /
/// built-in collision (the reason is in `engine_last_error`); `-5` on
/// non-UTF-8 protocol.
///
/// mpv reference: `mpv_stream_cb_add_ro`, `stream_cb.h:216-233` (+ registry
/// `player/client.c:2201-2260`, built-in check `stream/stream.c:953-965`).
#[no_mangle]
pub unsafe extern "C" fn engine_stream_cb_add_ro(
    ctx: *mut EngineCtx,
    protocol: *const c_char,
    user_data: *mut c_void,
    open_fn: engine_stream_open_fn,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if protocol.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("stream_cb_add_ro: null protocol"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let Some(open_fn) = open_fn else {
            let e = EngineError::Other(anyhow::anyhow!("stream_cb_add_ro: null open_fn"));
            ctx.set_error(&e);
            return e.c_code();
        };
        let scheme = match unsafe { CStr::from_ptr(protocol) }.to_str() {
            Ok(s) => s,
            Err(_) => {
                let e = EngineError::InvalidState("protocol is not valid UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        if engine_core::protocols::validate_scheme(scheme).is_err() {
            let e = EngineError::Other(anyhow::anyhow!("invalid protocol scheme '{scheme}'"));
            ctx.set_error(&e);
            return e.c_code();
        }
        if engine_decode::demux::is_builtin_scheme(scheme) {
            let e = EngineError::Other(anyhow::anyhow!(
                "protocol '{scheme}' collides with built-in handling"
            ));
            ctx.set_error(&e);
            return e.c_code();
        }
        // `open_fn` is non-null by the check above; stored by value, called
        // on the demux thread under the provider's own table contract.
        let opener = CProtocolOpener {
            user_data: user_data as usize,
            open_fn,
        };
        match ctx.protocols.register(scheme, Arc::new(opener)) {
            Ok(()) => 0,
            Err(ProtocolError::AlreadyRegistered) => {
                let e =
                    EngineError::Other(anyhow::anyhow!("protocol '{scheme}' already registered"));
                ctx.set_error(&e);
                e.c_code()
            }
            Err(e) => {
                // Unreachable (scheme validated above) — never panic on FFI.
                let err = EngineError::Other(anyhow::anyhow!("protocol '{scheme}' rejected: {e}"));
                ctx.set_error(&err);
                err.c_code()
            }
        }
    })
}
