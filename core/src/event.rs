//! Event bus: the single channel through which the engine notifies consumers.
//!
//! The design mirrors `mpv_wait_event` but uses a typed Rust enum internally.
//! The C ABI (`ffi/`) converts [`EngineEvent`] into the stable C struct before
//! crossing the boundary.

use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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
}

/// Static introspection name for an `ENGINE_EVENT_*` code (mpv
/// `mpv_event_name`, `client.h:1392` analog).
///
/// Codes are the `ENGINE_EVENT_*` discriminants declared alongside the C
/// event struct in `engine-ffi` (`ffi/src/lib.rs`: 0 `NONE`, 1
/// `END_OF_FILE`, 2 `SHUTDOWN`, 3 `FILE_LOADED`, 4 `SEEK_DONE`, 5 `WARNING`,
/// 6 `ERROR`, 7 `QUEUE_OVERFLOW`, 8 `PROPERTY_CHANGED`). Names are kebab-case
/// of our constant suffixes (note `seek-done`: mpv's deprecated-adjacent
/// `SEEK` is `"seek"`, but our event reports completion only). Returns `None`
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
        _ => None,
    }
}

/// Thread-safe event bus backed by a bounded MPSC channel.
pub struct EventBus {
    tx: Sender<EngineEvent>,
    rx: Receiver<EngineEvent>,
    /// Set when a push was dropped because the queue was full. Cleared when the
    /// consumer surfaces the overflow (mpv's `choked` flag, `client.c`).
    overflowed: AtomicBool,
}

impl EventBus {
    /// Create a new event bus with the given queue depth.
    pub fn new(capacity: usize) -> Self {
        let (tx, rx) = bounded(capacity);
        Self {
            tx,
            rx,
            overflowed: AtomicBool::new(false),
        }
    }

    /// Clone the sender handle so multiple producer threads can push events.
    pub fn sender(&self) -> Sender<EngineEvent> {
        self.tx.clone()
    }

    /// Block until an event arrives or `timeout` elapses.
    ///
    /// Returns `None` on timeout. If the queue overflowed since the last call,
    /// an [`EngineEvent::EventQueueOverflow`] is returned as soon as the queue
    /// drains (mpv surfaces `MPV_EVENT_QUEUE_OVERFLOW` the same way).
    pub fn wait(&self, timeout: Duration) -> Option<EngineEvent> {
        match self.rx.recv_timeout(timeout) {
            Ok(ev) => Some(ev),
            Err(_) => self.take_overflow(),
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
    pub fn push(&self, event: EngineEvent) {
        if self.tx.try_send(event).is_err() {
            self.overflowed.store(true, Ordering::Relaxed);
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
        ];
        for (code, want) in table {
            assert_eq!(event_name(code), Some(want), "code {code}");
        }
        assert_eq!(event_name(9), None);
        assert_eq!(event_name(100), None);
        assert_eq!(event_name(u32::MAX), None);
    }
}
