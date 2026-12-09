use crate::registry::OpenedComponents;
use crate::{
    AudioBlock, AudioFormat, Error, MediaFrame, MediaInfo, Registry, Result, SelectedComponents,
    VideoData, VideoFrame,
};
use std::{
    collections::VecDeque,
    path::Path,
    time::{Duration, Instant},
};

const VIDEO_QUEUE_CAPACITY: usize = 8;
const DEVICE_VIDEO_QUEUE_CAPACITY: usize = 3;
const AUDIO_QUEUE_CAPACITY: usize = 4;
const POLL_READ_BUDGET: usize = 32;
const POLL_WRITE_BUDGET: usize = 32;
const MAX_WRITE_SAMPLES: usize = 16_384;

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

/// A thread-affine media playback session driven by host polling.
///
/// The player uses the selected audio output as its master clock while PCM
/// is playing. Otherwise it uses a monotonic clock. The host drives all I/O
/// and presentation by calling [Player::poll] regularly on the creating thread.
/// After draining the presentation, the player releases its components.
/// Use [Player::open] to start a new session from [PlaybackState::Ended].
pub struct Player {
    registry: Registry,
    clock: Box<dyn Clock>,
    session: Option<Session>,
    state: PlaybackState,
    position: Duration,
    selected: Option<SelectedComponents>,
    volume: f32,
    muted: bool,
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
            volume: 1.0,
            muted: false,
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

    /// Returns the shared registry used for the next open.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Closes the previous session, negotiates components, and starts playback.
    ///
    /// If closing an old output fails, its session is still released and the
    /// player is [PlaybackState::Closed]. The new input is not opened in that
    /// call; the host can handle the error and call `open` again to retry.
    pub fn open(&mut self, path: impl AsRef<Path>) -> Result<MediaInfo> {
        self.close()?;
        let result = self
            .registry
            .snapshot()
            .open(path.as_ref())
            .and_then(|components| Session::new(components, self.clock.now()));
        match result {
            Ok(session) => {
                let info = session.info;
                self.selected = Some(session.components.selected.clone());
                self.session = Some(session);
                self.state = PlaybackState::Playing;
                Ok(info)
            }
            Err(error) => {
                self.state = PlaybackState::Failed;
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

    /// Reads more input, advances the clock, and presents the most recent due frame.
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
                self.state = PlaybackState::Ended;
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
        self.state = PlaybackState::Paused;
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
        self.state = PlaybackState::Playing;
        Ok(())
    }

    /// Invalidates queued output and seeks to an absolute presentation timestamp.
    ///
    /// A known presentation duration bounds the seek position. The session
    /// preserves its running or paused state.
    pub fn seek(&mut self, position: Duration) -> Result<()> {
        let now = self.clock.now();
        let playing = self.state == PlaybackState::Playing;
        let result = self.active()?.seek(position, now, playing);
        self.position = self.finish_operation(result)?;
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

    /// Releases the active input and outputs.
    ///
    /// Even if an output's pause or flush fails, the session is released, the
    /// selection and position are cleared, and the player is [PlaybackState::Closed].
    /// An error reports failed output cleanup, not a retained active session.
    pub fn close(&mut self) -> Result<()> {
        let session = self.session.take();
        self.state = PlaybackState::Closed;
        self.selected = None;
        self.position = Duration::ZERO;
        if let Some(mut session) = session {
            if let Some(sink) = &mut session.components.sink {
                sink.pause()?;
                sink.flush()?;
            }
            if let Some(renderer) = &mut session.components.renderer {
                renderer.flush()?;
            }
        }
        Ok(())
    }

    fn active(&mut self) -> Result<&mut Session> {
        self.session
            .as_mut()
            .ok_or_else(|| Error::InvalidState("no active presentation".into()))
    }

    fn finish_operation<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            self.session = None;
            self.state = PlaybackState::Failed;
        }
        result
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

struct Session {
    info: MediaInfo,
    video: VecDeque<VideoFrame>,
    audio: VecDeque<PendingAudio>,
    components: OpenedComponents,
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
    fn new(mut components: OpenedComponents, now: Duration) -> Result<Self> {
        let info = *components.input.info();
        let device = if let Some(sink) = &mut components.sink {
            sink.resume()?;
            Some(DeviceClock::default())
        } else {
            None
        };
        Ok(Self {
            info,
            components,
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
                match self.components.input.next()? {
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
            MediaFrame::Audio(block) => {
                block.validate()?;
                if self.info.audio != Some(block.format) {
                    return Err(Error::InvalidData("unexpected audio format change".into()));
                }
                let offset = if block.timestamp < self.origin {
                    let trim = (self.origin - block.timestamp).as_nanos()
                        * u128::from(block.format.sample_rate);
                    trim.div_ceil(1_000_000_000).min(block.frames() as u128) as usize
                } else {
                    0
                };
                if offset < block.frames() {
                    let end = block
                        .timestamp
                        .saturating_add(block.format.duration(block.frames() as u64));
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
            self.position = self.origin.saturating_add(format.duration(device.played));
            if self.input_done && self.audio.is_empty() && device.played == device.submitted {
                sink.pause()?;
                self.device = None;
                self.wall_origin = now;
                self.wall_position = self.position;
            }
        } else {
            self.position = self
                .wall_position
                .saturating_add(now.saturating_sub(self.wall_origin))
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
                offset.saturating_sub(duration_frames(self.origin - timestamp, format))
            } else {
                duration_frames(timestamp - self.origin, format).saturating_add(offset)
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
        self.components.input.seek(position)?;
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

fn audio_lead(format: AudioFormat) -> u64 {
    u64::from((format.sample_rate / 4).max(1))
}

fn duration_frames(duration: Duration, format: AudioFormat) -> u64 {
    let scaled = duration.as_nanos() * u128::from(format.sample_rate);
    ((scaled + 500_000_000) / 1_000_000_000).min(u128::from(u64::MAX)) as u64
}
