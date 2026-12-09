//! Public-API coverage for the decode worker, events and playback speed.
use playback_core::*;
use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 100,
    channels: 1,
};
const VIDEO: VideoFormat = VideoFormat {
    width: 1,
    height: 1,
    pixel_format: PixelFormat::Rgba8,
    matrix: ColorMatrix::Bt709,
    range: ColorRange::Full,
};
const CAPABILITIES: &[ReaderCapability] = &[ReaderCapability {
    extensions: &["timeline"],
    video: &[PixelFormat::Rgba8],
    audio: true,
}];

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn video(time: Duration) -> MediaFrame {
    MediaFrame::Video(VideoFrame {
        timestamp: time,
        format: VIDEO,
        data: VideoData::Cpu(vec![VideoPlane {
            width: 1,
            height: 1,
            stride: 4,
            bytes: vec![1, 2, 3, 255],
        }]),
    })
}

#[derive(Clone, Default)]
struct ManualClock(Rc<Cell<Duration>>);

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

impl ManualClock {
    fn set(&self, time: u64) {
        self.0.set(ms(time));
    }
}

/// Observations recorded by the reader from whichever thread runs it.
#[derive(Default)]
struct Trace {
    threads: Mutex<Vec<ThreadId>>,
    decoded: AtomicU64,
    seeks: Mutex<Vec<Duration>>,
    dropped: AtomicBool,
}

impl Trace {
    fn record(&self) {
        self.threads.lock().unwrap().push(thread::current().id());
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    /// Video every 10 ms until `end` (exclusive).
    Video { end: u64 },
    /// One malformed frame.
    Malformed,
    /// Panics on the first decode.
    Panic,
    /// One block of `frames` audio frames at 100 Hz.
    Audio { frames: usize },
}

struct TraceReader {
    info: MediaInfo,
    behavior: Behavior,
    cursor: u64,
    trace: Arc<Trace>,
}

impl Reader for TraceReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        self.trace.record();
        self.trace.decoded.fetch_add(1, Ordering::SeqCst);
        match self.behavior {
            Behavior::Video { end } => {
                if self.cursor >= end {
                    return Ok(None);
                }
                let frame = video(ms(self.cursor));
                self.cursor += 10;
                Ok(Some(frame))
            }
            Behavior::Malformed => Ok((self.cursor == 0).then(|| {
                self.cursor = 1;
                MediaFrame::Video(VideoFrame {
                    timestamp: Duration::ZERO,
                    format: VIDEO,
                    data: VideoData::Cpu(Vec::new()),
                })
            })),
            Behavior::Panic => panic!("reader panicked on purpose"),
            Behavior::Audio { frames } => Ok((self.cursor == 0).then(|| {
                self.cursor = 1;
                MediaFrame::Audio(AudioBlock {
                    timestamp: Duration::ZERO,
                    format: AUDIO,
                    samples: (0..frames).map(|index| index as f32 / 100.0).collect(),
                })
            })),
        }
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        self.trace.record();
        self.trace.seeks.lock().unwrap().push(position);
        self.cursor = (position.as_millis() as u64) / 10 * 10;
        if matches!(self.behavior, Behavior::Audio { .. }) {
            self.cursor = 0;
        }
        Ok(())
    }
}

impl Drop for TraceReader {
    fn drop(&mut self) {
        self.trace.record();
        self.trace.dropped.store(true, Ordering::SeqCst);
    }
}

struct TraceInput {
    behavior: Behavior,
    trace: Arc<Trace>,
}

impl ReaderFactory for TraceInput {
    fn id(&self) -> &str {
        "trace"
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        CAPABILITIES
    }

    fn open(&self, _path: &Path) -> Result<Box<dyn Reader>> {
        self.trace.record();
        let info = match self.behavior {
            Behavior::Video { end } => MediaInfo {
                video: Some(VIDEO),
                duration: Some(ms(end)),
                ..Default::default()
            },
            Behavior::Audio { frames } => MediaInfo {
                audio: Some(AUDIO),
                duration: Some(AUDIO.duration(frames as u64)),
                ..Default::default()
            },
            Behavior::Malformed | Behavior::Panic => MediaInfo {
                video: Some(VIDEO),
                duration: Some(ms(100)),
                ..Default::default()
            },
        };
        Ok(Box::new(TraceReader {
            info,
            behavior: self.behavior,
            cursor: 0,
            trace: self.trace.clone(),
        }))
    }
}

fn player(behavior: Behavior) -> (Player, ManualClock, Arc<Trace>) {
    let trace = Arc::new(Trace::default());
    let registry = Registry::new();
    registry.register_reader(Arc::new(TraceInput {
        behavior,
        trace: trace.clone(),
    }));
    let clock = ManualClock::default();
    let player = Player::with_clock(registry, Box::new(clock.clone()));
    (player, clock, trace)
}

