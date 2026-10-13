//! Event bus: the single channel through which the engine notifies consumers.
//!
//! The design mirrors `mpv_wait_event` but uses a typed Rust enum internally.
//! The C ABI (`ffi/`) converts [`EngineEvent`] into the stable C struct before
//! crossing the boundary.
//!
//! S7 wakeup + enable-mask model (mpv `client.h:1671-1902`, verified
//! 2026-10-10):
//!
//! * The enable mask (`request_event`) filters at **push** time (mpv
//!   `send_event`, `client.c:730-750`): a disabled event is dropped silently —
//!   no queue entry, no callback, no pipe byte. Events queued while enabled
//!   stay deliverable after a later disable (they are already in the queue).
//! * A wake (`wakeup`) is **not** an event: it posts a coalesced token on a
//!   side channel that unblocks a single `wait` with `None` (never a fake
//!   event). A pending wake never suppresses a queued event — after any
//!   wakeup the event queue is re-checked first (mpv `wait_event`
//!   `queued_wakeup` handling, `client.c:913-954`).
//! * The wakeup callback fires on every queued push and every wake, from a
//!   non-reentrant notifier (mpv `:1773` restrictions apply verbatim — see the
//!   FFI docs; no ABI calls from the callback).
//! * The wakeup pipe is a Unix `pipe` (non-blocking + cloexec), created lazily
//!   like mpv (`osdep/io.c:141`, `client.c:1934-1942`); one byte per notify,
//!   errors ignored so a full pipe coalesces instead of blocking.

use crossbeam_channel::{bounded, Receiver, Select, Sender, TryRecvError};
use parking_lot::Mutex;
#[cfg(unix)]
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::log::LogMessage;
use crate::node::event_node_id;

