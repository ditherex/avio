use playback_core::*;
use std::{
    cell::Cell,
    collections::VecDeque,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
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
    extensions: &["timeline", "toml"],
    video: &[PixelFormat::Rgba8],
    audio: true,
}];

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn video(time: u64) -> MediaFrame {
    MediaFrame::Video(VideoFrame {
        timestamp: ms(time),
        format: VIDEO,
        data: VideoData::Cpu(vec![VideoPlane {
            width: 1,
            height: 1,
            stride: 4,
            bytes: vec![41, 57, 73, 255],
        }]),
    })
}

fn audio(time: u64, samples: impl IntoIterator<Item = f32>) -> MediaFrame {
    MediaFrame::Audio(AudioBlock {
        timestamp: ms(time),
        format: AUDIO,
        samples: samples.into_iter().collect(),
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

struct Frames {
    info: MediaInfo,
    frames: VecDeque<MediaFrame>,
    seek_frames: Vec<MediaFrame>,
}

impl Reader for Frames {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        Ok(self.frames.pop_front())
    }

    fn seek(&mut self, _position: Duration) -> Result<()> {
        self.frames = self.seek_frames.clone().into();
        Ok(())
    }
}

struct Input {
    id: &'static str,
    priority: i32,
    info: MediaInfo,
    frames: Vec<MediaFrame>,
    seek_frames: Vec<MediaFrame>,
}

impl ReaderFactory for Input {
    fn id(&self) -> &str {
        self.id
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        CAPABILITIES
    }

    fn open(&self, _path: &Path) -> Result<Box<dyn Reader>> {
        Ok(Box::new(Frames {
            info: self.info,
            frames: self.frames.clone().into(),
            seek_frames: self.seek_frames.clone(),
        }))
    }
}

fn video_input(id: &'static str, priority: i32) -> Input {
    Input {
        id,
        priority,
        info: MediaInfo {
            video: Some(VIDEO),
            duration: Some(ms(300)),
            ..Default::default()
        },
        frames: vec![video(0), video(100), video(200)],
        seek_frames: vec![video(100), video(200)],
    }
}

#[test]
fn video_clock_pause_seek_and_terminal_lifetime() -> Result<()> {
    let registry = Registry::new();
    let selected_factory = Arc::new(video_input("alpha", 5));
    let retained = Arc::downgrade(&selected_factory);
    registry.register_reader(Arc::new(video_input("zulu", 5)));
    registry.register_reader(Arc::new(video_input("low", 4)));
    registry.register_reader(selected_factory);

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry.clone(), Box::new(clock.clone()));
    assert_eq!(player.open("fake.TIMELINE")?.video, Some(VIDEO));
    assert_eq!(player.selected().unwrap().reader.as_deref(), Some("alpha"));
    assert!(registry.remove("alpha"));
    assert!(retained.upgrade().is_some());
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(0));

    clock.set(150);
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(150));
    assert_eq!(poll.video.unwrap().timestamp, ms(100));

    player.pause()?;
    clock.set(800);
    assert_eq!(player.poll()?.position, ms(150));
    player.seek(ms(125))?;
    let poll = player.poll()?;
    assert_eq!(poll.state, PlaybackState::Paused);
    assert_eq!(poll.position, ms(125));
    assert!(poll.video.is_none());

    player.resume()?;
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(100));
    clock.set(970);
    assert_eq!(player.poll()?.position, ms(295));
    clock.set(1_500);
    let poll = player.poll()?;
    assert_eq!(poll.state, PlaybackState::Ended);
    assert_eq!(poll.position, ms(300));
    assert!(retained.upgrade().is_none());
    assert!(matches!(player.seek(ms(0)), Err(Error::InvalidState(_))));
    assert!(matches!(player.resume(), Err(Error::InvalidState(_))));

    player.open("fake.timeline")?;
    assert_eq!(player.selected().unwrap().reader.as_deref(), Some("zulu"));
    Ok(())
}

#[derive(Default)]
struct Samples {
    submitted: Vec<f32>,
    played: u64,
    paused: bool,
    flushes: u32,
    dropped: bool,
}

impl Samples {
    fn advance(&mut self, frames: u64) {
        if !self.paused {
            self.played = (self.played + frames).min(self.submitted.len() as u64);
        }
    }
}

struct Sound(Arc<Mutex<Samples>>);