/// Waits (bounded) until the worker has decoded at least `count` items.
fn wait_for_decoded(trace: &Trace, count: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let decoded = trace.decoded.load(Ordering::SeqCst);
        if decoded >= count || Instant::now() > deadline {
            return decoded;
        }
        thread::yield_now();
    }
}

#[test]
fn reader_opens_decodes_seeks_and_drops_on_one_worker_thread() -> Result<()> {
    let (mut player, clock, trace) = player(Behavior::Video { end: 1_000 });
    player.open("worker.timeline")?;
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(0));
    player.seek(ms(500))?;
    clock.set(20);
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(520));
    player.close()?;
    // Close joins the worker, so the reader is already released.
    assert!(trace.dropped.load(Ordering::SeqCst));
    assert_eq!(*trace.seeks.lock().unwrap(), [ms(500)]);

    let threads = trace.threads.lock().unwrap();
    let worker = threads[0];
    assert_ne!(worker, thread::current().id());
    assert!(threads.iter().all(|&id| id == worker));
    Ok(())
}

#[test]
fn decoding_runs_ahead_of_poll_within_a_bound() -> Result<()> {
    // An effectively endless input: the worker must stop at its queue bound.
    let (mut player, _clock, trace) = player(Behavior::Video { end: u64::MAX / 2 });
    player.open("ahead.timeline")?;
    // No poll yet: decoding happens on the worker, not in poll().
    let ahead = wait_for_decoded(&trace, 8);
    assert!(ahead >= 8, "worker did not decode ahead: {ahead}");
    // Wait until the worker stops, blocked on its full queue.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut settled = trace.decoded.load(Ordering::SeqCst);
    loop {
        thread::sleep(ms(25));
        let decoded = trace.decoded.load(Ordering::SeqCst);
        if decoded == settled || Instant::now() > deadline {
            break;
        }
        settled = decoded;
    }
    assert!(settled <= 64, "decode-ahead is unbounded: {settled}");
    // Dropping the player joins a worker blocked on its full queue.
    drop(player);
    assert!(trace.dropped.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn seek_discards_frames_decoded_ahead() -> Result<()> {
    let (mut player, _clock, trace) = player(Behavior::Video { end: 10_000 });
    player.open("seek.timeline")?;
    wait_for_decoded(&trace, 8);
    player.pause()?;
    player.seek(ms(5_000))?;
    player.resume()?;
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(5_000));
    assert_eq!(poll.video.unwrap().timestamp, ms(5_000));
    // Seeking backward after the end restarts decoding on the same worker.
    player.seek(ms(9_990))?;
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(9_990));
    player.seek(ms(30))?;
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(30));
    Ok(())
}

#[test]
fn events_report_load_state_seek_and_end_in_order() -> Result<()> {
    let (mut player, clock, _trace) = player(Behavior::Video { end: 100 });
    assert_eq!(player.next_event(), None);
    let info = player.open("events.timeline")?;
    assert_eq!(player.media_info(), Some(info));
    assert_eq!(player.duration(), Some(ms(100)));
    player.poll()?;
    player.pause()?;
    player.pause()?;
    player.seek(ms(40))?;
    player.resume()?;
    clock.set(1_000);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    // Media information outlives the ended session until close.
    assert_eq!(player.duration(), Some(ms(100)));
    assert_eq!(
        player.drain_events().collect::<Vec<_>>(),
        [
            PlayerEvent::FileLoaded(info),
            PlayerEvent::StateChanged(PlaybackState::Playing),
            PlayerEvent::StateChanged(PlaybackState::Paused),
            PlayerEvent::SeekCompleted(ms(40)),
            PlayerEvent::StateChanged(PlaybackState::Playing),
            PlayerEvent::EndOfFile,
            PlayerEvent::StateChanged(PlaybackState::Ended),
        ]
    );
    player.close()?;
    assert_eq!(player.media_info(), None);
    assert_eq!(
        player.next_event(),
        Some(PlayerEvent::StateChanged(PlaybackState::Closed))
    );
    assert_eq!(player.next_event(), None);
    Ok(())
}

#[test]
fn errors_are_queued_as_events_and_release_the_session() -> Result<()> {
    let (mut player, _clock, trace) = player(Behavior::Malformed);
    player.open("bad.timeline")?;
    assert!(matches!(player.poll(), Err(Error::InvalidData(_))));
    assert!(trace.dropped.load(Ordering::SeqCst));
    let events: Vec<_> = player.drain_events().collect();
    assert!(matches!(
        &events[2..],
        [
            PlayerEvent::Error {
                kind: ErrorKind::InvalidData,
                ..
            },
            PlayerEvent::StateChanged(PlaybackState::Failed),
        ]
    ));

    assert!(matches!(
        player.open("missing.unknown"),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        player.next_event(),
        Some(PlayerEvent::StateChanged(PlaybackState::Closed))
    ));
    assert!(matches!(
        player.next_event(),
        Some(PlayerEvent::Error {
            kind: ErrorKind::Unsupported,
            ..
        })
    ));
    assert_eq!(
        player.next_event(),
        Some(PlayerEvent::StateChanged(PlaybackState::Failed))
    );
    Ok(())
}

