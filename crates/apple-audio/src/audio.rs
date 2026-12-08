use playback_core::{AudioFormat, AudioSink, AudioSinkFactory, Error, Result};
use std::collections::VecDeque;

use crate::queue::{BUFFER_COUNT, Queue, Submission};

const BUFFERS_PER_SECOND: u32 = 50;

const fn supported(format: &AudioFormat) -> bool {
    format.sample_rate > 0 && matches!(format.channels, 1 | 2)
}

/// Creates a CoreAudio sink for mono or stereo interleaved f32.
#[derive(Default)]
pub struct AudioFactory;

impl AudioSinkFactory for AudioFactory {
    fn id(&self) -> &str {
        "macos.coreaudio"
    }

    fn supports(&self, format: &AudioFormat) -> bool {
        supported(format)
    }

    fn create(&self, format: &AudioFormat) -> Result<Box<dyn AudioSink>> {
        Ok(Box::new(Output::new(*format)?))
    }
}

struct ScheduledBuffer {
    sample_start: f64,
    media_start: u64,
    frames: u64,
}

struct Output {
    queue: Queue,
    schedule: VecDeque<ScheduledBuffer>,
    channels: usize,
    buffer_frames: usize,
    submitted: u64,
    played: u64,
    next_sample: f64,
    running: bool,
    active: bool,
    started: bool,
    has_sample_time: bool,
    lost_schedule: bool,
}

impl Output {
    fn new(format: AudioFormat) -> Result<Self> {
        if !supported(&format) {
            return Err(Error::Unsupported(
                "CoreAudio requires mono or stereo f32 with a nonzero sample rate".into(),
            ));
        }
        let channels = usize::from(format.channels);
        let buffer_frames = format
            .sample_rate
            .div_ceil(BUFFERS_PER_SECOND)
            .clamp(64, 4096) as usize;
        let capacity = (buffer_frames * channels * size_of::<f32>()) as u32;
        Ok(Self {
            queue: Queue::new(format, capacity)?,
            schedule: VecDeque::new(),
            channels,
            buffer_frames,
            submitted: 0,
            played: 0,
            next_sample: 0.0,
            running: false,
            active: false,
            started: false,
            has_sample_time: false,
            lost_schedule: false,
        })
    }

    fn start_if_pending(&mut self) -> Result<()> {
        if self.running && !self.active && self.submitted > self.played {
            self.queue.start()?;
            self.active = true;
            self.started = true;
        }
        Ok(())
    }

    fn update_clock(&mut self) -> Result<()> {
        if self.lost_schedule {
            return Err(Error::Backend(
                "CoreAudio lost the PCM buffer schedule".into(),
            ));
        }
        if !self.active || self.schedule.is_empty() {
            return Ok(());
        }
        let Some(now) = self.queue.sample_time()? else {
            // The first sample timestamp can arrive after the queue starts.
            return Ok(());
        };
        self.has_sample_time = true;
        // A queue clock can tick while the device is rendering silence. Only
        // advance across scheduled PCM ranges, using the media frame counter
        // as a separate domain from the device's sample timestamps.
        while let Some(buffer) = self.schedule.front() {
            let passed = (now - buffer.sample_start).max(0.0) as u64;
            self.played = self
                .played
                .max(buffer.media_start + passed.min(buffer.frames));
            if passed < buffer.frames {
                break;
            }
            self.schedule.pop_front();
        }
        Ok(())
    }
}

impl AudioSink for Output {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err(Error::InvalidData(
                "CoreAudio received a partial interleaved audio frame".into(),
            ));
        }
        self.update_clock()?;
        let capacity = (self.buffer_frames * BUFFER_COUNT) as u64;
        let free = capacity - (self.submitted - self.played);
        let frames = (samples.len() / self.channels)
            .min(self.buffer_frames)
            .min(free as usize);
        if frames == 0 {
            return Ok(0);
        }
        let submitted = self
            .submitted
            .checked_add(frames as u64)
            .ok_or_else(|| Error::InvalidState("CoreAudio frame count overflow".into()))?;
        let Submission::Scheduled(start) = self.queue.submit(&samples[..frames * self.channels])?
        else {
            return Ok(0);
        };
        // Priming PCM is contiguous until the device clock first starts.
        let Some(sample_start) =
            start.or_else(|| (!self.has_sample_time).then_some(self.next_sample))
        else {
            // The queue owns this buffer after enqueue. Flush can recover the
            // queue, but counting playback without a start time would be wrong.
            self.lost_schedule = true;
            return Err(Error::Backend(
                "CoreAudio returned no PCM start timestamp".into(),
            ));
        };
        let sample_start = sample_start.max(self.next_sample);
        self.schedule.push_back(ScheduledBuffer {
            sample_start,
            media_start: self.submitted,
            frames: frames as u64,
        });
        self.next_sample = sample_start + frames as f64;
        self.submitted = submitted;
        self.start_if_pending()?;
        Ok(frames)
    }

    fn played_frames(&mut self) -> Result<u64> {
        self.update_clock()?;
        Ok(self.played)
    }

    fn pause(&mut self) -> Result<()> {
        let clock = self.update_clock();
        if self.active {
            self.queue.pause()?;
            self.active = false;
        }
        self.running = false;
        clock
    }

    fn resume(&mut self) -> Result<()> {
        self.running = true;
        self.start_if_pending()
    }

    fn flush(&mut self) -> Result<()> {
        if self.submitted != 0 || self.lost_schedule {
            self.queue.reset(self.started)?;
        }
        self.schedule.clear();
        self.submitted = 0;
        self.played = 0;
        self.next_sample = 0.0;
        self.active = false;
        self.started = false;
        self.has_sample_time = false;
        self.lost_schedule = false;
        Ok(())
    }
}