/// Every observable engine event.
///
/// `#[non_exhaustive]` lets us add variants without breaking downstream crates
/// compiled against an older version of this library.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum EngineEvent {
    /// A file has been opened and the initial stream information is available.
    FileLoaded {
        /// Duration of the media, if known.
        duration: Option<Duration>,
        /// Number of video streams.
        video_streams: u32,
        /// Number of audio streams.
        audio_streams: u32,
    },

    /// Playback has reached the end of the file.
    EndOfFile,

    /// A seek completed and the first post-seek frame is ready.
    SeekComplete {
        /// The actual position the engine seeked to.
        position: Duration,
    },

    /// The engine encountered a recoverable error.
    Warning(String),

    /// The engine encountered a fatal error and has stopped.
    Error(String),

    /// The event queue overflowed and one or more events were dropped.
    ///
    /// Mirrors mpv's `MPV_EVENT_QUEUE_OVERFLOW`: the queue is bounded, and when
    /// it fills up events are dropped and a single overflow marker is emitted
    /// once the queue has drained so consumers know they missed something
    /// (`send_event` → `choked`, `mpv_wait_event` recovery, `client.c`).
    EventQueueOverflow,

    /// An observed property changed value (mpv `MPV_EVENT_PROPERTY_CHANGE`).
    ///
    /// Delivered for every observer registered via
    /// [`crate::property::PropertyRegistry::observe`] whenever its value
    /// changes, including an initial event on registration.
    PropertyChanged {
        /// Observer id the consumer passed to observe (mpv `reply_userdata`).
        id: u64,
        /// Which property changed (see [`crate::property::PropertyKind`]).
        kind: crate::property::PropertyKind,
        /// The new value. Interpretation depends on `kind`: seconds for
        /// position/duration, an `ENGINE_STATE_*` code for state.
        value: f64,
    },

    /// The engine was gracefully shut down.
    Shutdown,

    /// A new file started loading (mpv `MPV_EVENT_START_FILE`).
    ///
    /// Pushed in `load_path` before the demux open. Carries no payload — mpv's
    /// `mpv_event_start_file::playlist_entry_id` has no analog (the queue
    /// position is readable via `playlist-pos`). A load that fails to open
    /// still sent this event (error via the return code); there is no
    /// `END_FILE`-reason envelope (Q5 decision: EOF means EOF).
    StartFile,

    /// Playback (re)started after a discontinuity (mpv
    /// `MPV_EVENT_PLAYBACK_RESTART`).
    ///
    /// Pushed on the first post-seek frame (before `SeekComplete`) and on
    /// every successful `play` transition (first play, resume, replay) — the
    /// same points where mpv reinitializes playback. Lets clients detect seek
    /// completion without polling.
    PlaybackRestart,

    /// The video pipeline (re)configured (mpv `MPV_EVENT_VIDEO_RECONFIG`).
    ///
    /// Pushed on every successful file load that carries video, with the new
    /// frame dimensions (mpv sends it "sporadically" and tells consumers to
    /// check whether params really changed — ours fires on each configure,
    /// which is the same superset). The codec is readable via the
    /// `video-codec` property.
    VideoReconfig {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },

    /// The audio pipeline (re)configured (mpv `MPV_EVENT_AUDIO_RECONFIG`).
    ///
    /// Defined + mapped, never pushed while the audio backend is `Null`
    /// (ships with the backend — the push site is a documented no-op until
    /// then). Bare like its mpv sibling (mpv puts no `data` behind it).
    AudioReconfig,

    /// A seek was issued and the engine entered `Seeking` (mpv `MPV_EVENT_SEEK`
    /// start edge).
    ///
    /// Pushed synchronously by the seek entry point; completion keeps
    /// `SeekComplete` (+ position) and `PlaybackRestart`. Bare, no payload.
    SeekStart,

    /// A registered hook point paused the load path and waits for
    /// `engine_hook_continue` (mpv `MPV_EVENT_HOOK`, S9).
    ///
    /// Pushed in `load_path` at the `on_load` / `on_preloaded` / `on_loaded`
    /// points, once per matching registration (lower priority first, ties in
    /// registration order). `id` is the continuation id for
    /// `engine_hook_continue` (exactly-once); `userdata` echoes the
    /// `reply_userdata` passed to `engine_hook_add`. Un-continued hooks
    /// auto-continue after 5 s with a `Warning` (mpv blocks indefinitely;
    /// we do not — a dead embedder must not wedge a load forever).
    Hook {
        /// Hook point name (`"on_load"`, `"on_preloaded"`, `"on_loaded"`).
        name: String,
        /// Continuation id (pass to `engine_hook_continue`, exactly once).
        id: u64,
        /// Echo of the `engine_hook_add` `reply_userdata`.
        userdata: u64,
    },

    /// A subscribed log message (mpv `MPV_EVENT_LOG_MESSAGE`, S12a).
    ///
    /// Queued only while a subscription is active (see
    /// [`crate::log::LogRegistry`]: default off, level-filtered at push).
    /// Overflow of the log queue surfaces as a single synthesized message
    /// with prefix `"overflow"` (mpv `client.h:1440-1445` parity) — never as
    /// a second `EventQueueOverflow` (that event accounts the *event* queue).
    LogMessage(LogMessage),

    /// An async command completed (mpv `MPV_EVENT_COMMAND_REPLY`, S10).
    ///
    /// Posted by the async pump after executing an `engine_command_async` /
    /// `engine_command_node_async` request. `userdata` echoes the issue-time
    /// `reply_userdata`; `error` is the operation status (0 on success —
    /// ours, like mpv's `mpv_event::error`, `client.h:1589-1594`). Commands
    /// return status only, so there is no result payload (the S6 empty-map
    /// precedent: no result-bearing command exists yet).
    CommandReply {
        /// Echo of the issue-time `reply_userdata`.
        userdata: u64,
        /// Operation status (0 on success, negative error code otherwise).
        error: i32,
    },

    /// An async property write completed (mpv `MPV_EVENT_SET_PROPERTY_REPLY`,
    /// S10).
    ///
    /// Posted by the async pump after executing an
    /// `engine_set_property_async` request. Like mpv (`client.h:1595-1617`
    /// data table — `SET_PROPERTY_REPLY` is absent, so it carries no
    /// property payload), this is status-only: `userdata` echoes the
    /// `reply_userdata`, `error` is the status.
    SetPropertyReply {
        /// Echo of the issue-time `reply_userdata`.
        userdata: u64,
        /// Operation status (0 on success, negative error code otherwise).
        error: i32,
    },

    /// An async property read completed (mpv `MPV_EVENT_GET_PROPERTY_REPLY`,
    /// S10).
    ///
    /// Posted by the async pump after executing an
    /// `engine_get_property_async` request. Carries the mpv
    /// `mpv_event_property` shape (`client.h:1595-1617`): the property
    /// identity plus the value in its natural format. `error` is the read
    /// status; when it is non-zero `value` is a format-based placeholder
    /// (see [`crate::async_req::unavailable_placeholder`]).
    GetPropertyReply {
        /// Echo of the issue-time `reply_userdata`.
        userdata: u64,
        /// Which property was read.
        kind: crate::property::PropertyKind,
        /// The value in its natural format (`Double`/`Flag`/`String`).
        value: crate::property::PropertyValue,
        /// Read status (0 on success, negative error code otherwise).
        error: i32,
    },
}

