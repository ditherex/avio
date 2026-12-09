#![cfg(windows)]

use std::{path::Path, time::Duration};

use playback_core::{
    AudioFormat, ColorMatrix, ColorRange, MediaFrame, PixelFormat, ReaderFactory, VideoData,
    VideoFormat,
};
use system_reader::MediaFoundationReaderFactory;

#[test]
fn decodes_and_seeks_in_a_local_h264_aac_mp4() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sample.mp4");
    let factory = MediaFoundationReaderFactory;
    assert!(factory.capabilities()[0].extensions.is_empty());
    assert_eq!(factory.capabilities()[0].video, &[PixelFormat::Nv12]);
    let mut reader = factory
        .open(&fixture)
        .expect("open H.264/AAC using Media Foundation");
    let video = VideoFormat {
        width: 64,
        height: 64,
        pixel_format: PixelFormat::Nv12,
        matrix: ColorMatrix::Bt601,
        range: ColorRange::Limited,
    };
    let audio = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
    };
    assert_eq!(reader.info().video, Some(video));
    assert_eq!(reader.info().audio, Some(audio));
    assert_eq!(reader.info().duration, Some(Duration::from_millis(1200)));

    let mut video_count = 0;
    let mut audio_count = 0;
    let mut last_video = None;
    let mut last_audio = None;
    let mut heard_signal = false;
    while let Some(frame) = reader.next().expect("decode sample") {
        match frame {
            MediaFrame::Video(frame) => {
                frame.validate().unwrap();
                assert_eq!(frame.format, video);
                assert_eq!(frame.timestamp, Duration::from_millis(video_count * 100));
                let VideoData::Cpu(planes) = &frame.data else {
                    panic!("expected CPU-visible Media Foundation output");
                };
                assert!(planes[0].bytes[0] < 45);
                let moving_pixel = 25 * planes[0].stride + video_count as usize * 3 + 10;
                assert!(planes[0].bytes[moving_pixel] > 170);
                assert!((85..=107).contains(&planes[1].bytes[0]));
                assert!((149..=171).contains(&planes[1].bytes[1]));
                video_count += 1;
                last_video = Some(frame.timestamp);
            }
            MediaFrame::Audio(block) => {
                block.validate().unwrap();
                assert_eq!(block.format, audio);
                assert!(
                    block
                        .samples
                        .iter()
                        .all(|&value| (-1.0..=1.0).contains(&value))
                );
                assert!(last_audio.is_none_or(|previous| block.timestamp > previous));
                heard_signal |= block.samples.iter().any(|value| value.abs() > 0.05);
                audio_count += block.frames();
                last_audio = Some(block.timestamp);
            }
        }
    }
    assert_eq!(video_count, 12);
    assert_eq!(last_video, Some(Duration::from_millis(1100)));
    assert!(
        audio_count >= 50_000,
        "decoded only {audio_count} audio frames"
    );
    assert!(heard_signal);
    assert!(reader.next().unwrap().is_none());

    let position = Duration::from_millis(655);
    reader
        .seek(position)
        .expect("seek to the middle of a GOP after EOF");
    let mut first_video = None;
    let mut first_audio = None;
    while let Some(frame) = reader.next().expect("decode after seek") {
        match frame {
            MediaFrame::Video(frame) => {
                assert!(frame.timestamp >= position);
                first_video.get_or_insert(frame.timestamp);
            }
            MediaFrame::Audio(block) => {
                assert!(block.timestamp >= position);
                first_audio.get_or_insert(block.timestamp);
            }
        }
    }
    assert_eq!(first_video, Some(Duration::from_millis(700)));
    let first_audio = first_audio.expect("audio resumed after seek");
    assert!(first_audio < position + Duration::from_millis(45));

    reader
        .seek(Duration::ZERO)
        .expect("rewind after a second EOF");
    let first = reader
        .next()
        .expect("decode after rewind")
        .expect("rewind restored a sample");
    let timestamp = match first {
        MediaFrame::Video(frame) => frame.timestamp,
        MediaFrame::Audio(block) => block.timestamp,
    };
    assert!(timestamp <= Duration::from_millis(25));
}