impl AudioSinkFactory for Sound {
    fn id(&self) -> &str {
        "sample-clock"
    }

    fn supports(&self, format: &AudioFormat) -> bool {
        *format == AUDIO
    }

    fn create(&self, _format: &AudioFormat) -> Result<Box<dyn AudioSink>> {
        self.0.lock().unwrap().paused = true;
        Ok(Box::new(Sound(self.0.clone())))
    }
}

impl AudioSink for Sound {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        let accepted = samples.len().min(3);
        self.0
            .lock()
            .unwrap()
            .submitted
            .extend_from_slice(&samples[..accepted]);
        Ok(accepted)
    }

    fn played_frames(&mut self) -> Result<u64> {
        Ok(self.0.lock().unwrap().played)
    }

    fn pause(&mut self) -> Result<()> {
        self.0.lock().unwrap().paused = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.0.lock().unwrap().paused = false;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.submitted.clear();
        state.played = 0;
        state.flushes += 1;
        Ok(())
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.0.lock().unwrap().dropped = true;
    }
}

#[derive(Default)]
struct ScreenState {
    presentations: Vec<Duration>,
    size: Option<(u32, u32)>,
    pumps: u32,
    flushes: u32,
}

struct Screen(Arc<Mutex<ScreenState>>);

impl RendererFactory for Screen {
    fn id(&self) -> &str {
        "screen"
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        *format == VIDEO
    }

    fn create(&self, _format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        Ok(Box::new(Screen(self.0.clone())))
    }
}

impl Renderer for Screen {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        self.0.lock().unwrap().presentations.push(frame.timestamp);
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.0.lock().unwrap().size = Some((width, height));
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.0.lock().unwrap().flushes += 1;
        Ok(())
    }

    fn pump(&mut self) -> Result<()> {
        self.0.lock().unwrap().pumps += 1;
        Ok(())
    }
}

#[test]
fn audio_device_masters_video_and_drains_after_seek() -> Result<()> {
    let registry = Registry::new();
    let samples = Arc::new(Mutex::new(Samples::default()));
    let screen = Arc::new(Mutex::new(ScreenState::default()));
    registry.register_audio_sink(Arc::new(Sound(samples.clone())));
    registry.register_renderer(Arc::new(Screen(screen.clone())));
    let mut frames = vec![video(0)];
    // Force the player to bound its video queue while reading to the first audio block.
    frames.extend((1..=15).map(|index| video(index * 10)));
    frames.push(audio(0, [0.5; 50]));
    registry.register_reader(Arc::new(Input {
        id: "av",
        priority: 0,
        info: MediaInfo {
            audio: Some(AUDIO),
            video: Some(VIDEO),
            duration: Some(ms(500)),
        },
        frames,
        seek_frames: vec![
            video(370),
            audio(350, (0..10).map(|i| i as f32 / 10.0)),
            video(420),
        ],
    }));

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    player.open("fake.timeline")?;
    assert_eq!(
        player.selected().unwrap().audio_sink.as_deref(),
        Some("sample-clock")
    );
    assert_eq!(
        player.selected().unwrap().renderer.as_deref(),
        Some("screen")
    );
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(0));
    assert_eq!(samples.lock().unwrap().submitted.len(), 25);

    clock.set(5_000);
    assert_eq!(player.poll()?.position, ms(0));
    samples.lock().unwrap().advance(5);
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(50));
    assert_eq!(poll.video.unwrap().timestamp, ms(50));
    assert!(poll.audio.is_none());
    assert_eq!(samples.lock().unwrap().submitted.len(), 30);

    player.pause()?;
    samples.lock().unwrap().advance(10);
    assert_eq!(player.poll()?.position, ms(50));
    player.seek(ms(375))?;
    player.resize(320, 240)?;
    assert_eq!(player.position(), ms(375));
    assert_eq!(samples.lock().unwrap().flushes, 1);
    assert!(samples.lock().unwrap().submitted.is_empty());
    assert_eq!(screen.lock().unwrap().flushes, 1);
    assert_eq!(screen.lock().unwrap().size, Some((320, 240)));

    player.resume()?;
    let poll = player.poll()?;
    assert_eq!(poll.video.unwrap().timestamp, ms(370));
    assert_eq!(poll.position, ms(375));
    assert_eq!(
        samples.lock().unwrap().submitted,
        [0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9]
    );
    samples.lock().unwrap().advance(7);
    let poll = player.poll()?;
    assert_eq!(poll.video.unwrap().timestamp, ms(420));
    assert_eq!(poll.position, ms(445));
    assert_eq!(poll.state, PlaybackState::Playing);
    assert!(samples.lock().unwrap().paused);
    assert!(!samples.lock().unwrap().dropped);

    clock.set(5_055);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    assert!(samples.lock().unwrap().dropped);
    assert_eq!(
        screen.lock().unwrap().presentations,
        [ms(0), ms(50), ms(370), ms(420)]
    );
    assert!(screen.lock().unwrap().pumps >= 6);
    Ok(())
}

