use std::collections::VecDeque;

use crate::ffi::Time;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

struct Segment {
    start_ns: u64,
    first_frame: u64,
    frames: u64,
}

/// Tracks only submitted PCM. Silence used to fill the device buffers never
/// creates a segment or advances media time.
pub(super) struct Clock {
    rate: u32,
    segments: VecDeque<Segment>,
    delivered: u64,
    played: u64,
    paused_at: Option<u64>,
}

impl Clock {
    pub fn new(rate: u32, capacity: usize) -> Self {
        Self {
            rate,
            segments: VecDeque::with_capacity(capacity),
            delivered: 0,
            played: 0,
            paused_at: None,
        }
    }

    pub fn schedule(&mut self, time: &Time, now: u64, frames: u64) {
        let delay_ns =
            i128::from(time.delay) * i128::from(time.rate_num) * NANOS_PER_SECOND as i128
                / i128::from(time.rate_denom);
        let buffered = time.queued.saturating_add(time.buffered);
        let graph_start = (i128::from(time.now) + delay_ns + i128::from(self.duration(buffered)))
            .clamp(i128::from(now), i128::from(u64::MAX)) as u64;
        let start_ns = self.segments.back().map_or(graph_start, |previous| {
            graph_start.max(
                previous
                    .start_ns
                    .saturating_add(self.duration(previous.frames)),
            )
        });
        self.segments.push_back(Segment {
            start_ns,
            first_frame: self.delivered,
            frames,
        });
        self.delivered += frames;
    }

    pub fn update(&mut self, now: u64) -> u64 {
        if self.paused_at.is_some() {
            return self.played;
        }
        while let Some(segment) = self.segments.front() {
            let elapsed = now.saturating_sub(segment.start_ns);
            let frames = u128::from(elapsed) * u128::from(self.rate) / NANOS_PER_SECOND;
            let reached = frames.min(u128::from(segment.frames)) as u64;
            self.played = self.played.max(segment.first_frame + reached);
            if reached != segment.frames {
                break;
            }
            self.segments.pop_front();
        }
        self.played
    }

    pub fn pause(&mut self, now: u64) {
        self.update(now);
        self.paused_at = Some(now);
    }

    pub fn resume(&mut self, now: u64) {
        if let Some(paused_at) = self.paused_at.take() {
            let elapsed = now.saturating_sub(paused_at);
            for segment in &mut self.segments {
                segment.start_ns = segment.start_ns.saturating_add(elapsed);
            }
        }
    }

    pub fn clear(&mut self) {
        self.segments.clear();
        self.delivered = 0;
        self.played = 0;
        self.paused_at = None;
    }

    fn duration(&self, frames: u64) -> u64 {
        (u128::from(frames) * NANOS_PER_SECOND)
            .div_ceil(u128::from(self.rate))
            .min(u128::from(u64::MAX)) as u64
    }
}
