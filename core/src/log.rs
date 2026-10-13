//! S12a core foundation: log-message subscription queue.
//!
//! mpv precedent (verified 2026-10-10 against `../mpv`):
//!
//! * Level model: `mpv_log_level` (`include/mpv/client.h:1427-1436`) — NONE 0,
//!   FATAL 10, ERROR 20, WARN 30, INFO 40, V 50, DEBUG 60, TRACE 70. "The lower
//!   the number, the more important the message is." [`LogLevel`] reuses these
//!   numerics verbatim so the future FFI layer can translate 1:1.
//! * Message shape: `mpv_event_log_message` (`client.h:1438-1463`) — prefix,
//!   level-as-string, text (one line + trailing newline), numeric level. When
//!   the message buffer overflows mpv sets prefix to `"overflow"` with an
//!   informative text — the FFI-wiring agent must synthesize that (see
//!   [`LogEntry::Overflow`]).
//! * Subscription: `mpv_request_log_messages(ctx, min_level)`
//!   (`client.h:1684-1692`): `min_level` is one of
//!   `no fatal error warn info v debug trace`, default `"no"` = disabled.
//!   (`"terminal-default"` is option-layer dependent and has no analog here;
//!   the internal `"status"`/`"stats"` levels in `common/msg.c:1201-1224` map
//!   to 0 / never-used and are likewise excluded.) The implementation keeps a
//!   per-client `mp_log_buffer` sized 1000 (10000 when level ≥ V),
//!   level-filtered at insert, drained as generated events
//!   (`player/client.c:1871-1907` + `gen_log_message_event`, `client.c:1909-1936`).
//!   The delivery pipe is `mp_msg_log_buffer_new/read` (`common/msg.c`) —
//!   **not** `osdep/io` (that is the wakeup-pipe precedent, already cited in
//!   [`crate::event`]) and **not** `ta_log` (no such facility; `ta_` is mpv's
//!   talloc wrapper).
//! * Overflow: the client event queue is bounded; a full queue drops the event
//!   and sets `choked`, and `MPV_EVENT_QUEUE_OVERFLOW` is surfaced once the
//!   queue drains (`send_event`, `player/client.c:707-750`; recovery
//!   `client.c:913-925`). This module reuses the [`crate::event::EventBus`]
//!   overflow precedent verbatim: drops set a flag, the flag surfaces exactly
//!   once on drain, queued messages are always delivered before the marker.
//!
//! Differences from [`crate::event::EventBus`] (deliberate, mpv parity):
//!
//! * Default is **off** (EventBus defaults all-on). [`LogRegistry::log`] drops
//!   silently while disabled — no queue entry, no overflow flag — because mpv
//!   has no buffer at all until subscribed (`client.c:1909-1911` returns false
//!   when `ctx->messages` is NULL).
//! * Disabling or changing the level **clears** the queue (mpv destroys the
//!   buffer: `client.c:1888-1892`). Queued-but-unread messages do not survive
//!   a disable, unlike EventBus mask-off (which keeps queued events). A
//!   re-request at the *same* level is a no-op and keeps the queue (mpv only
//!   destroys when `level != ctx->messages_level`).
//!
//! What this module does NOT do (owned by the sequenced FFI-wiring agent):
//!
//! * No threads, no global state. `LogRegistry` is an owned struct; ingestion
//!   and draining both take `&mut self`. The FFI agent must hold it behind the
//!   single session lock (`ffi/src/playback.rs` threading model) and must
//!   never share it across threads without external locking.
//! * No `tracing` bridge. [`LogRegistry::log`] is the ingestion point future
//!   internal producers call; wiring `tracing` records into it is
//!   session-layer work.
//! * No `EngineEvent` variant. [`LogEntry`] drains here; the FFI agent maps
//!   `Message` to the LOG_MESSAGE payload and `Overflow` per its docs.

use std::collections::VecDeque;

