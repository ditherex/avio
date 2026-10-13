//! Audio-decode tests (Phase 2a): `AudioDecoder` demux/decode/seek over real
//! files generated with the `ffmpeg` CLI.
//!
//! Covers a lossless raw-PCM path (WAV / `pcm_s16le`) and a compressed path
//! (AAC in an M4A container). Skips gracefully when the `ffmpeg` CLI or the
//! crate's `ffmpeg` feature is unavailable.

use engine_decode::{AudioDecoder, DecodeError};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn generate(dir: &PathBuf, name: &str, args: &[&str]) -> PathBuf {
    let path = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(path.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    assert!(
        status.status.success(),
        "ffmpeg encode failed for {name}: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    path
}

fn open_decoder(path: &PathBuf) -> Result<AudioDecoder, String> {
    let interrupt = Arc::new(AtomicBool::new(false));
    AudioDecoder::open(path.to_str().unwrap(), interrupt).map_err(|e| e.to_string())
}

fn is_not_built(e: &str) -> bool {
    e.contains("without the 'ffmpeg' feature")
}

/// Decode every frame, returning (count, PTS list, total samples).
fn decode_all(path: &PathBuf) -> Result<(usize, Vec<i64>, u64), String> {
    let mut dec = open_decoder(path)?;
    let mut count = 0usize;
    let mut pts = Vec::new();
    let mut total = 0u64;
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                pts.push(frame.pts_us);
                total += frame.nb_samples as u64;
                count += 1;
            }
            Ok(None) => break,
            Err(e) => return Err(format!("decode failed: {e}")),
        }
    }
    Ok((count, pts, total))
}

/// Decode a 1s 44.1kHz stereo sine wave encoded two ways: uncompressed WAV
/// (`pcm_s16le`) and compressed AAC. Assert format fields, monotonic PTS, and
/// consistent sample accounting.
#[test]
fn audio_decoder_decodes_pcm_and_compressed_audio() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_audiodec_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    for (name, src, codec_args) in [
        (
            "pcm.wav",
            "sine=frequency=440:duration=1:sample_rate=44100",
            &["-ac", "2", "-c:a", "pcm_s16le"][..],
        ),
        (
            "aac.m4a",
            "sine=frequency=440:duration=1",
            &["-c:a", "aac"][..],
        ),
    ] {
        let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", src];
        args.extend_from_slice(codec_args);
        let path = generate(&dir, name, &args);
        let (count, pts, total) = match decode_all(&path) {
            Ok(x) => x,
            Err(e) if is_not_built(&e) => {
                eprintln!("SKIP: crate built without the 'ffmpeg' feature");
                return;
            }
            Err(e) => panic!("{name}: {e}"),
        };

        assert!(
            count >= 10,
            "{name}: expected many audio frames, got {count}"
        );
        let mut prev = i64::MIN;
        for p in &pts {
            assert!(p >= &prev, "{name}: PTS not monotonic ({prev} → {p})");
            prev = *p;
        }
        assert!(
            prev <= 1_200_000,
            "{name}: last PTS {prev} beyond clip duration"
        );

        // 44.1kHz × 1s → ~44100 samples per channel. Compressed codecs add
        // encoder priming + padding (AAC pads to 1024-sample frames), so allow
        // the slight overshoot above the nominal duration.
        assert!(
            (44_000..46_500).contains(&total),
            "{name}: total samples {total} outside expected range"
        );
        eprintln!("PASS {name:<8} {count} frames, {total} samples, monotonic PTS");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Per-frame format metadata must be correct and internally consistent:
/// sample_rate/channels from the stream, and `data.len()` ==
/// `nb_samples × channels × bytes_per_sample`.
#[test]
fn audio_frame_metadata_and_sample_bytes_are_consistent() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_audiodec_md_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = generate(
        &dir,
        "stereo.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.5:sample_rate=48000",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
        ],
    );

    let mut dec = match open_decoder(&path) {
        Ok(d) => d,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let mut seen = 0usize;
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                assert_eq!(frame.sample_rate, 48_000, "sample rate");
                assert_eq!(frame.channels, 2, "channels");
                assert_eq!(frame.sample_fmt, 1, "pcm_s16le == AV_SAMPLE_FMT_S16 (1)");
                assert_eq!(
                    frame.data.len(),
                    (frame.nb_samples * frame.channels * frame.bytes_per_sample()) as usize,
                    "copied sample bytes must match format × count"
                );
                assert!(frame.nb_samples > 0, "frame carries samples");
                assert_eq!(
                    frame.duration_seconds(),
                    frame.nb_samples as f64 / frame.sample_rate as f64
                );
                seen += 1;
            }
            Ok(None) => break,
            Err(e) => panic!("decode failed: {e}"),
        }
    }
    assert!(seen >= 5, "expected several frames, got {seen}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Seek into an audio stream and resume decoding from the target (mirrors the
/// video seek contract; the demuxer snaps BACKWARD to the nearest keyframe).
#[test]
fn audio_decoder_seek_resumes_after_target() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_audiodec_seek_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 3s of audio gives a meaningful seek target.
    let path = generate(
        &dir,
        "seek.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3:sample_rate=44100",
            "-c:a",
            "pcm_s16le",
        ],
    );

    let mut dec = match open_decoder(&path) {
        Ok(d) => d,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    dec.seek(1_500_000).expect("seek must succeed");
    let mut first_after: Option<i64> = None;
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                if first_after.is_none() {
                    first_after = Some(frame.pts_us);
                }
            }
            Ok(None) => break,
            Err(e) => panic!("post-seek decode failed: {e}"),
        }
    }
    let first = first_after.expect("seek to 1.5s produced no frames");
    assert!(
        first >= 1_000_000,
        "first post-seek PTS {first} should be at/after 1.0s (backward snap)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A container with no audio stream must fail to open an `AudioDecoder` with a
/// clear error (the mirror of `NoVideoStream` for the video path).
#[test]
fn video_only_container_reports_no_audio_stream() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_audiodec_na_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = generate(
        &dir,
        "video_only.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
        ],
    );

    let interrupt = Arc::new(AtomicBool::new(false));
    match AudioDecoder::open(path.to_str().unwrap(), interrupt) {
        Err(DecodeError::NoAudioStream { .. }) => {}
        Err(e) if e.to_string().contains("without the 'ffmpeg' feature") => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
        }
        Ok(_) => panic!("video-only container must not open an AudioDecoder"),
        Err(e) => panic!("expected NoAudioStream, got {e}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