/// Static introspection name for an `ENGINE_EVENT_*` code (mpv
/// `mpv_event_name`, `client.h:1392` analog).
///
/// Codes are the `ENGINE_EVENT_*` discriminants declared alongside the C
/// event struct in `engine-ffi` (`ffi/src/lib.rs`: 0 `NONE`, 1
/// `END_OF_FILE`, 2 `SHUTDOWN`, 3 `FILE_LOADED`, 4 `SEEK_DONE`, 5 `WARNING`,
/// 6 `ERROR`, 7 `QUEUE_OVERFLOW`, 8 `PROPERTY_CHANGED`, 9 `START_FILE`, 10
/// `PLAYBACK_RESTART`, 11 `VIDEO_RECONFIG`, 12 `AUDIO_RECONFIG`, 13
/// `SEEK_START`). Names are kebab-case
/// of our constant suffixes (note `seek-done`: mpv's deprecated-adjacent
/// `SEEK` is `"seek"`, but our event reports completion only). S9 adds code
/// 14 `HOOK` (`"hook"`), S12a adds 15 `LOG_MESSAGE` (`"log-message"`), S10
/// adds 16 `COMMAND_REPLY` (`"command-reply"`), 17 `SET_PROPERTY_REPLY`
/// (`"set-property-reply"`), 18 `GET_PROPERTY_REPLY` (`"get-property-reply"`).
/// Returns `None`
/// for unknown codes; the FFI layer maps that to NULL (mpv `:1392` parity:
/// unknown ⇒ NULL, never a placeholder).
pub fn event_name(event_type: u32) -> Option<&'static str> {
    match event_type {
        0 => Some("none"),
        1 => Some("end-of-file"),
        2 => Some("shutdown"),
        3 => Some("file-loaded"),
        4 => Some("seek-done"),
        5 => Some("warning"),
        6 => Some("error"),
        7 => Some("queue-overflow"),
        8 => Some("property-change"),
        9 => Some("start-file"),
        10 => Some("playback-restart"),
        11 => Some("video-reconfig"),
        12 => Some("audio-reconfig"),
        13 => Some("seek-start"),
        14 => Some("hook"),
        15 => Some("log-message"),
        16 => Some("command-reply"),
        17 => Some("set-property-reply"),
        18 => Some("get-property-reply"),
        _ => None,
    }
}

/// Failure modes for [`EventBus::set_enabled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskError {
    /// No event has this code (checked against [`event_name`]).
    UnknownEvent,
}

impl std::fmt::Display for MaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownEvent => write!(f, "unknown event code"),
        }
    }
}

impl std::error::Error for MaskError {}

/// Lazily-created wakeup pipe fds (Unix only; both `None` until the first
/// `wake_pipe` call, `None` forever on non-Unix).
#[derive(Default)]
struct PipeState {
    #[cfg(unix)]
    read: Option<RawFd>,
    #[cfg(unix)]
    write: Option<RawFd>,
}

/// Thread-safe event bus backed by a bounded MPSC channel.
pub struct EventBus {
    tx: Sender<EngineEvent>,
    rx: Receiver<EngineEvent>,
    /// Set when a push was dropped because the queue was full. Cleared when the
    /// consumer surfaces the overflow (mpv's `choked` flag, `client.c`).
    overflowed: AtomicBool,
    /// Per-event enable mask, bit `1 << code` (mpv `event_mask`). Default
    /// all-ON for every code [`event_name`] knows (S8's new events are born
    /// gated the same way).
    mask: AtomicU64,
    /// Wake side channel (mpv `queued_wakeup`): bounded(1), coalesced.
    wake_tx: Sender<()>,
    wake_rx: Receiver<()>,
    /// Wakeup callback, fired on every queued push and every wake. Typeless
    /// (`Arc<dyn Fn>`) so this crate stays C-free; the FFI layer installs a
    /// closure around the C function pointer.
    callback: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Queue capacity passed to [`EventBus::new`] (the reservation check
    /// needs it; crossbeam reports `Option<usize>`, we keep the exact value).
    capacity: usize,
    /// Reserved async-reply slots (S10, mpv `reserved_events`,
    /// `client.c:703-712` parity). [`EventBus::reserve_reply`] increments
    /// when `len + reserved < capacity` (failing closed when choked — full
    /// *or* the overflow flag set, like mpv's `!choked` condition);
    /// [`EventBus::push_reply`] / [`EventBus::cancel_reserve`] consume exactly
    /// one. Touched only on the calling thread (issue/pump/abort), never on
    /// the render thread (which only `push`es), so `Relaxed` ordering
    /// suffices.
    reserved: AtomicUsize,
    /// Wakeup pipe endpoints (Unix; see [`PipeState`]).
    pipe: Mutex<PipeState>,
}

impl EventBus {
    /// Create a new event bus with the given queue depth.
    pub fn new(capacity: usize) -> Self {
        let (tx, rx) = bounded(capacity);
        let (wake_tx, wake_rx) = bounded(1);
        let mut mask = 0u64;
        for code in 0..64 {
            if event_name(code).is_some() {
                mask |= 1u64 << code;
            }
        }
        Self {
            tx,
            rx,
            overflowed: AtomicBool::new(false),
            mask: AtomicU64::new(mask),
            wake_tx,
            wake_rx,
            callback: Mutex::new(None),
            pipe: Mutex::new(PipeState::default()),
            capacity,
            reserved: AtomicUsize::new(0),
        }
    }

