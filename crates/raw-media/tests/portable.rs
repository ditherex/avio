use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use playback_core::{
    AudioFormat, ColorMatrix, ColorRange, Error, MediaFrame, PixelFormat, ReaderFactory, VideoData,
};
use raw_media::RawReaderFactory;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

#[test]
fn wave_pcm_blocks_seek_and_eof() {
    let mut reader = RawReaderFactory.open(&fixture("pcm.wav")).unwrap();
    let format = AudioFormat {
        sample_rate: 8000,
        channels: 2,
    };
    assert_eq!(reader.info().audio, Some(format));
    assert!(reader.info().video.is_none());
    assert_eq!(reader.info().duration, Some(Duration::from_millis(250)));

    let mut index = 0;
    while let Some(frame) = reader.next().unwrap() {
        let MediaFrame::Audio(block) = frame else {
            panic!("expected a PCM block");
        };
        assert_eq!(block.format, format);
        assert_eq!(block.timestamp, Duration::from_micros(index * 125));
        let (stereo_frames, remainder) = block.samples.as_chunks::<2>();
        assert!(remainder.is_empty());
        for stereo in stereo_frames {
            let phase = (index % 16) as f32;
            assert_eq!(*stereo, [-1.0 + phase / 8.0, 0.5 - phase / 16.0]);
            index += 1;
        }
    }
    assert_eq!(index, 2000);

    reader.seek(Duration::from_micros(125_001)).unwrap();
    let Some(MediaFrame::Audio(block)) = reader.next().unwrap() else {
        panic!("expected a PCM block after seek");
    };
    assert_eq!(block.timestamp, Duration::from_micros(125_125));
    assert_eq!(&block.samples[..2], &[0.125, -0.0625]);
    reader.seek(Duration::from_millis(250)).unwrap();
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn y4m_planes_tags_seek_and_eof() {
    let mut reader = RawReaderFactory.open(&fixture("planar.y4m")).unwrap();
    let format = reader.info().video.unwrap();
    assert!(reader.info().audio.is_none());
    assert_eq!(reader.info().duration, Some(Duration::from_secs(1)));
    assert_eq!((format.width, format.height), (4, 2));
    assert_eq!(format.pixel_format, PixelFormat::Yuv420p);
    assert_eq!(format.matrix, ColorMatrix::Bt709);
    assert_eq!(format.range, ColorRange::Full);

    reader.seek(Duration::from_millis(699)).unwrap();

    for index in [2u8, 3] {
        let Some(MediaFrame::Video(frame)) = reader.next().unwrap() else {
            panic!("expected a planar frame");
        };
        assert_eq!(
            frame.timestamp,
            Duration::from_millis(u64::from(index) * 250)
        );
        assert_eq!(frame.format, format);
        let VideoData::Cpu(planes) = frame.data else {
            panic!("expected CPU video planes");
        };
        let layouts: Vec<_> = planes
            .iter()
            .map(|plane| (plane.width, plane.height, plane.stride))
            .collect();
        assert_eq!(layouts, [(4, 2, 4), (2, 1, 2), (2, 1, 2)]);
        assert_eq!(
            planes[0].bytes,
            (16 + 16 * index..24 + 16 * index).collect::<Vec<_>>()
        );
        assert_eq!(planes[1].bytes, [100 + index, 110 + index]);
        assert_eq!(planes[2].bytes, [140 - index, 150 - index]);
    }
    assert!(reader.next().unwrap().is_none());
    reader.seek(Duration::ZERO).unwrap();
    assert!(matches!(
        reader.next().unwrap(),
        Some(MediaFrame::Video(frame)) if frame.timestamp == Duration::ZERO
    ));
}

struct TemporaryFile(PathBuf);

impl TemporaryFile {
    fn new(bytes: &[u8]) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("raw-media-test-{}-{count}", std::process::id());
            let path = std::env::temp_dir().join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                result => {
                    let mut file = result.unwrap();
                    let temporary = Self(path);
                    file.write_all(bytes).unwrap();
                    return temporary;
                }
            }
        }
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn reader_rejects_truncated_payloads_and_large_y4m_headers() {
    for name in ["pcm.wav", "planar.y4m"] {
        let mut data = fs::read(fixture(name)).unwrap();
        data.pop();
        let file = TemporaryFile::new(&data);
        assert!(matches!(
            RawReaderFactory.open(&file.0),
            Err(Error::InvalidData(_))
        ));
    }

    let mut data = b"YUV4MPEG2 W4 H2 F4:1 Ip C420jpeg X".to_vec();
    data.resize(4096, b'x');
    data.push(b'\n');
    let file = TemporaryFile::new(&data);
    assert!(matches!(
        RawReaderFactory.open(&file.0),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn registry_plays_portable_video_and_audio() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use playback_core::{Clock, PlaybackState, Player, Registry};

    struct ManualClock(Arc<AtomicU64>);

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            Duration::from_millis(self.0.load(Ordering::Relaxed))
        }
    }

    let registry = Registry::new();
    raw_media::register(&registry);
    let now = Arc::new(AtomicU64::new(0));
    let mut player = Player::with_clock(registry, Box::new(ManualClock(now.clone())));
    player.open(fixture("planar.y4m")).unwrap();
    assert_eq!(
        player.selected().unwrap().reader.as_deref(),
        Some("raw-media")
    );
    assert_eq!(
        player.poll().unwrap().video.unwrap().timestamp,
        Duration::ZERO
    );

    now.store(250, Ordering::Relaxed);
    assert_eq!(
        player.poll().unwrap().video.unwrap().timestamp,
        Duration::from_millis(250)
    );

    player.pause().unwrap();
    now.store(500, Ordering::Relaxed);
    let paused = player.poll().unwrap();
    assert_eq!(paused.state, PlaybackState::Paused);
    assert_eq!(paused.position, Duration::from_millis(250));

    player.resume().unwrap();
    player.seek(Duration::from_millis(750)).unwrap();
    assert_eq!(
        player.poll().unwrap().video.unwrap().timestamp,
        Duration::from_millis(750)
    );
    now.store(1000, Ordering::Relaxed);
    assert_eq!(player.poll().unwrap().state, PlaybackState::Ended);

    player.open(fixture("pcm.wav")).unwrap();
    assert_eq!(
        player.selected().unwrap().reader.as_deref(),
        Some("raw-media")
    );
    let audio = player.poll().unwrap().audio.unwrap();
    assert_eq!(audio.timestamp, Duration::ZERO);
    assert_eq!(&audio.samples[..2], &[-1.0, 0.5]);
}
