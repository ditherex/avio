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
}