#[test]
fn malformed_frame_releases_the_active_session() -> Result<()> {
    let registry = Registry::new();
    let factory = Arc::new(Input {
        frames: vec![MediaFrame::Video(VideoFrame {
            timestamp: Duration::ZERO,
            format: VIDEO,
            data: VideoData::Cpu(Vec::new()),
        })],
        ..video_input("malformed", 0)
    });
    let retained = Arc::downgrade(&factory);
    registry.register_reader(factory);
    let mut player = Player::new(registry.clone());
    player.open("fake.timeline")?;
    registry.remove("malformed");
    assert!(matches!(player.poll(), Err(Error::InvalidData(_))));
    assert_eq!(player.state(), PlaybackState::Failed);
    assert!(retained.upgrade().is_none());
    player.close()?;
    assert_eq!(player.state(), PlaybackState::Closed);
    Ok(())
}

struct TestContainer;

impl DemuxerFactory for TestContainer {
    fn id(&self) -> &str {
        "container"
    }

    fn priority(&self) -> i32 {
        20
    }

    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .is_some_and(|extension| extension == "toml")
    }

    fn open(&self, _path: &Path, mut source: Box<dyn Source>) -> Result<Box<dyn Demuxer>> {
        let mut header = [0; 9];
        source.read_exact(&mut header)?;
        if &header != b"[package]" {
            return Err(Error::Unsupported("test container signature".into()));
        }
        Ok(Box::new(TestPackets {
            tracks: [Track {
                id: 7,
                codec: "test-audio".into(),
                format: TrackFormat::Audio(AUDIO),
                codec_config: vec![2],
            }],
            remaining: true,
        }))
    }
}

struct TestPackets {
    tracks: [Track; 1],
    remaining: bool,
}

impl Demuxer for TestPackets {
    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn duration(&self) -> Option<Duration> {
        Some(ms(30))
    }

    fn next(&mut self) -> Result<Option<Packet>> {
        Ok(std::mem::take(&mut self.remaining).then_some(Packet {
            track_id: 7,
            timestamp: ms(0),
            decode_timestamp: None,
            keyframe: true,
            bytes: vec![2, 4],
        }))
    }

    fn seek(&mut self, _position: Duration) -> Result<()> {
        self.remaining = true;
        Ok(())
    }
}

struct TestCodec;
struct TestDecoder(Option<u8>);

impl DecoderFactory for TestCodec {
    fn id(&self) -> &str {
        "codec"
    }

    fn supports(&self, track: &Track) -> bool {
        track.codec == "test-audio" && track.format == TrackFormat::Audio(AUDIO)
    }

    fn create(&self, track: &Track) -> Result<Box<dyn Decoder>> {
        Ok(Box::new(TestDecoder(track.codec_config.first().copied())))
    }
}

impl Decoder for TestDecoder {
    fn decode(&mut self, packet: Packet) -> Result<Vec<MediaFrame>> {
        assert_eq!(packet.track_id, 7);
        let scale = f32::from(self.0.unwrap()) / 16.0;
        Ok(vec![audio(
            0,
            packet
                .bytes
                .into_iter()
                .map(|value| f32::from(value) * scale),
        )])
    }

    fn drain(&mut self) -> Result<Vec<MediaFrame>> {
        Ok(vec![audio(20, [0.75])])
    }
}

impl EncoderFactory for TestCodec {
    fn id(&self) -> &str {
        "codec"
    }

    fn supports(&self, format: &TrackFormat, codec: &str) -> bool {
        *format == TrackFormat::Audio(AUDIO) && codec == "test-audio"
    }

    fn create(&self, _format: &TrackFormat, _codec: &str) -> Result<Box<dyn Encoder>> {
        Ok(Box::new(TestCodec))
    }
}