    /// Clone the sender handle so multiple producer threads can push events.
    pub fn sender(&self) -> Sender<EngineEvent> {
        self.tx.clone()
    }

    /// Block until an event arrives, a wake is posted, or `timeout` elapses.
    ///
    /// Returns `None` on timeout **and** on wake (a wake is not an event —
    /// mpv surfaces `MPV_EVENT_NONE` for both). A pending wake never
    /// suppresses a queued event: after any wakeup the queue is re-checked
    /// first, and a consumed wake is discarded when an event is returned
    /// (mpv clears `queued_wakeup` even when returning an event,
    /// `client.c:954`). If the queue overflowed since the last call, an
    /// [`EngineEvent::EventQueueOverflow`] is returned as soon as the queue
    /// drains (mpv surfaces `MPV_EVENT_QUEUE_OVERFLOW` the same way).
    pub fn wait(&self, timeout: Duration) -> Option<EngineEvent> {
        // Fast path: an event (or a latent overflow marker) is already here.
        if let Some(ev) = self.try_recv() {
            self.drain_wake();
            return Some(ev);
        }
        // A wake with nothing behind it ends the wait immediately.
        if self.take_wake() {
            return None;
        }
        // Block on either channel with the timeout.
        let mut sel = Select::new();
        let ev_idx = sel.recv(&self.rx);
        let wake_idx = sel.recv(&self.wake_rx);
        let deadline = Instant::now() + timeout;
        let wait_for = deadline.saturating_duration_since(Instant::now());
        match sel.select_timeout(wait_for) {
            Ok(oper) => {
                let is_ev = oper.index() == ev_idx;
                if is_ev {
                    match oper.recv(&self.rx) {
                        Ok(ev) => {
                            // A delivered event consumes any co-pending wake.
                            self.drain_wake();
                            return Some(ev);
                        }
                        // Selected but gone (disconnect race) — fall through.
                        Err(_) => {}
                    }
                } else {
                    let _ = oper.recv(&self.wake_rx);
                    self.drain_wake();
                }
                // Re-check the queue first: a wake must never suppress a
                // queued event that raced the wakeup.
                if let Some(ev) = self.try_recv() {
                    return Some(ev);
                }
                if !is_ev {
                    // Wake with nothing behind it.
                    return None;
                }
                self.take_overflow()
            }
            Err(_) => {
                // Timeout — but a racing event still wins over the expiry.
                if let Some(ev) = self.try_recv() {
                    self.drain_wake();
                    return Some(ev);
                }
                self.take_overflow()
            }
        }
    }

    /// Non-blocking poll; returns `None` immediately if the queue is empty.
    ///
    /// Also surfaces a pending overflow marker once the queue drains.
    pub fn try_recv(&self) -> Option<EngineEvent> {
        match self.rx.try_recv() {
            Ok(ev) => Some(ev),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => self.take_overflow(),
        }
    }

    /// Push an event onto the bus. Drops the event if the queue is full and
    /// remembers that an overflow happened (mpv `send_event` → `choked`,
    /// `client.c:720-735`); critical events are therefore never silently lost.
    ///
    /// Events whose code is masked OFF via [`EventBus::set_enabled`] are
    /// dropped silently — no queue entry, no callback, no pipe byte (mpv
    /// `send_event` mask check, `client.c:737-739`).
    pub fn push(&self, event: EngineEvent) {
        let code = event_node_id(&event) as u32;
        if !self.is_enabled(code) {
            return;
        }
        if self.tx.try_send(event).is_err() {
            self.overflowed.store(true, Ordering::Relaxed);
        }
        self.notify();
    }