/// Per-test directory ownership also removes renamed copies on assertion failure.
struct Inputs(std::path::PathBuf);

impl Inputs {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "media-foundation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn copy(&self, source: &Path, name: &str) -> std::path::PathBuf {
        let path = self.0.join(name);
        std::fs::copy(source, &path).unwrap();
        path
    }
}

impl Drop for Inputs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

#[test]
fn probes_container_even_with_an_unrelated_or_missing_extension() {
    let inputs = Inputs::new();
    for name in ["clip.MP4", "clip.m4v", "clip.mov", "clip.data", "clip"] {
        // These are renamed MP4s, not claims that renaming converts a container.
        let path = inputs.copy(&fixture("sample.mp4"), name);
        let registry = playback_core::Registry::new();
        system_reader::register(&registry);
        let mut player = playback_core::Player::new(registry);
        let info = player
            .open(&path)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            player.selected().unwrap().reader.as_deref(),
            Some("media-foundation")
        );
        assert!(info.video.is_some());
        assert!(info.audio.is_some());
    }
}

fn check_non_aac_audio_seek(path: &Path) {
    let factory = MediaFoundationReaderFactory;
    let mut expected = raw_media::RawReaderFactory
        .open(&fixture("pcm.wav"))
        .unwrap();
    let mut actual = factory
        .open(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(actual.info().audio, expected.info().audio);
    assert!(actual.info().video.is_none());
    let format = actual.info().audio.unwrap();
    let mut expected_samples = Vec::new();
    while let Some(frame) = expected.next().unwrap() {
        if let MediaFrame::Audio(block) = frame {
            expected_samples.extend(block.samples);
        }
    }
    // Decode to EOF before every seek, including repeated zero and nonzero seeks.
    for position in [
        None,
        Some(Duration::ZERO),
        Some(Duration::from_millis(100)),
        Some(Duration::ZERO),
        Some(Duration::from_millis(200)),
    ] {
        if let Some(position) = position {
            actual
                .seek(position)
                .unwrap_or_else(|error| panic!("{} seek {position:?}: {error}", path.display()));
        }
        let floor = position.unwrap_or_default();
        let mut samples = Vec::new();
        let mut first_timestamp = None;
        while let Some(frame) = actual.next().unwrap() {
            let MediaFrame::Audio(block) = frame else {
                panic!("audio-only file produced video")
            };
            block.validate().unwrap();
            assert_eq!(block.format, format);
            assert!(block.timestamp >= floor);
            first_timestamp.get_or_insert(block.timestamp);
            samples.extend(block.samples);
            assert!(
                samples.len() <= expected_samples.len(),
                "{}: too much audio",
                path.display()
            );
        }
        assert_eq!(
            first_timestamp,
            Some(floor),
            "{}: no audio at {floor:?} after EOF seek",
            path.display()
        );
        let offset = (floor.as_nanos() * u128::from(format.sample_rate) / 1_000_000_000) as usize
            * usize::from(format.channels);
        assert_eq!(
            samples,
            expected_samples[offset..],
            "{} at {floor:?}",
            path.display()
        );
        assert!(actual.next().unwrap().is_none());
    }
}

#[test]
fn decodes_pcm_wave_and_replays_after_eof_seeks() {
    check_non_aac_audio_seek(&fixture("pcm.wav"));
}

#[test]
fn decodes_flac_and_replays_after_eof_seeks() {
    check_non_aac_audio_seek(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.flac"),
    );
}

#[test]
fn rejects_network_and_device_paths_before_input_metadata() {
    use playback_core::Error;
    for path in [
        r"\\media-probe.invalid\share\clip.mkv",
        r"\\?\UNC\media-probe.invalid\share\clip.mp4",
        r"\\.\PhysicalDrive0",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\clip.mp4",
    ] {
        assert!(
            matches!(
                MediaFoundationReaderFactory.open(Path::new(path)),
                Err(Error::Unsupported(_))
            ),
            "{path}"
        );
    }
}

#[test]
fn decodes_mjpeg_video_in_an_avi_container() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/still.avi");
    let mut reader = MediaFoundationReaderFactory.open(&path).unwrap();
    assert!(reader.info().audio.is_none());
    let Some(MediaFrame::Video(frame)) = reader.next().unwrap() else {
        panic!("MJPEG AVI produced no video")
    };
    frame.validate().unwrap();
    assert_eq!((frame.format.width, frame.format.height), (64, 64));
    assert_eq!(frame.format.pixel_format, PixelFormat::Nv12);
    let VideoData::Cpu(planes) = frame.data else {
        panic!("expected CPU output")
    };
    // The original solid RGB(50,150,200) image has non-black luma and blue chroma.
    assert!((90..=160).contains(&planes[0].bytes[0]));
    assert!(planes[1].bytes[0] > 128);
    assert!(reader.next().unwrap().is_none());
    reader.seek(Duration::ZERO).unwrap();
    assert!(matches!(reader.next().unwrap(), Some(MediaFrame::Video(_))));
}

