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
    assert_eq!(factory.capabilities()[0].extensions, &["mp4"]);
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
