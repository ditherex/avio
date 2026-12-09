use crate::registry::OpenedComponents;
use crate::worker::DecodeWorker;
use crate::{
    AudioBlock, AudioFormat, Error, ErrorKind, MediaFrame, MediaInfo, Registry, Result,
    SelectedComponents, VideoData, VideoFrame,
};
use std::{
    collections::VecDeque,
    ops::RangeInclusive,
    path::Path,
    time::{Duration, Instant},
};

const VIDEO_QUEUE_CAPACITY: usize = 8;
const DEVICE_VIDEO_QUEUE_CAPACITY: usize = 3;
const AUDIO_QUEUE_CAPACITY: usize = 4;
const POLL_READ_BUDGET: usize = 32;
const POLL_WRITE_BUDGET: usize = 32;
const MAX_WRITE_SAMPLES: usize = 16_384;

/// Maximum number of undrained [PlayerEvent]s. When full, the oldest event is discarded.
pub const EVENT_QUEUE_CAPACITY: usize = 64;

/// Accepted playback rates for [Player::set_speed].
pub const SPEED_RANGE: RangeInclusive<f64> = 0.25..=4.0;

/// A monotonic time source used for media without an active audio clock.
pub trait Clock {
    /// Returns elapsed time from a fixed, arbitrary epoch.
    fn now(&self) -> Duration;
}

struct MonotonicClock(Instant);

impl Clock for MonotonicClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// State of the current presentation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackState {
    /// No input is open.
    #[default]
    Closed,
    /// The presentation clock is running.
    Playing,
    /// The presentation clock is frozen.
    Paused,
    /// The input and outputs have finished and been released.
    Ended,
    /// An active component returned an error and was released.
    Failed,
}

/// A notification queued by the player for the host to drain.
///
/// Events are queued in the order the player observed them and are drained with
/// [Player::next_event] or [Player::drain_events]. The queue holds at most
/// [EVENT_QUEUE_CAPACITY] events; when full, the oldest event is discarded.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum PlayerEvent {
    /// An input was opened and its components were negotiated.
    FileLoaded(MediaInfo),
    /// The playback state changed.
    StateChanged(PlaybackState),
    /// A host seek flushed queued output and moved to this position.
    SeekCompleted(Duration),
    /// The input and every output drained; the state becomes [PlaybackState::Ended].
    EndOfFile,
    /// An operation failed. A failure of the active session also releases it.
    Error {
        /// The failure's category.
        kind: ErrorKind,
        /// Human-readable description of the failure.
        message: String,
    },
}

/// Progress and newly available output from a player poll.
#[derive(Debug)]
pub struct PollOutcome {
    /// State after the poll.
    pub state: PlaybackState,
    /// Presentation timestamp after the poll.
    pub position: Duration,
    /// Most recent exportable video frame due in this poll.
    pub video: Option<VideoFrame>,
    /// Whether a video frame completed platform submission since the previous poll.
    ///
    /// Deferred submission may complete without a new `video`, even while paused.
    /// This does not confirm display scanout or count redraws of an old picture.
    pub video_presented: bool,
    /// Next due audio block for headless playback.
    pub audio: Option<AudioBlock>,
}

/// A media playback session driven by host polling, with a background decoder.
///
/// Each open session decodes on its own worker thread. The reader is opened,
/// used and released on that thread, and runs ahead of presentation through a
/// bounded queue. Outputs stay on the creating thread: the host drives
/// presentation by calling [Player::poll] regularly there. A poll only waits for
/// the worker when the presentation queues need an item it has not decoded yet.
/// Seeking discards everything decoded before the seek. Closing, reopening,
/// reaching the end, failing and dropping the player all join the worker.
///
/// The player uses the selected audio output as its master clock while PCM
/// is playing. Otherwise it uses a monotonic clock. After draining the
/// presentation, the player releases its components. Use [Player::open] to
/// start a new session from [PlaybackState::Ended].
pub struct Player {
    registry: Registry,
    clock: Box<dyn Clock>,
    session: Option<Session>,
    state: PlaybackState,
    position: Duration,
    selected: Option<SelectedComponents>,
    info: Option<MediaInfo>,
    volume: f32,
    muted: bool,
    speed: f64,
    events: VecDeque<PlayerEvent>,
}