#[test]
fn portable_readers_keep_priority_for_wave_and_y4m() {
    assert!(MediaFoundationReaderFactory.priority() < raw_media::RawReaderFactory.priority());
    for name in ["pcm.wav", "planar.y4m"] {
        let registry = playback_core::Registry::new();
        // Registration order must not determine selection.
        system_reader::register(&registry);
        raw_media::register(&registry);
        let mut player = playback_core::Player::new(registry);
        player.open(fixture(name)).unwrap();
        assert_eq!(
            player.selected().unwrap().reader.as_deref(),
            Some("raw-media")
        );
    }
}

#[test]
fn rejects_non_media_corrupt_and_non_regular_inputs_cleanly() {
    use playback_core::Error;
    let inputs = Inputs::new();
    for (name, bytes) in [
        ("empty.mp4", &b""[..]),
        ("readme.txt", &b"this is not a media container"[..]),
        ("fake.mkv", &b"this is not Matroska"[..]),
        ("fake.mp3", &b"this is not MPEG audio"[..]),
        (
            "truncated.mp4",
            &include_bytes!("../../../tests/fixtures/sample.mp4")[..64],
        ),
    ] {
        let path = inputs.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        assert!(
            matches!(
                MediaFoundationReaderFactory.open(&path),
                Err(Error::Unsupported(_))
            ),
            "{name} was not rejected as unsupported"
        );
    }
    assert!(matches!(
        MediaFoundationReaderFactory.open(&inputs.0),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        MediaFoundationReaderFactory.open(&inputs.0.join("missing.mp4")),
        Err(Error::Io(_))
    ));
}

#[test]
fn unsupported_probe_allows_registry_fallback() {
    struct Fallback;
    impl ReaderFactory for Fallback {
        fn id(&self) -> &str {
            "fallback"
        }
        fn priority(&self) -> i32 {
            -200
        }
        fn capabilities(&self) -> &[playback_core::ReaderCapability] {
            &[playback_core::ReaderCapability {
                extensions: &[],
                video: &[],
                audio: true,
            }]
        }
        fn open(&self, _: &Path) -> playback_core::Result<Box<dyn playback_core::Reader>> {
            raw_media::RawReaderFactory.open(&fixture("pcm.wav"))
        }
    }
    let inputs = Inputs::new();
    let path = inputs.0.join("not-media.txt");
    std::fs::write(&path, "not media").unwrap();
    let registry = playback_core::Registry::new();
    system_reader::register(&registry);
    registry.register_reader(std::sync::Arc::new(Fallback));
    let mut player = playback_core::Player::new(registry);
    player.open(path).unwrap();
    assert_eq!(
        player.selected().unwrap().reader.as_deref(),
        Some("fallback")
    );
}