impl Encoder for TestCodec {
    fn encode(&mut self, frame: MediaFrame) -> Result<Vec<Packet>> {
        let MediaFrame::Audio(block) = frame else {
            return Err(Error::InvalidData("expected audio".into()));
        };
        Ok(vec![Packet {
            track_id: 7,
            timestamp: block.timestamp,
            decode_timestamp: None,
            keyframe: true,
            bytes: block
                .samples
                .into_iter()
                .map(|value| (value * 16.0) as u8)
                .collect(),
        }])
    }
}

struct HalfAmplitude;

impl FilterFactory for HalfAmplitude {
    fn id(&self) -> &str {
        "half-amplitude"
    }

    fn supports(&self, format: &TrackFormat) -> bool {
        *format == TrackFormat::Audio(AUDIO)
    }

    fn create(&self, _format: &TrackFormat) -> Result<Box<dyn Filter>> {
        Ok(Box::new(HalfAmplitude))
    }
}

impl Filter for HalfAmplitude {
    fn process(&mut self, mut frame: MediaFrame) -> Result<Option<MediaFrame>> {
        let MediaFrame::Audio(block) = &mut frame else {
            return Err(Error::InvalidData("expected audio".into()));
        };
        for sample in &mut block.samples {
            *sample *= 0.5;
        }
        Ok(Some(frame))
    }
}

#[test]
fn standalone_components_dispatch_through_public_api() -> Result<()> {
    let registry = Registry::new();
    registry.register_reader(Arc::new(video_input("combined", 10)));
    registry.register_demuxer(Arc::new(TestContainer));
    registry.register_decoder(Arc::new(TestCodec));
    registry.register_encoder(Arc::new(TestCodec));
    registry.register_filter(Arc::new(HalfAmplitude));

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry.clone(), Box::new(clock.clone()));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    player.open(&path)?;
    let selection = player.selected().unwrap();
    assert_eq!(selection.reader, None);
    assert_eq!(selection.demuxer.as_deref(), Some("container"));
    assert_eq!(selection.audio_decoder.as_deref(), Some("codec"));

    let first = player.poll()?.audio.unwrap();
    assert_eq!(first.samples, [0.25, 0.5]);
    let format = TrackFormat::Audio(AUDIO);
    let (filter_id, mut filter) = registry.create_filter(&format)?;
    assert_eq!(filter_id, "half-amplitude");
    let filtered = filter.process(MediaFrame::Audio(first))?.unwrap();
    let (encoder_id, mut encoder) = registry.create_encoder(&format, "test-audio")?;
    assert_eq!(encoder_id, "codec");
    assert_eq!(encoder.encode(filtered)?[0].bytes, [2, 4]);

    assert!(registry.remove("codec"));
    assert!(!registry.remove("codec"));
    assert!(matches!(
        registry.create_encoder(&format, "test-audio"),
        Err(Error::Unsupported(_))
    ));
    clock.set(21);
    let poll = player.poll()?;
    assert_eq!(poll.audio.unwrap().samples, [0.75]);
    assert_eq!(poll.state, PlaybackState::Playing);
    clock.set(35);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    player.open(&path)?;
    assert_eq!(
        player.selected().unwrap().reader.as_deref(),
        Some("combined")
    );
    Ok(())
}

#[derive(Debug)]
struct SharedToken(u32);

impl GpuResource for SharedToken {
    fn device_id(&self) -> &str {
        "shared-test-device"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

struct SharedDeviceReader {
    info: MediaInfo,
    frames: VecDeque<MediaFrame>,
}

impl Reader for SharedDeviceReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        Ok(self.frames.pop_front())
    }

    fn seek(&mut self, _position: Duration) -> Result<()> {
        Ok(())
    }
}

struct SharedDeviceInput {
    allow_shared: bool,
}

impl ReaderFactory for SharedDeviceInput {
    fn id(&self) -> &str {
        "shared-input"
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        CAPABILITIES
    }

    fn open(&self, _path: &Path) -> Result<Box<dyn Reader>> {
        Ok(Box::new(SharedDeviceReader {
            info: MediaInfo {
                video: Some(VIDEO),
                audio: None,
                duration: Some(ms(20)),
            },
            frames: VecDeque::from([video(0)]),
        }))
    }

    fn supports_device_decode(&self) -> bool {
        true
    }