/// Log verbosity, mirroring `mpv_log_level`
/// (`../mpv/include/mpv/client.h:1427-1436`).
///
/// Lower is more important. [`LogLevel::None`] is never a message level (mpv:
// `"no"` disables, and `MPV_LOG_LEVEL_NONE` "is never used when receiving
/// messages"); as a filter it means disabled, which [`LogRegistry`] tracks via
/// its enabled flag instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogLevel {
    /// Disable absolutely all messages (`"no"`). Never queued as a message.
    None,
    /// Critical/aborting errors (`"fatal"`).
    Fatal,
    /// Simple errors (`"error"`).
    Error,
    /// Possible problems (`"warn"`).
    Warn,
    /// Informational message (`"info"`).
    Info,
    /// Noisy informational message (`"v"`).
    Verbose,
    /// Very noisy technical information (`"debug"`).
    Debug,
    /// Extremely noisy (`"trace"`).
    Trace,
}

impl LogLevel {
    /// Numeric value from the `mpv_log_level` enum (0/10/20/…/70).
    pub fn numeric(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Fatal => 10,
            Self::Error => 20,
            Self::Warn => 30,
            Self::Info => 40,
            Self::Verbose => 50,
            Self::Debug => 60,
            Self::Trace => 70,
        }
    }

    /// The `mpv_request_log_messages` level string
    /// (`client.h:1684-1692`: `no fatal error warn info v debug trace`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "no",
            Self::Fatal => "fatal",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Verbose => "v",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// Parse a `mpv_request_log_messages` level string (case-sensitive, like
    /// mpv's `bstr_equals0` match in `player/client.c:1876-1881`).
    ///
    /// Returns `None` for anything outside the eight documented strings —
    /// notably `"terminal-default"` (option-layer dependent, no analog here),
    /// the internal `"status"`/`"stats"` levels (`common/msg.c:1201-1224`),
    /// and the empty string.
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "no" => Some(Self::None),
            "fatal" => Some(Self::Fatal),
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "v" => Some(Self::Verbose),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }

    /// All levels in increasing numerics, including [`LogLevel::None`].
    pub fn all() -> [Self; 8] {
        [
            Self::None,
            Self::Fatal,
            Self::Error,
            Self::Warn,
            Self::Info,
            Self::Verbose,
            Self::Debug,
            Self::Trace,
        ]
    }
}

/// One log message: the `mpv_event_log_message` analog
/// (`client.h:1438-1463`: prefix / level string / text / numeric level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogMessage {
    /// Module prefix identifying the sender (e.g. `"demux"`, `"vo"`).
    pub prefix: String,
    /// Verbosity of this message ([`LogLevel::None`] is never constructed —
    /// see [`LogRegistry::log`]).
    pub level: LogLevel,
    /// One line of text, terminated with a newline character (mpv
    /// `client.h:1456-1460` parity). Core stores it verbatim; producers and
    /// the FFI bridge guarantee the shape.
    pub text: String,
}

impl LogMessage {
    /// Build a message from its parts.
    pub fn new(prefix: impl Into<String>, level: LogLevel, text: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            level,
            text: text.into(),
        }
    }

    /// The level as string (the `mpv_event_log_message::level` field).
    pub fn level_str(&self) -> &'static str {
        self.level.as_str()
    }

    /// The level as number (the `mpv_event_log_message::log_level` field).
    pub fn level_numeric(&self) -> u8 {
        self.level.numeric()
    }
}

/// Failure modes for [`LogRegistry::request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogRequestError {
    /// The level string is not one of the eight documented names (mpv returns
    /// `MPV_ERROR_INVALID_PARAMETER` here, `client.c:1884-1885`). The
    /// registry is left unchanged.
    UnknownLevel,
}

impl std::fmt::Display for LogRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownLevel => write!(f, "unknown log level"),
        }
    }
}

impl std::error::Error for LogRequestError {}

