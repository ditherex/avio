//! Master A/V clock.
//!
//! The [`MediaClock`] is the single source of truth for the current playback
//! position. Both the audio and video pipelines are slaved to it.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

/// Atomic media clock backed by a monotonic wall clock.
///
/// Time is stored internally as microseconds (i64) so atomic loads/stores are
/// a single instruction on every supported arch.
pub struct MediaClock {
    /// Current position in microseconds (negative means not yet started).
    position_us: AtomicI64,
    /// Wall-clock epoch: the `Instant` at which `position_us == 0`.
    epoch: parking_lot::Mutex<Option<Instant>>,
    /// Playback rate (1.0 = normal speed). Stored as fixed-point ×1000.
    rate_milli: AtomicI64,
    /// Whether the clock is paused.
    paused: AtomicI64, // 0 = running, 1 = paused (bool via i64 for atomics)
}

impl MediaClock {
    /// Create a new, stopped clock.
    pub fn new() -> Self {
        Self {
            position_us: AtomicI64::new(-1),
            epoch: parking_lot::Mutex::new(None),
            rate_milli: AtomicI64::new(1_000), // 1.0× speed
            paused: AtomicI64::new(1),
        }
    }

    /// Start the clock from `position`.
    pub fn start(&self, position: Duration) {
        let us = position.as_micros() as i64;
        self.position_us.store(us, Ordering::Release);
        *self.epoch.lock() = Some(Instant::now() - position);
        self.paused.store(0, Ordering::Release);
    }

    /// Pause the clock, freezing the current position.
    pub fn pause(&self) {
        // Flush the current wall-clock offset into position_us before pausing.
        let _ = self.now_us();
        self.paused.store(1, Ordering::Release);
    }

    /// Resume from the current position.
    pub fn resume(&self) {
        if self.paused.load(Ordering::Acquire) == 1 {
            let pos_us = self.position_us.load(Ordering::Acquire);
            let pos = Duration::from_micros(pos_us.max(0) as u64);
            *self.epoch.lock() = Some(Instant::now() - pos);
            self.paused.store(0, Ordering::Release);
        }
    }

    /// Seek the clock to `position`.
    pub fn seek(&self, position: Duration) {
        let us = position.as_micros() as i64;
        self.position_us.store(us, Ordering::Release);
        if self.paused.load(Ordering::Acquire) == 0 {
            *self.epoch.lock() = Some(Instant::now() - position);
        }
    }

    /// Reset the clock to its initial stopped state.
    ///
    /// Called when a new file is loaded; mirrors mpv resetting
    /// `mpctx->playback_pts = MP_NOPTS_VALUE` before starting the next file
    /// (`playloop.c:266`), so a fresh file reports position 0 rather than the
    /// previous file's clock.
    pub fn reset(&self) {
        self.position_us.store(-1, Ordering::Release);
        *self.epoch.lock() = None;
        self.paused.store(1, Ordering::Release);
    }

    /// Return the current clock position in microseconds.
    ///
    /// If the clock is running, this advances on every call.
    pub fn now_us(&self) -> i64 {
        if self.paused.load(Ordering::Acquire) == 1 {
            return self.position_us.load(Ordering::Acquire);
        }
        let epoch = self.epoch.lock();
        if let Some(epoch) = *epoch {
            let elapsed_us = epoch.elapsed().as_micros() as i64;
            let rate = self.rate_milli.load(Ordering::Acquire);
            let pos = elapsed_us * rate / 1_000;
            self.position_us.store(pos, Ordering::Release);
            pos
        } else {
            -1
        }
    }

    /// Current position as a [`Duration`], or `None` if the clock has not started.
    pub fn now(&self) -> Option<Duration> {
        let us = self.now_us();
        if us < 0 {
            None
        } else {
            Some(Duration::from_micros(us as u64))
        }
    }

    /// Set the playback rate (e.g. `1.5` for 1.5× speed).
    pub fn set_rate(&self, rate: f64) {
        // Re-anchor the epoch so the position is continuous across rate changes.
        let _ = self.now_us();
        self.rate_milli
            .store((rate * 1_000.0) as i64, Ordering::Release);
        let pos_us = self.position_us.load(Ordering::Acquire);
        let pos = Duration::from_micros(pos_us.max(0) as u64);
        *self.epoch.lock() = Some(Instant::now() - pos);
    }
}

impl Default for MediaClock {
    fn default() -> Self {
        Self::new()
    }
}