    fn open_with_decode_device(
        &self,
        _path: &Path,
        device: &DecodeDevice,
    ) -> Result<Box<dyn Reader>> {
        if !self.allow_shared {
            return Err(Error::Unsupported("shared device unavailable".into()));
        }
        let token = device
            .downcast_ref::<SharedToken>()
            .ok_or_else(|| Error::Unsupported("unexpected device token".into()))?;
        assert_eq!(token.0, 7);
        let gpu_frame = MediaFrame::Video(VideoFrame {
            timestamp: ms(0),
            format: VIDEO,
            data: VideoData::Gpu(Arc::new(SharedToken(99))),
        });
        Ok(Box::new(SharedDeviceReader {
            info: MediaInfo {
                video: Some(VIDEO),
                audio: None,
                duration: Some(ms(20)),
            },
            frames: VecDeque::from([gpu_frame]),
        }))
    }
}

struct CountingRenderer {
    presented: Arc<Mutex<usize>>,
}

impl Renderer for CountingRenderer {
    fn present(&mut self, _frame: &VideoFrame) -> Result<()> {
        *self.presented.lock().unwrap() += 1;
        Ok(())
    }

    fn resize(&mut self, _width: u32, _height: u32) -> Result<()> {
        Ok(())
    }
}

struct SharedDeviceRendererFactory {
    presented: Arc<Mutex<usize>>,
}

impl RendererFactory for SharedDeviceRendererFactory {
    fn id(&self) -> &str {
        "shared-renderer"
    }

    fn supports(&self, _format: &VideoFormat) -> bool {
        true
    }

    fn create(&self, _format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        Ok(Box::new(CountingRenderer {
            presented: self.presented.clone(),
        }))
    }

    fn decode_device(&self) -> Result<Option<Arc<DecodeDevice>>> {
        Ok(Some(Arc::new(SharedToken(7))))
    }

    fn create_with_decode_device(
        &self,
        _format: &VideoFormat,
        device: &DecodeDevice,
    ) -> Result<Box<dyn Renderer>> {
        let token = device
            .downcast_ref::<SharedToken>()
            .ok_or_else(|| Error::Unsupported("unexpected device token".into()))?;
        assert_eq!(token.0, 7);
        Ok(Box::new(CountingRenderer {
            presented: self.presented.clone(),
        }))
    }
}

#[test]
fn shared_device_negotiates_gpu_frames_and_sets_presented() -> Result<()> {
    let presented = Arc::new(Mutex::new(0));
    let registry = Registry::new();
    registry.register_reader(Arc::new(SharedDeviceInput { allow_shared: true }));
    registry.register_renderer(Arc::new(SharedDeviceRendererFactory {
        presented: presented.clone(),
    }));

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    player.open(&path)?;
    assert!(player.selected().unwrap().shared_video_device);

    let first = player.poll()?;
    assert!(first.video_presented);
    assert!(first.video.is_none());
    assert_eq!(*presented.lock().unwrap(), 1);

    clock.set(25);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    Ok(())
}

#[test]
fn shared_device_falls_back_to_cpu_when_unsupported() -> Result<()> {
    let presented = Arc::new(Mutex::new(0));
    let registry = Registry::new();
    registry.register_reader(Arc::new(SharedDeviceInput {
        allow_shared: false,
    }));
    registry.register_renderer(Arc::new(SharedDeviceRendererFactory {
        presented: presented.clone(),
    }));

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    player.open(&path)?;
    assert!(!player.selected().unwrap().shared_video_device);

    let first = player.poll()?;
    assert!(first.video_presented);
    assert!(first.video.is_some());
    assert_eq!(*presented.lock().unwrap(), 1);
    Ok(())
}