/// One drained item from [`LogRegistry::try_recv`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntry {
    /// A queued log message.
    Message(LogMessage),
    /// The queue overflowed while full: one or more messages were dropped.
    ///
    /// Surfaced exactly once, only after the queue has drained (the
    /// [`crate::event::EventBus`] / mpv `choked` precedent). **FFI handoff:**
    /// when the FFI agent sees this (via [`LogRegistry::try_recv`] or the
    /// `overflowed` flag on [`DrainedLogs`]), it must synthesize one
    /// `LOG_MESSAGE` with `prefix = "overflow"` and an informative text (mpv
    /// `client.h:1440-1445` parity: *"if the message buffer overflows, this
    /// will be set to the string `overflow` … and the text field will contain
    /// an informative message"*). Exact wording is the FFI agent's call;
    /// suggested level is `warn`. Do **not** map this to the generic
    /// `QUEUE_OVERFLOW` event as well — that event accounts the *event* queue,
    /// this marker accounts the *log* queue; double-reporting would confuse
    /// consumers draining both.
    Overflow,
}

/// Bulk-drain result from [`LogRegistry::drain`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DrainedLogs {
    /// Queued messages, oldest first.
    pub messages: Vec<LogMessage>,
    /// Whether messages were dropped to overflow since the previous drain.
    /// Same FFI synthesis duty as [`LogEntry::Overflow`]; the flag is cleared
    /// by the drain that reports it.
    pub overflowed: bool,
}

/// Bounded log-message subscription queue (S12a core).
///
/// Owned struct: no threads, no global state, no interior mutability. Both
/// ingestion ([`LogRegistry::log`]) and draining ([`LogRegistry::try_recv`],
/// [`LogRegistry::drain`]) take `&mut self`; the session layer serializes
/// access behind its single lock.
pub struct LogRegistry {
    queue: VecDeque<LogMessage>,
    capacity: usize,
    enabled: bool,
    /// Active minimum level; [`LogLevel::None`] while disabled (mirrors mpv's
    /// default `"no"`).
    min_level: LogLevel,
    /// Set when a message was dropped because the queue was full (mpv
    /// `choked`, `client.c:741-745`; [`crate::event::EventBus`] `overflowed`).
    overflowed: bool,
}