#[test]
fn a_panicking_reader_fails_the_session_without_unwinding_into_the_host() -> Result<()> {
    let (mut player, _clock, _trace) = player(Behavior::Panic);
    player.open("panic.timeline")?;
    assert!(matches!(player.poll(), Err(Error::Backend(_))));
    assert_eq!(player.state(), PlaybackState::Failed);
    Ok(())
}

#[test]
fn event_queue_is_bounded_and_keeps_the_newest_events() -> Result<()> {
    let (mut player, _clock, _trace) = player(Behavior::Video { end: 100 });
    player.open("bounded.timeline")?;
    for _ in 0..EVENT_QUEUE_CAPACITY {
        player.pause()?;
        player.resume()?;
    }
    player.seek(ms(10))?;
    let events: Vec<_> = player.drain_events().collect();
    assert_eq!(events.len(), EVENT_QUEUE_CAPACITY);
    assert_eq!(events.last(), Some(&PlayerEvent::SeekCompleted(ms(10))));
    assert!(!events.contains(&PlayerEvent::FileLoaded(player.media_info().unwrap())));
    Ok(())
}

#[test]
fn speed_scales_the_wall_clock_and_is_validated_and_retained() -> Result<()> {
    let (mut player, clock, _trace) = player(Behavior::Video { end: 1_000 });
    assert_eq!(player.speed(), 1.0);
    for invalid in [0.24, 4.01, 0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            player.set_speed(invalid),
            Err(Error::InvalidData(_))
        ));
    }
    assert_eq!(player.speed(), 1.0);
    player.set_speed(2.0)?;
    player.open("speed.timeline")?;
    clock.set(100);
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(200));
    assert_eq!(poll.video.unwrap().timestamp, ms(200));

    // Changing speed keeps the position and rebases the clock.
    player.set_speed(0.5)?;
    clock.set(300);
    assert_eq!(player.poll()?.position, ms(300));
    player.pause()?;
    player.set_speed(4.0)?;
    clock.set(900);
    assert_eq!(player.poll()?.position, ms(300));
    player.resume()?;
    clock.set(950);
    assert_eq!(player.poll()?.position, ms(500));
    player.open("speed.timeline")?;
    assert_eq!(player.speed(), 4.0);
    Ok(())
}

#[derive(Default)]
struct SinkState {
    submitted: Vec<f32>,
    played: u64,
}

struct Sink(Arc<Mutex<SinkState>>);

impl AudioSinkFactory for Sink {
    fn id(&self) -> &str {
        "sink"
    }

    fn supports(&self, format: &AudioFormat) -> bool {
        *format == AUDIO
    }

    fn create(&self, _format: &AudioFormat) -> Result<Box<dyn AudioSink>> {
        Ok(Box::new(Sink(self.0.clone())))
    }
}

impl AudioSink for Sink {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        self.0.lock().unwrap().submitted.extend_from_slice(samples);
        Ok(samples.len())
    }

    fn played_frames(&mut self) -> Result<u64> {
        let state = self.0.lock().unwrap();
        Ok(state.played.min(state.submitted.len() as u64))
    }

    fn pause(&mut self) -> Result<()> {
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.submitted.clear();
        state.played = 0;
        Ok(())
    }
}

#[test]
fn device_audio_is_resampled_and_its_clock_follows_speed() -> Result<()> {
    let (mut player, _clock, _trace) = player(Behavior::Audio { frames: 20 });
    let sink = Arc::new(Mutex::new(SinkState::default()));
    player
        .registry()
        .register_audio_sink(Arc::new(Sink(sink.clone())));
    player.set_speed(2.0)?;
    player.open("audio.timeline")?;
    player.poll()?;
    // Twenty frames at double speed become ten device frames.
    let submitted = sink.lock().unwrap().submitted.clone();
    assert_eq!(submitted.len(), 10);
    assert_eq!(submitted[..3], [0.0, 0.02, 0.04]);

    sink.lock().unwrap().played = 5;
    assert_eq!(player.poll()?.position, ms(100));

    // A rate change while playing refills the device from the current position.
    player.set_speed(1.0)?;
    assert_eq!(player.position(), ms(100));
    player.poll()?;
    assert_eq!(sink.lock().unwrap().submitted.len(), 10);
    sink.lock().unwrap().played = 10;
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(200));
    assert_eq!(poll.state, PlaybackState::Ended);
    Ok(())
}