#[test]
fn audio_device_plays_frames_after_backward_seek() -> Result<()> {
    let registry = Registry::new();
    let samples = Arc::new(Mutex::new(Samples::default()));
    let screen = Arc::new(Mutex::new(ScreenState::default()));
    registry.register_audio_sink(Arc::new(Sound(samples.clone())));
    registry.register_renderer(Arc::new(Screen(screen.clone())));
    registry.register_reader(Arc::new(Input {
        id: "av-backward",
        priority: 0,
        info: MediaInfo {
            audio: Some(AUDIO),
            video: Some(VIDEO),
            duration: Some(ms(300)),
        },
        frames: vec![video(0), audio(0, [0.25; 30]), video(200)],
        seek_frames: vec![
            video(40),
            audio(40, (0..10).map(|i| (i + 1) as f32 / 10.0)),
            video(100),
        ],
    }));

    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    player.open("fake.timeline")?;
    assert_eq!(player.poll()?.video.unwrap().timestamp, ms(0));

    // Advance forward to 200ms before seeking backward to 50ms.
    samples.lock().unwrap().advance(20);
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(200));
    assert_eq!(poll.video.unwrap().timestamp, ms(200));

    player.seek(ms(50))?;
    assert_eq!(player.position(), ms(50));
    assert_eq!(samples.lock().unwrap().flushes, 1);
    assert!(samples.lock().unwrap().submitted.is_empty());

    // Post-seek audio and video at timestamps earlier than 200ms must play, not be dropped.
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(50));
    assert_eq!(poll.video.unwrap().timestamp, ms(40));
    assert_eq!(
        samples.lock().unwrap().submitted,
        [0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]
    );

    samples.lock().unwrap().advance(9);
    let poll = player.poll()?;
    assert_eq!(poll.position, ms(140));
    assert_eq!(poll.video.unwrap().timestamp, ms(100));
    assert_eq!(poll.state, PlaybackState::Playing);

    clock.set(160);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    Ok(())
}

#[derive(Default)]
struct DeferredState {
    fail_flush: bool,
    pending: bool,
    ready: bool,
    fail: bool,
    attempts: usize,
    flushes: usize,
}

struct DeferredScreen(Arc<Mutex<DeferredState>>);

impl RendererFactory for DeferredScreen {
    fn id(&self) -> &str {
        "deferred"
    }
    fn supports(&self, _format: &VideoFormat) -> bool {
        true
    }
    fn create(&self, _format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        Ok(Box::new(Self(self.0.clone())))
    }
}

impl Renderer for DeferredScreen {
    fn presentation_pending(&self) -> bool {
        self.0.lock().unwrap().pending
    }
    fn present(&mut self, _frame: &VideoFrame) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.attempts += 1;
        state.pending = !state.ready;
        Ok(())
    }
    fn resize(&mut self, _width: u32, _height: u32) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.ready {
            state.pending = false;
        }
        Ok(())
    }
    fn pump(&mut self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.fail {
            return Err(Error::Backend("surface lost".into()));
        }
        if state.ready {
            state.pending = false;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.pending = false;
        state.flushes += 1;
        if state.fail_flush {
            return Err(Error::Backend("surface lost during flush".into()));
        }
        Ok(())
    }
}

fn deferred_player() -> Result<(Player, ManualClock, Arc<Mutex<DeferredState>>)> {
    let registry = Registry::new();
    let state = Arc::new(Mutex::new(DeferredState::default()));
    registry.register_reader(Arc::new(video_input("input", 0)));
    registry.register_renderer(Arc::new(DeferredScreen(state.clone())));
    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    player.open("fake.timeline")?;
    Ok((player, clock, state))
}

#[test]
fn deferred_final_frame_is_not_counted_or_released_before_drain() -> Result<()> {
    let (mut player, clock, state) = deferred_player()?;
    assert!(!player.poll()?.video_presented);
    clock.set(300);
    let last = player.poll()?;
    assert!(!last.video_presented);
    assert_eq!(last.state, PlaybackState::Playing);
    for _ in 0..10 {
        let waiting = player.poll()?;
        assert_eq!(waiting.state, PlaybackState::Playing);
        assert!(!waiting.video_presented);
    }
    assert_eq!(state.lock().unwrap().attempts, 2);
    state.lock().unwrap().ready = true;
    let drained = player.poll()?;
    assert!(drained.video_presented);
    assert_eq!(drained.state, PlaybackState::Ended);
    assert!(!player.poll()?.video_presented);
    Ok(())
}

#[test]
fn deferred_completion_while_paused_is_reported_once_after_resize() -> Result<()> {
    let (mut player, _, state) = deferred_player()?;
    assert!(!player.poll()?.video_presented);
    player.pause()?;
    state.lock().unwrap().ready = true;
    player.resize(200, 100)?;
    let completed = player.poll()?;
    assert_eq!(completed.state, PlaybackState::Paused);
    assert!(completed.video_presented);
    assert!(!player.poll()?.video_presented);
    Ok(())
}