impl Player {
    /// Creates a closed player using a monotonic wall clock.
    pub fn new(registry: Registry) -> Self {
        Self::with_clock(registry, Box::new(MonotonicClock(Instant::now())))
    }

    /// Creates a closed player with a host-provided monotonic clock.
    pub fn with_clock(registry: Registry, clock: Box<dyn Clock>) -> Self {
        Self {
            registry,
            clock,
            session: None,
            state: PlaybackState::Closed,
            position: Duration::ZERO,
            selected: None,
            info: None,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            events: VecDeque::new(),
        }
    }

    /// Linear output gain in the inclusive range 0..=1, retained across opens.
    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Sets linear gain without changing mute. Rejects nonfinite/out-of-range values.
    /// Already submitted device audio (at most the configured lead) is unchanged.
    pub fn set_volume(&mut self, volume: f32) -> Result<()> {
        if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
            return Err(Error::InvalidData(
                "volume must be finite and in 0..=1".into(),
            ));
        }
        self.volume = volume;
        Ok(())
    }

    /// Whether newly submitted audio is silenced without changing the saved gain.
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Mutes newly submitted audio; already buffered device audio is unchanged.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Playback rate relative to the media timeline, retained across opens.
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Sets the playback rate within [SPEED_RANGE] and keeps the current position.
    ///
    /// Rejects nonfinite or out-of-range rates without changing the session.
    /// The wall clock and headless audio delivery scale immediately. With an
    /// audio device, PCM is resampled (pitch follows speed), and a rate change
    /// refills the device from the current position. An error
    /// from that refill fails and releases the session.
    pub fn set_speed(&mut self, speed: f64) -> Result<()> {
        if !speed.is_finite() || !SPEED_RANGE.contains(&speed) {
            return Err(Error::InvalidData(
                "speed must be finite and in 0.25..=4".into(),
            ));
        }
        if speed == self.speed {
            return Ok(());
        }
        self.speed = speed;
        if let Some(session) = &mut self.session {
            let playing = self.state == PlaybackState::Playing;
            let result = session.set_speed(speed, self.clock.now(), playing);
            self.position = self.finish_operation(result)?;
        }
        Ok(())
    }

    /// Returns the shared registry used for the next open.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Closes the previous session, negotiates components, and starts playback.
    ///
    /// The input is opened on the new session's decode worker thread; outputs
    /// are created on the calling thread. If closing an old output fails, its
    /// session is still released and the player is [PlaybackState::Closed].
    /// The new input is not opened in that call; the host can handle the
    /// error and call `open` again to retry.
    pub fn open(&mut self, path: impl AsRef<Path>) -> Result<MediaInfo> {
        self.close()?;
        let path = path.as_ref();
        let factories = self.registry.snapshot();
        let speed = self.speed;
        let result =
            DecodeWorker::spawn(factories.clone(), path.to_path_buf()).and_then(|mut worker| {
                let components = factories.open(path, &mut |candidate| worker.open(candidate))?;
                Session::new(components, worker, self.clock.now(), speed)
            });
        match result {
            Ok(session) => {
                let info = session.info;
                self.selected = Some(session.components.selected.clone());
                self.info = Some(info);
                self.session = Some(session);
                self.push_event(PlayerEvent::FileLoaded(info));
                self.set_state(PlaybackState::Playing);
                Ok(info)
            }
            Err(error) => {
                self.report(&error);
                self.set_state(PlaybackState::Failed);
                Err(error)
            }
        }
    }

    /// Returns the current playback state.
    pub fn state(&self) -> PlaybackState {
        self.state
    }

    /// Returns the position sampled by the latest operation.
    pub fn position(&self) -> Duration {
        self.position
    }

    /// Returns the selected components for the most recently opened input.
    pub fn selected(&self) -> Option<&SelectedComponents> {
        self.selected.as_ref()
    }

    /// Returns the selected tracks' formats and duration for the most recently
    /// opened input. It remains available after the end or a failure, until
    /// [Player::close] or the next [Player::open].
    pub fn media_info(&self) -> Option<MediaInfo> {
        self.info
    }

    /// Returns the presentation duration when the input reports one.
    pub fn duration(&self) -> Option<Duration> {
        self.info.and_then(|info| info.duration)
    }

    /// Removes and returns the oldest queued event.
    pub fn next_event(&mut self) -> Option<PlayerEvent> {
        self.events.pop_front()
    }

    /// Removes and yields every queued event, oldest first.
    pub fn drain_events(&mut self) -> impl Iterator<Item = PlayerEvent> + '_ {
        self.events.drain(..)
    }

    /// Takes decoded items from the worker, advances the clock, and presents the most recent due frame.
    pub fn poll(&mut self) -> Result<PollOutcome> {
        let mut video = None;
        let mut video_presented = false;
        let mut audio = None;
        if let Some(session) = &mut self.session {
            let result = session.poll(
                self.clock.now(),
                self.state == PlaybackState::Playing,
                if self.muted { 0.0 } else { self.volume },
            );
            let progress = self.finish_operation(result)?;
            self.position = progress.position;
            video = progress.video;
            video_presented = progress.video_presented;
            audio = progress.audio;
            if progress.ended {
                self.session = None;
                self.push_event(PlayerEvent::EndOfFile);
                self.set_state(PlaybackState::Ended);
            }
        }
        Ok(PollOutcome {
            state: self.state,
            position: self.position,
            video,
            video_presented,
            audio,
        })
    }

    /// Freezes playback until [Player::resume].
    pub fn pause(&mut self) -> Result<()> {
        if self.state == PlaybackState::Paused {
            return Ok(());
        }
        let now = self.clock.now();
        let result = self.active()?.pause(now);
        self.position = self.finish_operation(result)?;
        self.set_state(PlaybackState::Paused);
        Ok(())
    }

    /// Restarts paused playback from the frozen timestamp.
    pub fn resume(&mut self) -> Result<()> {
        if self.state == PlaybackState::Playing {
            return Ok(());
        }
        let now = self.clock.now();
        let result = self.active()?.resume(now);
        self.finish_operation(result)?;
        self.set_state(PlaybackState::Playing);
        Ok(())
    }

    /// Invalidates queued output and seeks to an absolute presentation timestamp.
    ///
    /// A known presentation duration bounds the seek position. The session
    /// preserves its running or paused state. The decode worker seeks the
    /// reader, and every item it decoded before the seek is discarded.
    pub fn seek(&mut self, position: Duration) -> Result<()> {
        let now = self.clock.now();
        let playing = self.state == PlaybackState::Playing;
        let result = self.active()?.seek(position, now, playing);
        self.position = self.finish_operation(result)?;
        self.push_event(PlayerEvent::SeekCompleted(self.position));
        Ok(())
    }

    /// Changes the presentation surface dimensions independently of playback time.
    ///
    /// Zero dimensions are rejected without changing the session. Once delegated
    /// to a renderer, any error (including [Error::Unsupported]) fails and releases
    /// the session; a renderer error does not guarantee that its state is unchanged.
    /// Reopen playback after handling such an error.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::InvalidData(
                "zero presentation width or height".into(),
            ));
        }
        let result = self
            .active()?
            .components
            .renderer
            .as_mut()
            .map_or(Ok(()), |renderer| renderer.resize(width, height));
        self.finish_operation(result)
    }

    /// Releases the active input and outputs and joins the decode worker.
    ///
    /// Even if an output's pause or flush fails, the session is released, the
    /// selection, media information and position are cleared, and the player is
    /// [PlaybackState::Closed]. An error reports failed output cleanup, not a
    /// retained active session.
    pub fn close(&mut self) -> Result<()> {
        let session = self.session.take();
        self.set_state(PlaybackState::Closed);
        self.selected = None;
        self.info = None;
        self.position = Duration::ZERO;
        let Some(mut session) = session else {
            return Ok(());
        };
        let result = session.release();
        if let Err(error) = &result {
            self.report(error);
        }
        result
    }

    fn active(&mut self) -> Result<&mut Session> {
        self.session
            .as_mut()
            .ok_or_else(|| Error::InvalidState("no active presentation".into()))
    }

    fn finish_operation<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.session = None;
            self.report(error);
            self.set_state(PlaybackState::Failed);
        }
        result
    }

    fn report(&mut self, error: &Error) {
        self.push_event(PlayerEvent::Error {
            kind: error.kind(),
            message: error.to_string(),
        });
    }

    fn set_state(&mut self, state: PlaybackState) {
        if self.state != state {
            self.state = state;
            self.push_event(PlayerEvent::StateChanged(state));
        }
    }

    fn push_event(&mut self, event: PlayerEvent) {
        if self.events.len() == EVENT_QUEUE_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

struct PendingAudio {
    block: AudioBlock,
    offset: usize,
}

#[derive(Default)]
struct DeviceClock {
    played: u64,
    submitted: u64,
    silence: Vec<f32>,
}

struct Progress {
    position: Duration,
    video: Option<VideoFrame>,
    video_presented: bool,
    audio: Option<AudioBlock>,
    ended: bool,
}

// Fields drop in declaration order: queued frames, then outputs (releasing
// device work), then the worker, which joins and drops the reader last.
struct Session {
    info: MediaInfo,
    video: VecDeque<VideoFrame>,
    audio: VecDeque<PendingAudio>,
    components: OpenedComponents,
    worker: DecodeWorker,
    speed: f64,
    resample_phase: f64,
    device: Option<DeviceClock>,
    origin: Duration,
    wall_origin: Duration,
    wall_position: Duration,
    position: Duration,
    last_video: Option<Duration>,
    audio_end: Duration,
    input_done: bool,
    renderer_pending: bool,
    gain_scratch: Vec<f32>,
}

impl Session {
    fn new(
        mut components: OpenedComponents,
        mut worker: DecodeWorker,
        now: Duration,
        speed: f64,
    ) -> Result<Self> {
        let info = components.info;
        worker.start()?;
        let device = if let Some(sink) = &mut components.sink {
            sink.resume()?;
            Some(DeviceClock::default())
        } else {
            None
        };
        Ok(Self {
            info,
            components,
            worker,
            speed,
            resample_phase: 0.0,
            device,
            video: VecDeque::new(),
            audio: VecDeque::new(),
            origin: Duration::ZERO,
            wall_origin: now,
            wall_position: Duration::ZERO,
            position: Duration::ZERO,
            last_video: None,
            audio_end: Duration::ZERO,
            input_done: false,
            renderer_pending: false,
            gain_scratch: Vec::new(),
        })
    }

    fn poll(&mut self, now: Duration, playing: bool, gain: f32) -> Result<Progress> {
        let mut video_presented = false;
        if let Some(renderer) = &mut self.components.renderer {
            renderer.pump()?;
            let pending = renderer.presentation_pending();
            video_presented = self.renderer_pending && !pending;
            self.renderer_pending = pending;
        }
        let mut video = None;
        let mut audio = None;
        if playing {
            let mut writes = POLL_WRITE_BUDGET;
            self.update_position(now)?;
            self.submit_audio(&mut writes, gain)?;
            self.take_due(&mut video, &mut audio);
            for _ in 0..POLL_READ_BUDGET {
                if self.input_done
                    || self.audio.len() == AUDIO_QUEUE_CAPACITY
                    || (self.video.len() == self.video_queue_capacity()
                        && !self.audio_needs_input())
                {
                    break;
                }
                match self.worker.next()? {
                    Some(frame) => self.enqueue(frame)?,
                    None => self.input_done = true,
                }
                self.submit_audio(&mut writes, gain)?;
                self.take_due(&mut video, &mut audio);
            }
            self.update_position(now)?;
            self.take_due(&mut video, &mut audio);
            if let (Some(renderer), Some(frame)) = (&mut self.components.renderer, &video) {
                renderer.present(frame)?;
                self.renderer_pending = renderer.presentation_pending();
                video_presented |= !self.renderer_pending;
                if self.components.renderer_owns_surfaces && matches!(frame.data, VideoData::Gpu(_))
                {
                    video = None;
                }
            }
        }
        if let Some(block) = &mut audio {
            for sample in &mut block.samples {
                *sample *= gain;
            }
        }
        let end_position = self.end_position();
        let ended = playing
            && self.input_done
            && !self.renderer_pending
            && self.video.is_empty()
            && self.audio.is_empty()
            && self.device.is_none()
            && self.position >= end_position;
        if ended {
            self.position = end_position;
        }
        Ok(Progress {
            position: self.position,
            video,
            video_presented,
            audio,
            ended,
        })
    }

    /// Flushes outputs before the session (and its worker) is dropped.
    fn release(&mut self) -> Result<()> {
        if let Some(sink) = &mut self.components.sink {
            sink.pause()?;
            sink.flush()?;
        }
        if let Some(renderer) = &mut self.components.renderer {
            renderer.flush()?;
        }
        Ok(())
    }

    /// Changes the rate, keeping the current position, and returns that position.
    fn set_speed(&mut self, speed: f64, now: Duration, playing: bool) -> Result<Duration> {
        if playing {
            self.update_position(now)?;
        }
        self.speed = speed;
        if self.device.is_some() {
            // Queued and submitted PCM was resampled for the previous rate.
            return self.seek(self.position, now, playing);
        }
        self.wall_origin = now;
        self.wall_position = self.position;
        Ok(self.position)
    }

    /// Linearly resamples interleaved PCM by the playback rate, keeping phase across blocks.
    fn resample(&mut self, block: &AudioBlock) -> Vec<f32> {
        let channels = usize::from(block.format.channels);
        let frames = block.frames();
        if frames == 0 {
            return Vec::new();
        }
        let mut output =
            Vec::with_capacity(((frames as f64 / self.speed).ceil() as usize + 1) * channels);
        let mut position = self.resample_phase;
        while position < frames as f64 {
            let index = position as usize;
            let fraction = (position - index as f64) as f32;
            let next = (index + 1).min(frames - 1);
            for channel in 0..channels {
                let current = block.samples[index * channels + channel];
                let following = block.samples[next * channels + channel];
                output.push(current + (following - current) * fraction);
            }
            position += self.speed;
        }
        self.resample_phase = position - frames as f64;
        output
    }

    fn end_position(&self) -> Duration {
        self.info
            .duration
            .unwrap_or_default()
            .max(self.audio_end)
            .max(self.last_video.unwrap_or_default())
            .max(self.origin)
    }

    fn video_queue_capacity(&self) -> usize {
        if self.components.renderer_owns_surfaces {
            DEVICE_VIDEO_QUEUE_CAPACITY
        } else {
            VIDEO_QUEUE_CAPACITY
        }
    }

    fn audio_needs_input(&self) -> bool {
        let (Some(device), Some(format)) = (&self.device, self.info.audio) else {
            return false;
        };
        device.submitted - device.played < audio_lead(format) && self.audio.is_empty()
    }

    fn enqueue(&mut self, frame: MediaFrame) -> Result<()> {
        match frame {
            MediaFrame::Video(frame) => {
                frame.validate()?;
                if self.info.video != Some(frame.format) {
                    return Err(Error::InvalidData("unexpected video format change".into()));
                }
                if self
                    .last_video
                    .is_some_and(|timestamp| frame.timestamp < timestamp)
                {
                    return Err(Error::InvalidData("video timestamp moved backward".into()));
                }
                // When audio needs more input, retain the earliest due frames
                // and the latest frame while reading through future video.
                if self.video.len() == self.video_queue_capacity() {
                    self.video.pop_back();
                }
                self.last_video = Some(frame.timestamp);
                self.video.push_back(frame);
            }
            MediaFrame::Audio(mut block) => {
                block.validate()?;
                if self.info.audio != Some(block.format) {
                    return Err(Error::InvalidData("unexpected audio format change".into()));
                }
                let end = block
                    .timestamp
                    .saturating_add(block.format.duration(block.frames() as u64));
                // Device audio is resampled so its frames follow the device clock.
                let to_device = if self.device.is_some() && self.speed != 1.0 {
                    block.samples = self.resample(&block);
                    1.0 / self.speed
                } else {
                    1.0
                };
                let offset = if block.timestamp < self.origin {
                    let trim = scale(self.origin - block.timestamp, to_device).as_nanos()
                        * u128::from(block.format.sample_rate);
                    trim.div_ceil(1_000_000_000).min(block.frames() as u128) as usize
                } else {
                    0
                };
                if offset < block.frames() {
                    self.audio_end = self.audio_end.max(end);
                    if self.device.is_none() && offset != 0 {
                        let mut block = block;
                        block
                            .samples
                            .drain(..offset * usize::from(block.format.channels));
                        block.timestamp = block
                            .timestamp
                            .saturating_add(block.format.duration(offset as u64));
                        self.audio.push_back(PendingAudio { block, offset: 0 });
                    } else {
                        self.audio.push_back(PendingAudio { block, offset });
                    }
                }
            }
        }
        Ok(())
    }

    fn take_due(&mut self, video: &mut Option<VideoFrame>, audio: &mut Option<AudioBlock>) {
        while self
            .video
            .front()
            .is_some_and(|frame| frame.timestamp <= self.position)
        {
            *video = self.video.pop_front();
        }
        if self.components.sink.is_none()
            && audio.is_none()
            && self
                .audio
                .front()
                .is_some_and(|pending| pending.block.timestamp <= self.position)
        {
            *audio = self.audio.pop_front().map(|pending| pending.block);
        }
    }

    fn update_position(&mut self, now: Duration) -> Result<()> {
        if let Some(device) = &mut self.device {
            let sink = self
                .components
                .sink
                .as_mut()
                .expect("audio device clock has a sink");
            let format = self.info.audio.expect("audio device clock has a format");
            device.played = sink
                .played_frames()?
                .min(device.submitted)
                .max(device.played);
            self.position = self
                .origin
                .saturating_add(scale(format.duration(device.played), self.speed));
            if self.input_done && self.audio.is_empty() && device.played == device.submitted {
                sink.pause()?;
                self.device = None;
                self.wall_origin = now;
                self.wall_position = self.position;
            }
        } else {
            self.position = self
                .wall_position
                .saturating_add(scale(now.saturating_sub(self.wall_origin), self.speed))
                .min(self.end_position());
        }
        Ok(())
    }

    fn submit_audio(&mut self, writes: &mut usize, gain: f32) -> Result<()> {
        let (Some(device), Some(sink), Some(format)) =
            (&mut self.device, &mut self.components.sink, self.info.audio)
        else {
            return Ok(());
        };
        let channels = usize::from(format.channels);
        let to_device = 1.0 / self.speed;
        while let Some(pending) = self.audio.front_mut() {
            let capacity = (audio_lead(format) - (device.submitted - device.played))
                .min((MAX_WRITE_SAMPLES / channels).max(1) as u64)
                as usize;
            if capacity == 0 || *writes == 0 {
                break;
            }
            let timestamp = pending.block.timestamp;
            let offset = pending.offset as u64;
            let target = if timestamp < self.origin {
                offset.saturating_sub(duration_frames(
                    scale(self.origin - timestamp, to_device),
                    format,
                ))
            } else {
                duration_frames(scale(timestamp - self.origin, to_device), format)
                    .saturating_add(offset)
            };
            // Resampled blocks may round a frame away from their nominal start.
            let target = if to_device != 1.0 && target.abs_diff(device.submitted) <= 2 {
                device.submitted
            } else {
                target
            };
            let silence = target.saturating_sub(device.submitted) != 0;
            let samples = if silence {
                let frames = (target - device.submitted).min(capacity as u64) as usize;
                device.silence.resize(frames * channels, 0.0);
                &device.silence
            } else {
                let skip = device
                    .submitted
                    .saturating_sub(target)
                    .min((pending.block.frames() - pending.offset) as u64);
                pending.offset += skip as usize;
                let end = pending.block.frames().min(pending.offset + capacity);
                &pending.block.samples[pending.offset * channels..end * channels]
            };
            if samples.is_empty() {
                self.audio.pop_front();
                continue;
            }
            *writes -= 1;
            self.gain_scratch.clear();
            self.gain_scratch
                .extend(samples.iter().map(|sample| sample * gain));
            let written = sink.write(&self.gain_scratch)?;
            if written > samples.len() / channels {
                return Err(Error::Backend(
                    "audio sink reported excess frames written".into(),
                ));
            }
            if written == 0 {
                break;
            }
            device.submitted = device
                .submitted
                .checked_add(written as u64)
                .ok_or_else(|| Error::Backend("audio output frame count overflow".into()))?;
            if !silence {
                pending.offset += written;
                if pending.offset == pending.block.frames() {
                    self.audio.pop_front();
                }
            }
        }
        Ok(())
    }

    fn pause(&mut self, now: Duration) -> Result<Duration> {
        if self.device.is_some() {
            self.components
                .sink
                .as_mut()
                .expect("audio device clock has a sink")
                .pause()?;
        }
        self.update_position(now)?;
        Ok(self.position)
    }

    fn resume(&mut self, now: Duration) -> Result<()> {
        if self.device.is_some() {
            self.components
                .sink
                .as_mut()
                .expect("audio device clock has a sink")
                .resume()?;
        } else {
            self.wall_position = self.position;
            self.wall_origin = now;
        }
        Ok(())
    }

    fn seek(&mut self, position: Duration, now: Duration, playing: bool) -> Result<Duration> {
        let position = self.info.duration.map_or(position, |end| position.min(end));
        if let Some(sink) = &mut self.components.sink {
            if playing && self.device.is_some() {
                sink.pause()?;
            }
            sink.flush()?;
        }
        if let Some(renderer) = &mut self.components.renderer {
            renderer.flush()?;
        }
        self.renderer_pending = false;
        self.video.clear();
        self.audio.clear();
        self.worker.seek(position)?;
        self.resample_phase = 0.0;
        self.device = self
            .components
            .sink
            .as_ref()
            .map(|_| DeviceClock::default());
        self.origin = position;
        self.position = position;
        self.wall_origin = now;
        self.wall_position = position;
        self.last_video = None;
        self.audio_end = position;
        self.input_done = false;
        if playing {
            self.resume(now)?;
        }
        Ok(position)
    }
}

/// Scales a duration by a rate factor, exactly when the factor is one.
fn scale(duration: Duration, factor: f64) -> Duration {
    if factor == 1.0 {
        return duration;
    }
    let nanos = (duration.as_nanos() as f64 * factor).round();
    Duration::from_nanos(if nanos >= u64::MAX as f64 {
        u64::MAX
    } else {
        nanos as u64
    })
}

fn audio_lead(format: AudioFormat) -> u64 {
    u64::from((format.sample_rate / 4).max(1))
}

fn duration_frames(duration: Duration, format: AudioFormat) -> u64 {
    let scaled = duration.as_nanos() * u128::from(format.sample_rate);
    ((scaled + 500_000_000) / 1_000_000_000).min(u128::from(u64::MAX)) as u64
}