impl LogRegistry {
    /// Create a disabled registry with the given queue depth (mpv default is
    /// disabled — `"no"`; `client.h:1687-1689`).
    ///
    /// A capacity of 0 is legal: every passing message records an overflow.
    pub fn new(capacity: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(capacity),
            capacity,
            enabled: false,
            min_level: LogLevel::None,
            overflowed: false,
        }
    }

    /// Subscribe (`"fatal"`…`"trace"`) or unsubscribe (`"no"`) — the
    /// `mpv_request_log_messages` analog (`client.h:1687`).
    ///
    /// * `"no"` disables and **clears** queue + overflow flag (mpv destroys
    ///   the buffer on disable, `client.c:1888-1892`).
    /// * A *different* level clears queue + overflow flag and re-subscribes
    ///   (mpv destroys the buffer on level change, `client.c:1888`).
    /// * Re-requesting the *current* level is a no-op that keeps the queue.
    /// * Unknown strings return [`LogRequestError::UnknownLevel`] and leave
    ///   the registry untouched (mpv `MPV_ERROR_INVALID_PARAMETER`).
    pub fn request(&mut self, min_level: &str) -> Result<(), LogRequestError> {
        let level = LogLevel::from_str(min_level).ok_or(LogRequestError::UnknownLevel)?;
        if level == LogLevel::None {
            self.enabled = false;
            self.min_level = LogLevel::None;
            self.queue.clear();
            self.overflowed = false;
            return Ok(());
        }
        if !self.enabled || level != self.min_level {
            self.queue.clear();
            self.overflowed = false;
        }
        self.enabled = true;
        self.min_level = level;
        Ok(())
    }

    /// Unsubscribe; infallible shorthand for `request("no")`.
    pub fn disable(&mut self) {
        self.enabled = false;
        self.min_level = LogLevel::None;
        self.queue.clear();
        self.overflowed = false;
    }

    /// Whether subscription is active (anything but `"no"`).
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Active minimum level, or [`LogLevel::None`] while disabled.
    pub fn min_level(&self) -> LogLevel {
        self.min_level
    }

    /// Queue depth passed to [`LogRegistry::new`].
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of messages currently queued.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether the queue holds no messages (says nothing about a pending
    /// overflow marker — drain with [`LogRegistry::try_recv`]).
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Ingest one message from an internal producer (the future
    /// `tracing`-bridge call site).
    ///
    /// Filtered at push time (mpv `mp_msg_log_buffer` insert filter +
    /// [`crate::event::EventBus`] push-time mask parity). A message is dropped
    /// silently — no queue entry, no overflow flag — when:
    ///
    /// * the registry is disabled (no buffer exists, `client.c:1909-1911`);
    /// * `level` is [`LogLevel::None`] (never used when receiving messages);
    /// * `level` is more verbose than the subscribed minimum, i.e.
    ///   `level.numeric() > min_level.numeric()` (lower number = more
    ///   important).
    ///
    /// Otherwise the message is queued; if the queue is full it is dropped
    /// and the overflow flag is set (mpv `choked`).
    pub fn log(&mut self, prefix: &str, level: LogLevel, text: &str) {
        if !self.enabled || level == LogLevel::None {
            return;
        }
        if level.numeric() > self.min_level.numeric() {
            return;
        }
        if self.queue.len() >= self.capacity {
            self.overflowed = true;
            return;
        }
        self.queue.push_back(LogMessage::new(prefix, level, text));
    }

    /// Pop one entry: the oldest queued message, or — once the queue has
    /// drained — a single [`LogEntry::Overflow`] if drops happened (mpv
    /// "recover from overflow", `client.c:915-919`). Returns `None` when the
    /// queue is empty and no overflow is pending. The overflow marker is not
    /// repeated.
    pub fn try_recv(&mut self) -> Option<LogEntry> {
        if let Some(msg) = self.queue.pop_front() {
            return Some(LogEntry::Message(msg));
        }
        if self.overflowed {
            self.overflowed = false;
            return Some(LogEntry::Overflow);
        }
        None
    }

    /// Take every queued message plus the overflow flag in one call (the
    /// bulk-drain API for the FFI agent's LOG_MESSAGE pump). Clears the queue
    /// and the flag.
    pub fn drain(&mut self) -> DrainedLogs {
        let messages = std::mem::take(&mut self.queue).into_iter().collect();
        let overflowed = std::mem::replace(&mut self.overflowed, false);
        DrainedLogs {
            messages,
            overflowed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_strings_round_trip() {
        let table = [
            (LogLevel::None, 0, "no"),
            (LogLevel::Fatal, 10, "fatal"),
            (LogLevel::Error, 20, "error"),
            (LogLevel::Warn, 30, "warn"),
            (LogLevel::Info, 40, "info"),
            (LogLevel::Verbose, 50, "v"),
            (LogLevel::Debug, 60, "debug"),
            (LogLevel::Trace, 70, "trace"),
        ];
        for (level, numeric, name) in table {
            assert_eq!(level.numeric(), numeric, "{name}");
            assert_eq!(level.as_str(), name);
            assert_eq!(LogLevel::from_str(name), Some(level), "{name}");
        }
        assert_eq!(LogLevel::all().len(), 8);
    }

    #[test]
    fn level_parse_rejects_non_mpv_strings() {
        for bad in [
            "",
            "terminal-default", // option-layer dependent, no analog
            "status",           // internal (msg.c), never exported
            "stats",            // internal (msg.c), never exported
            "WARN",             // case-sensitive, like mpv's bstr_equals0
            "warning",
            "information",
            "no ",
            " trace",
        ] {
            assert_eq!(LogLevel::from_str(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn new_registry_is_default_off() {
        let mut reg = LogRegistry::new(8);
        assert!(!reg.is_enabled());
        assert_eq!(reg.min_level(), LogLevel::None);
        assert_eq!(reg.capacity(), 8);
        assert_eq!(reg.len(), 0);
        assert!(reg.is_empty());
        // Ingestion while disabled drops silently: no entry, no overflow.
        reg.log("vo", LogLevel::Fatal, "boom\n");
        assert!(reg.is_empty());
        assert_eq!(reg.try_recv(), None);
        assert_eq!(reg.try_recv(), None);
    }

    #[test]
    fn level_filter_passes_important_drops_verbose() {
        let mut reg = LogRegistry::new(16);
        reg.request("warn").unwrap();
        assert!(reg.is_enabled());
        assert_eq!(reg.min_level(), LogLevel::Warn);
        reg.log("a", LogLevel::Fatal, "f\n");
        reg.log("a", LogLevel::Error, "e\n");
        reg.log("a", LogLevel::Warn, "w\n");
        reg.log("a", LogLevel::Info, "i\n");
        reg.log("a", LogLevel::Verbose, "v\n");
        reg.log("a", LogLevel::Debug, "d\n");
        reg.log("a", LogLevel::Trace, "t\n");
        assert_eq!(reg.len(), 3);
        let drained = reg.drain();
        assert!(!drained.overflowed);
        let levels: Vec<LogLevel> = drained.messages.iter().map(|m| m.level).collect();
        assert_eq!(
            levels,
            vec![LogLevel::Fatal, LogLevel::Error, LogLevel::Warn]
        );
        // Payload shape survives the round trip.
        assert_eq!(drained.messages[0].prefix, "a");
        assert_eq!(drained.messages[0].text, "f\n");
        assert_eq!(drained.messages[0].level_str(), "fatal");
        assert_eq!(drained.messages[0].level_numeric(), 10);
    }

    #[test]
    fn trace_level_passes_everything_but_none() {
        let mut reg = LogRegistry::new(16);
        reg.request("trace").unwrap();
        for level in [
            LogLevel::Fatal,
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Verbose,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            reg.log("m", level, "x\n");
        }
        // NONE is never queued, even at trace (mpv: never used on receive).
        reg.log("m", LogLevel::None, "x\n");
        assert_eq!(reg.len(), 7);
        // Filtered-out verbosity never sets the overflow flag …
        let mut reg2 = LogRegistry::new(1);
        reg2.request("fatal").unwrap();
        reg2.log("m", LogLevel::Trace, "dropped by filter\n");
        reg2.log("m", LogLevel::Fatal, "kept\n");
        assert_eq!(reg2.len(), 1);
        assert!(matches!(reg2.try_recv(), Some(LogEntry::Message(_))));
        assert_eq!(reg2.try_recv(), None);
    }

    #[test]
    fn fatal_filter_keeps_only_fatal() {
        let mut reg = LogRegistry::new(8);
        reg.request("fatal").unwrap();
        reg.log("m", LogLevel::Fatal, "f\n");
        reg.log("m", LogLevel::Error, "e\n");
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn overflow_surfaces_once_after_drain() {
        let mut reg = LogRegistry::new(2);
        reg.request("trace").unwrap();
        reg.log("m", LogLevel::Info, "one\n");
        reg.log("m", LogLevel::Info, "two\n");
        reg.log("m", LogLevel::Info, "dropped\n");
        assert!(matches!(reg.try_recv(), Some(LogEntry::Message(m)) if m.text == "one\n"));
        assert!(matches!(reg.try_recv(), Some(LogEntry::Message(m)) if m.text == "two\n"));
        assert_eq!(reg.try_recv(), Some(LogEntry::Overflow));
        assert_eq!(reg.try_recv(), None);
        assert_eq!(reg.try_recv(), None);
    }

    #[test]
    fn overflow_flag_does_not_delay_queued_messages() {
        let mut reg = LogRegistry::new(1);
        reg.request("trace").unwrap();
        reg.log("m", LogLevel::Info, "kept\n");
        reg.log("m", LogLevel::Info, "dropped\n");
        assert!(matches!(reg.try_recv(), Some(LogEntry::Message(_))));
        assert_eq!(reg.try_recv(), Some(LogEntry::Overflow));
        assert_eq!(reg.try_recv(), None);
    }

    #[test]
    fn unknown_level_leaves_registry_untouched() {
        let mut reg = LogRegistry::new(8);
        assert_eq!(reg.request("bogus"), Err(LogRequestError::UnknownLevel));
        assert!(!reg.is_enabled());
        reg.request("info").unwrap();
        reg.log("m", LogLevel::Info, "kept\n");
        assert_eq!(
            reg.request("everything"),
            Err(LogRequestError::UnknownLevel)
        );
        assert!(reg.is_enabled());
        assert_eq!(reg.min_level(), LogLevel::Info);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn disable_clears_queue_and_flag() {
        // mpv destroys the buffer on unsubscribe (client.c:1888-1892):
        // queued-but-unread messages do not survive a disable.
        let mut reg = LogRegistry::new(2);
        reg.request("trace").unwrap();
        reg.log("m", LogLevel::Info, "one\n");
        reg.log("m", LogLevel::Info, "two\n");
        reg.log("m", LogLevel::Info, "dropped\n");
        reg.disable();
        assert!(!reg.is_enabled());
        assert_eq!(reg.min_level(), LogLevel::None);
        assert!(reg.is_empty());
        assert_eq!(reg.try_recv(), None);
        let drained = reg.drain();
        assert!(drained.messages.is_empty());
        assert!(!drained.overflowed);
        // Re-enable starts empty.
        reg.request("info").unwrap();
        assert!(reg.is_empty());
        assert_eq!(reg.try_recv(), None);
    }

    #[test]
    fn level_change_clears_but_same_level_keeps() {
        let mut reg = LogRegistry::new(8);
        reg.request("info").unwrap();
        reg.log("m", LogLevel::Info, "kept?\n");
        assert_eq!(reg.len(), 1);
        // Same level: no-op, queue survives.
        reg.request("info").unwrap();
        assert_eq!(reg.len(), 1);
        // Different level: buffer destroyed, queue cleared.
        reg.request("debug").unwrap();
        assert_eq!(reg.len(), 0);
        assert_eq!(reg.try_recv(), None);
        assert_eq!(reg.min_level(), LogLevel::Debug);
    }

    #[test]
    fn drain_reports_overflow_and_clears() {
        let mut reg = LogRegistry::new(1);
        reg.request("trace").unwrap();
        reg.log("m", LogLevel::Info, "kept\n");
        reg.log("m", LogLevel::Info, "dropped\n");
        let drained = reg.drain();
        assert_eq!(drained.messages.len(), 1);
        assert_eq!(drained.messages[0].text, "kept\n");
        assert!(drained.overflowed);
        // Flag is cleared by the drain that reported it.
        assert_eq!(reg.try_recv(), None);
        let again = reg.drain();
        assert!(again.messages.is_empty());
        assert!(!again.overflowed);
    }

    #[test]
    fn zero_capacity_always_overflows_but_filters_first() {
        let mut reg = LogRegistry::new(0);
        reg.request("warn").unwrap();
        // Filtered messages still set nothing …
        reg.log("m", LogLevel::Info, "filtered\n");
        assert_eq!(reg.try_recv(), None);
        // … but any passing message records an overflow.
        reg.log("m", LogLevel::Error, "nowhere to put it\n");
        assert_eq!(reg.try_recv(), Some(LogEntry::Overflow));
        assert_eq!(reg.try_recv(), None);
    }
}