#[test]
fn seek_cancels_deferred_completion_and_errors_release_session() -> Result<()> {
    let (mut player, _, state) = deferred_player()?;
    assert!(!player.poll()?.video_presented);
    player.pause()?;
    player.seek(ms(100))?;
    assert_eq!(state.lock().unwrap().flushes, 1);
    state.lock().unwrap().ready = true;
    assert!(!player.poll()?.video_presented);
    state.lock().unwrap().fail = true;
    assert!(matches!(player.poll(), Err(Error::Backend(_))));
    assert_eq!(player.state(), PlaybackState::Failed);
    Ok(())
}

#[test]
fn failed_replacement_cleanup_releases_old_session_and_allows_retry() -> Result<()> {
    let (mut player, _, state) = deferred_player()?;
    player.poll()?;
    assert_eq!(Arc::strong_count(&state), 3); // Host, factory, active renderer.
    state.lock().unwrap().fail_flush = true;
    assert!(matches!(
        player.open("fake.timeline"),
        Err(Error::Backend(_))
    ));
    assert_eq!(player.state(), PlaybackState::Closed);
    assert!(player.selected().is_none());
    assert_eq!(player.position(), Duration::ZERO);
    assert_eq!(Arc::strong_count(&state), 2); // Old renderer was dropped on error.
    // The failed flush does not recur: no old output remains to clean up.
    player.open("fake.timeline")?;
    assert_eq!(player.state(), PlaybackState::Playing);
    state.lock().unwrap().fail_flush = false;
    player.close()?;
    Ok(())
}

#[test]
fn gain_mute_validation_seek_and_reopen_use_original_pcm() -> Result<()> {
    let registry = Registry::new();
    registry.register_reader(Arc::new(Input {
        id: "gain-test",
        priority: 1,
        info: MediaInfo {
            audio: Some(AUDIO),
            duration: Some(ms(100)),
            ..Default::default()
        },
        frames: vec![audio(0, [0.8, -0.4])],
        seek_frames: vec![audio(0, [0.8, -0.4])],
    }));
    let clock = ManualClock::default();
    let mut player = Player::with_clock(registry, Box::new(clock.clone()));
    assert_eq!(player.volume(), 1.0);
    for invalid in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
        assert!(player.set_volume(invalid).is_err());
        assert_eq!(player.volume(), 1.0);
    }
    player.set_volume(0.5)?;
    player.open("gain.timeline")?;
    assert_eq!(player.poll()?.audio.unwrap().samples, [0.4, -0.2]);
    player.pause()?;
    player.set_muted(true);
    player.seek(Duration::ZERO)?;
    assert_eq!(player.state(), PlaybackState::Paused);
    player.resume()?;
    assert_eq!(player.poll()?.audio.unwrap().samples, [0.0, -0.0]);
    player.set_muted(false);
    player.open("gain.timeline")?;
    assert_eq!(player.volume(), 0.5);
    assert!(!player.muted());
    assert_eq!(player.poll()?.audio.unwrap().samples, [0.4, -0.2]);
    clock.set(100);
    assert_eq!(player.poll()?.state, PlaybackState::Ended);
    player.open("gain.timeline")?;
    assert_eq!(player.poll()?.audio.unwrap().samples, [0.4, -0.2]);
    player.close()?;
    Ok(())
}

#[test]
fn gain_is_applied_once_to_partial_sink_writes_and_mute_survives_open() -> Result<()> {
    let registry = Registry::new();
    registry.register_reader(Arc::new(Input {
        id: "gain-sink",
        priority: 1,
        info: MediaInfo {
            audio: Some(AUDIO),
            duration: Some(ms(100)),
            ..Default::default()
        },
        frames: vec![audio(0, [0.8; 10])],
        seek_frames: vec![audio(0, [0.8; 10])],
    }));
    let samples = Arc::new(Mutex::new(Samples::default()));
    registry.register_audio_sink(Arc::new(Sound(samples.clone())));
    let mut player = Player::with_clock(registry, Box::new(ManualClock::default()));
    player.set_volume(0.5)?;
    player.open("gain.timeline")?;
    player.poll()?;
    assert_eq!(samples.lock().unwrap().submitted, [0.4; 10]);
    player.set_muted(true);
    player.seek(Duration::ZERO)?;
    player.poll()?;
    assert_eq!(samples.lock().unwrap().submitted, [0.0; 10]);
    player.open("gain.timeline")?;
    assert!(player.muted());
    player.poll()?;
    assert_eq!(samples.lock().unwrap().submitted, [0.0; 10]);
    Ok(())
}