    /// Reserve one async-reply slot (S10, mpv `reserve_reply`,
    /// `client.c:703-712` parity).
    ///
    /// Succeeds (recording one reservation) when the queue has room for at
    /// least one more event *after* existing reservations (`len +
    /// reserved < capacity`) and the bus is not choked (no pending
    /// overflow — mpv's `!choked` condition). Fails closed otherwise: the
    /// caller must report the queue-full error and enqueue nothing, so a
    /// reservation is always consumed exactly once (by [`EventBus::push_reply`]
    /// or [`EventBus::cancel_reserve`]). Silent — no callback, no pipe byte
    /// (mpv's reserve is silent; notification fires on the reply push).
    pub fn reserve_reply(&self) -> bool {
        if self.overflowed.load(Ordering::Relaxed) {
            return false;
        }
        let mut current = self.reserved.load(Ordering::Relaxed);
        loop {
            if self.tx.len() + current >= self.capacity {
                return false;
            }
            match self.reserved.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// Post a previously-reserved async reply (S10, mpv `send_reply`,
    /// `client.c:754-767` parity, minus the mask bypass — see below).
    ///
    /// Consumes exactly one reservation, then delivers through [`EventBus::push`]
    /// (S7-mask-gated like every other event — a deliberate divergence: mpv's
    /// `send_reply` bypasses the event mask via `append_event`, but the async
    /// gate routes replies through the bus under the mask, born gated and
    /// default ON. A masked-off reply consumes its reservation and vanishes
    /// silently — no queue entry, no callback, no pipe byte — exactly like
    /// any other masked-off push).
    ///
    /// A zero reservation count (caller bug — every `push_reply` needs a
    /// `reserve_reply` first) is a debug assertion, never a wrap: release
    /// builds saturate at zero.
    pub fn push_reply(&self, event: EngineEvent) {
        self.release_one();
        self.push(event);
    }

    /// Drop a reservation without posting a reply (S10 abort/pump-drop path:
    /// a cancelled request never executes, so no reply is owed — but the
    /// slot it reserved must be handed back).
    pub fn cancel_reserve(&self) {
        self.release_one();
    }

    /// Release one reservation, saturating at zero (see [`EventBus::push_reply`]).
    fn release_one(&self) {
        let previous = self.reserved.load(Ordering::Relaxed);
        debug_assert!(
            previous > 0,
            "EventBus reservation released without reserve"
        );
        if previous > 0 {
            self.reserved.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Post a wake: unblock one `wait` with `None` (never an event). Tokens
    /// coalesce (bounded-1, like mpv's `need_wakeup` flag) and a token posted
    /// with no waiter pends until the next `wait` (no lost wakeups, mpv
    /// `mpv_wakeup` `:1735` parity).
    pub fn wake(&self) {
        let _ = self.wake_tx.try_send(());
        self.notify();
    }

    /// Whether `code` is currently enabled for delivery (see
    /// [`EventBus::set_enabled`]). Unknown codes (≥ 64 or unnamed) read as
    /// disabled.
    pub fn is_enabled(&self, code: u32) -> bool {
        if code >= 64 {
            return false;
        }
        self.mask.load(Ordering::Relaxed) & (1u64 << code) != 0
    }

    /// Enable (`true`) or disable (`false`) delivery of `code` (mpv
    /// `mpv_request_event`, `client.h:1671` analog). The mask filters at push
    /// time; already-queued events stay deliverable. `SHUTDOWN`-style
    /// always-on policy lives one layer up (the FFI maps it to its error
    /// code); this layer only rejects codes [`event_name`] does not know.
    pub fn set_enabled(&self, code: u32, enable: bool) -> Result<(), MaskError> {
        if event_name(code).is_none() {
            return Err(MaskError::UnknownEvent);
        }
        // `code < 64` holds: every named code is < 64 (today 0–18 — S8
        // added 9–13, S9 added 14, S12a added 15, S10 adds 16–18 — still
        // far below the shift limit).
        let bit = 1u64 << code;
        if enable {
            self.mask.fetch_or(bit, Ordering::Relaxed);
        } else {
            self.mask.fetch_and(!bit, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Install (`Some`) or clear (`None`) the wakeup callback. A newly
    /// installed callback is invoked once immediately (mpv
    /// `mpv_set_wakeup_callback` parity, `client.c:375-379`). Afterwards it
    /// fires on every queued push and every wake, from a non-reentrant
    /// notifier — the callback must not call back into the bus (mpv `:1773`
    /// restrictions, repeated in the FFI docs).
    pub fn set_callback(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.callback.lock() = cb.clone();
        if let Some(f) = cb {
            f();
        }
    }

    /// Read end of the wakeup pipe (mpv `mpv_get_wakeup_pipe`, `client.h:1902`
    /// analog), created lazily on first call like mpv (`client.c:1934-1942`).
    /// Unix `pipe` + non-blocking + cloexec (`osdep/io.c:141` parity — the §4
    /// Q6 resolution: pipe, not `eventfd`, for portability and mpv parity;
    /// Windows named-pipe equivalent is a documented follow-up, the extern
    /// signature is fixed). Returns `-1` on non-Unix, on null/invalid state,
    /// or when creation fails (mpv returns `-1` on error too).
    ///
    /// After creation a byte is already pending (mpv writes one post-create),
    /// and every later queued push/wake appends one byte (errors ignored, so
    /// a full pipe coalesces instead of blocking). Consumers drain with
    /// `read` + `wait(Duration::ZERO)` until `None`, per the mpv example.
    pub fn wake_pipe(&self) -> i32 {
        #[cfg(unix)]
        {
            let mut pipe = self.pipe.lock();
            if pipe.read.is_none() {
                let mut fds = [-1; 2];
                // SAFETY: `pipe` writes two fds on success; both are set
                // non-blocking + cloexec below before any other use.
                let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
                if rc != 0 {
                    return -1;
                }
                for fd in fds {
                    // SAFETY: `fd` is an owned pipe end from the call above.
                    unsafe {
                        let flags = libc::fcntl(fd, libc::F_GETFL);
                        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
                        libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
                    }
                }
                pipe.read = Some(fds[0]);
                pipe.write = Some(fds[1]);
                // Post-create byte so a poller that just appeared observes
                // readiness for anything already queued (mpv parity).
                let _ = unsafe { libc::write(fds[1], [0u8].as_ptr() as *const _, 1) };
            }
            pipe.read.unwrap_or(-1)
        }
        #[cfg(not(unix))]
        {
            -1
        }
    }

    /// Consume one pending wake token, if any.
    fn take_wake(&self) -> bool {
        self.wake_rx.try_recv().is_ok()
    }

    /// Discard all pending wake tokens (a delivered event consumes the wake
    /// that raced it, mpv `queued_wakeup = false`).
    fn drain_wake(&self) {
        while self.wake_rx.try_recv().is_ok() {}
    }

    /// Fire the wakeup callback (outside the slot lock — reentrancy-safe) and
    /// append one pipe byte (ignored when there is no pipe yet or it is full).
    fn notify(&self) {
        let cb = self.callback.lock().clone();
        if let Some(f) = cb {
            f();
        }
        self.write_pipe_byte();
    }

    /// Append one byte to the wakeup pipe, if created. Errors (full pipe,
    /// closed reader) are ignored — coalescing, like mpv (`client.c:352`
    /// non-blocking write cast to void).
    fn write_pipe_byte(&self) {
        #[cfg(unix)]
        {
            let pipe = self.pipe.lock();
            if let Some(fd) = pipe.write {
                // SAFETY: `fd` is an owned non-blocking pipe end; the write
                // is 1 byte and its result is intentionally ignored.
                let _ = unsafe { libc::write(fd, [0u8].as_ptr() as *const _, 1) };
            }
        }
    }

    /// If an overflow was recorded while the queue was full, emit it once and
    /// clear the flag (mpv: "Recover from overflow", `client.c:913-925`).
    fn take_overflow(&self) -> Option<EngineEvent> {
        if self.overflowed.swap(false, Ordering::Relaxed) {
            Some(EngineEvent::EventQueueOverflow)
        } else {
            None
        }
    }
}

impl Drop for EventBus {
    /// Close the wakeup pipe endpoints, if created (mpv closes its pipe pair
    /// on handle destroy, `client.c:476-479`).
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let pipe = self.pipe.lock();
            // SAFETY: each fd was created by `wake_pipe`'s `libc::pipe`,
            // closed exactly once here; no thread uses the bus past drop
            // (sessions join before the context drops).
            if let Some(fd) = pipe.read {
                unsafe {
                    libc::close(fd);
                }
            }
            if let Some(fd) = pipe.write {
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_is_surfaced_after_drain() {
        let bus = EventBus::new(2);
        bus.push(EngineEvent::Shutdown);
        bus.push(EngineEvent::Shutdown);
        // Queue is now full; this push is dropped.
        bus.push(EngineEvent::Shutdown);

        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        // Queue drained -> the overflow marker is surfaced once.
        assert!(matches!(
            bus.try_recv(),
            Some(EngineEvent::EventQueueOverflow)
        ));
        assert!(bus.try_recv().is_none());
        // The marker is not repeated on subsequent polls.
        assert!(bus.try_recv().is_none());
    }

    #[test]
    fn overflow_flag_does_not_delay_queued_events() {
        let bus = EventBus::new(1);
        bus.push(EngineEvent::Shutdown);
        // Queue full -> second push dropped, overflow recorded.
        bus.push(EngineEvent::Shutdown);
        // Events already queued are delivered before the overflow marker.
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        assert!(matches!(
            bus.try_recv(),
            Some(EngineEvent::EventQueueOverflow)
        ));
    }

    #[test]
    fn empty_bus_returns_none() {
        let bus = EventBus::new(4);
        assert!(bus.try_recv().is_none());
    }

    #[test]
    fn event_name_covers_all_current_events() {
        // Table must cover every ENGINE_EVENT_* code (ffi/src/lib.rs) and
        // return None (FFI NULL) for anything else.
        let table = [
            (0, "none"),
            (1, "end-of-file"),
            (2, "shutdown"),
            (3, "file-loaded"),
            (4, "seek-done"),
            (5, "warning"),
            (6, "error"),
            (7, "queue-overflow"),
            (8, "property-change"),
            (9, "start-file"),
            (10, "playback-restart"),
            (11, "video-reconfig"),
            (12, "audio-reconfig"),
            (13, "seek-start"),
            (14, "hook"),
            (15, "log-message"),
            (16, "command-reply"),
            (17, "set-property-reply"),
            (18, "get-property-reply"),
        ];
        for (code, want) in table {
            assert_eq!(event_name(code), Some(want), "code {code}");
        }
        assert_eq!(event_name(19), None);
        assert_eq!(event_name(100), None);
        assert_eq!(event_name(u32::MAX), None);
    }

    // ── S7: enable mask ────────────────────────────────────────────────

    #[test]
    fn mask_defaults_all_on_and_filters_at_push() {
        let bus = EventBus::new(8);
        for code in 0..19 {
            assert!(bus.is_enabled(code), "code {code} on by default");
        }
        assert!(!bus.is_enabled(19));
        assert!(!bus.is_enabled(100));
        // Disable file-loaded: pushes are dropped silently (no queue entry,
        // no overflow marker).
        bus.set_enabled(3, false).unwrap();
        assert!(!bus.is_enabled(3));
        bus.push(EngineEvent::FileLoaded {
            duration: None,
            video_streams: 0,
            audio_streams: 0,
        });
        assert!(bus.try_recv().is_none());
        // Re-enable: delivery resumes.
        bus.set_enabled(3, true).unwrap();
        bus.push(EngineEvent::Shutdown);
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        // Already-queued events stay deliverable after a later disable (mpv
        // push-time filter parity): queue while on, disable, still delivered.
        bus.push(EngineEvent::Shutdown);
        bus.set_enabled(2, false).unwrap();
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        bus.set_enabled(2, true).unwrap();
    }

    #[test]
    fn mask_rejects_unknown_codes() {
        let bus = EventBus::new(8);
        assert_eq!(bus.set_enabled(19, false), Err(MaskError::UnknownEvent));
        assert_eq!(bus.set_enabled(100, true), Err(MaskError::UnknownEvent));
        assert_eq!(
            bus.set_enabled(u32::MAX, true),
            Err(MaskError::UnknownEvent)
        );
        assert!(bus.set_enabled(0, false).is_ok());
    }

    // ── S10: reply-slot reservation ──────────────────────────────────────

    #[test]
    fn reserve_fails_closed_when_full() {
        let bus = EventBus::new(2);
        assert!(bus.reserve_reply());
        assert!(bus.reserve_reply());
        // len(0) + reserved(2) >= capacity(2): closed.
        assert!(!bus.reserve_reply());
        // Replies consume their reservations in order.
        bus.push_reply(EngineEvent::Shutdown);
        bus.push_reply(EngineEvent::Shutdown);
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        assert!(matches!(bus.try_recv(), Some(EngineEvent::Shutdown)));
        // Slots are back: reserving works again.
        assert!(bus.reserve_reply());
        bus.cancel_reserve();
        assert!(bus.reserve_reply());
        bus.cancel_reserve();
    }

    #[test]
    fn reserve_fails_closed_when_choked() {
        let bus = EventBus::new(2);
        bus.push(EngineEvent::Shutdown);
        bus.push(EngineEvent::Shutdown);
        bus.push(EngineEvent::Shutdown); // dropped, overflow flagged
        bus.try_recv();
        bus.try_recv();
        // Queue drained but the overflow marker pends (choked, mpv
        // `!choked` parity): no new reservations until the consumer reads
        // the marker.
        assert!(!bus.reserve_reply());
        assert!(matches!(
            bus.try_recv(),
            Some(EngineEvent::EventQueueOverflow)
        ));
        assert!(bus.reserve_reply());
        bus.cancel_reserve();
    }

    #[test]
    fn reserve_is_silent_and_masked_reply_consumes_its_slot() {
        use std::sync::atomic::AtomicUsize;
        let bus = EventBus::new(8);
        let count = Arc::new(AtomicUsize::new(0));
        let bump = Arc::clone(&count);
        bus.set_callback(Some(Arc::new(move || {
            bump.fetch_add(1, Ordering::Relaxed);
        })));
        assert_eq!(count.load(Ordering::Relaxed), 1);
        // Reserving fires nothing (silent, like mpv).
        assert!(bus.reserve_reply());
        assert_eq!(count.load(Ordering::Relaxed), 1);
        // A masked-off reply vanishes but hands its slot back: the next
        // reserve succeeds without any release call in between.
        bus.set_enabled(16, false).unwrap();
        bus.push_reply(EngineEvent::CommandReply {
            userdata: 1,
            error: 0,
        });
        assert!(bus.try_recv().is_none());
        assert!(bus.reserve_reply());
        bus.cancel_reserve();
        bus.set_enabled(16, true).unwrap();
    }

    // ── S7: wake slot ──────────────────────────────────────────────────

    #[test]
    fn wake_is_not_an_event_and_returns_none_fast() {
        let bus = EventBus::new(8);
        bus.wake();
        let start = Instant::now();
        assert!(bus.wait(Duration::from_secs(5)).is_none());
        // Timing-tolerant: the wait ended via the wake, not the 5 s timeout.
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "wake must interrupt the wait, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn wake_interrupts_a_blocked_wait_on_another_thread() {
        let bus = Arc::new(EventBus::new(8));
        let waiter = Arc::clone(&bus);
        let start = Instant::now();
        let handle = std::thread::spawn(move || waiter.wait(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(50));
        bus.wake();
        assert!(handle.join().expect("waiter thread").is_none());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "blocked wait must return on wake, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn queued_event_wins_over_a_racing_wake() {
        let bus = EventBus::new(8);
        bus.push(EngineEvent::Shutdown);
        bus.wake();
        // The event is returned (never suppressed by the wake)…
        assert!(matches!(
            bus.wait(Duration::from_secs(1)),
            Some(EngineEvent::Shutdown)
        ));
        // …and the racing wake token was consumed with it (no stuck token:
        // the next wait times out instead of returning instantly — both are
        // `None`, but a stuck token would spin this loop hot; the 50 ms bound
        // below fails loudly on a spin).
        let start = Instant::now();
        assert!(bus.wait(Duration::from_millis(50)).is_none());
        assert!(start.elapsed() >= Duration::from_millis(40));
    }

    #[test]
    fn wake_tokens_coalesce() {
        let bus = EventBus::new(8);
        bus.wake();
        bus.wake();
        bus.wake();
        assert!(bus.wait(Duration::from_secs(1)).is_none());
        // One token total: the next wait has nothing pending and times out.
        assert!(bus.wait(Duration::from_millis(20)).is_none());
    }

    // ── S7: callback + pipe ────────────────────────────────────────────

    #[test]
    fn callback_fires_on_push_and_wake_not_on_masked_push() {
        use std::sync::atomic::AtomicUsize;
        let bus = EventBus::new(8);
        let count = Arc::new(AtomicUsize::new(0));
        let bump = Arc::clone(&count);
        bus.set_callback(Some(Arc::new(move || {
            bump.fetch_add(1, Ordering::Relaxed);
        })));
        // Installing invokes once immediately (mpv parity).
        assert_eq!(count.load(Ordering::Relaxed), 1);
        bus.push(EngineEvent::Shutdown);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        bus.wake();
        assert_eq!(count.load(Ordering::Relaxed), 3);
        // Masked-off pushes fire nothing.
        bus.set_enabled(3, false).unwrap();
        bus.push(EngineEvent::FileLoaded {
            duration: None,
            video_streams: 0,
            audio_streams: 0,
        });
        assert_eq!(count.load(Ordering::Relaxed), 3);
        // Clearing stops delivery.
        bus.set_callback(None);
        bus.push(EngineEvent::Shutdown);
        bus.wake();
        assert_eq!(count.load(Ordering::Relaxed), 3);
    }

    #[cfg(unix)]
    #[test]
    fn pipe_created_lazily_and_signalled() {
        // SAFETY: fds come from `wake_pipe`; reads are 1-byte, non-blocking.
        unsafe {
            let bus = EventBus::new(8);
            let fd = bus.wake_pipe();
            assert!(fd >= 0, "pipe fd must be valid, got {fd}");
            assert_eq!(bus.wake_pipe(), fd, "same fd on repeat calls");
            let mut byte = [0u8; 1];
            // The post-create byte is already pending (mpv parity).
            assert_eq!(libc::read(fd, byte.as_mut_ptr() as *mut _, 1), 1);
            // One push ⇒ one byte.
            bus.push(EngineEvent::Shutdown);
            assert_eq!(libc::read(fd, byte.as_mut_ptr() as *mut _, 1), 1);
            // Drained: non-blocking read reports empty.
            assert_eq!(libc::read(fd, byte.as_mut_ptr() as *mut _, 1), -1);
            // Wake ⇒ one byte.
            bus.wake();
            assert_eq!(libc::read(fd, byte.as_mut_ptr() as *mut _, 1), 1);
            assert_eq!(libc::read(fd, byte.as_mut_ptr() as *mut _, 1), -1);
        }
    }
}
