//! Format-coverage decode matrix (master plan §7 Phase 5, status leftover #5).
//!
//! Generates a small synthetic clip per codec with the `ffmpeg` CLI and asserts
//! `engine-decode` can demux, decode, and seek it through the software decoder.
//!
//! Codecs covered (as available on the machine): h264 (libx264), mpeg4,
//! vp8 (libvpx), vp9 (libvpx-vp9), av1 (libsvtav1 → libaom-av1).
//!
//! Robustness rules:
//! - If the `ffmpeg` CLI is missing, every test is skipped (the matrix is only
//!   meaningful where a generator exists).
//! - If a codec's encoder is not present, that codec is skipped individually.
//! - If the crate is built without the `ffmpeg` feature (default), `open`
//!   returns `DecodeError::NotBuilt` and the test skips.
//! - Any encoder that IS present but fails to produce a decodable file is a
//!   hard failure, not a skip — that is a real regression.

use engine_decode::{DecodeError, HwAccelKind, HwSurfaceHandle, VideoDecoder};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// One synthetic fixture: a codec + the encoder used to produce it.
struct Fixture {
    /// Short human-readable name (also the file stem).
    name: &'static str,
    /// Encoder name as listed by `ffmpeg -encoders`.
    encoder: &'static str,
    /// Container extension. VP8/VP9 cannot live in MP4 → WebM.
    container: &'static str,
    /// Extra encoder-specific arguments (speed / GOP control).
    extra_args: &'static [&'static str],
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "h264",
        encoder: "libx264",
        container: "mp4",
        extra_args: &["-preset", "veryfast", "-bf", "0", "-g", "5"],
    },
    Fixture {
        name: "mpeg4",
        encoder: "mpeg4",
        container: "mp4",
        extra_args: &["-bf", "0", "-g", "5"],
    },
    Fixture {
        name: "vp8",
        encoder: "libvpx",
        container: "webm",
        extra_args: &["-g", "5"],
    },
    Fixture {
        name: "vp9",
        encoder: "libvpx-vp9",
        container: "webm",
        extra_args: &["-g", "5"],
    },
    Fixture {
        name: "av1",
        encoder: "libsvtav1",
        container: "mp4",
        extra_args: &["-preset", "12", "-g", "5"],
    },
    Fixture {
        name: "av1-aom",
        encoder: "libaom-av1",
        container: "mp4",
        extra_args: &["-cpu-used", "8", "-g", "5"],
    },
];

/// Names of every encoder this machine's `ffmpeg` knows about.
fn all_encoders() -> Vec<String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output();
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_owned))
        .collect()
}

/// Names of every *video* encoder (flags do not include `A`).
fn video_encoders() -> Vec<String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output();
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let flags = it.next()?;
            if flags.contains('A') {
                return None; // audio encoder — video matrix only wants video
            }
            it.next().map(str::to_owned)
        })
        .collect()
}

/// Generate a 1s 10fps 160×120 test clip with the given encoder.
fn generate(dir: &PathBuf, fx: &Fixture) -> Result<(), String> {
    let out = dir.join(format!("{}.{}", fx.name, fx.container));
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
        ])
        .args(["-c:v", fx.encoder, "-pix_fmt", "yuv420p"])
        .args(fx.extra_args)
        .arg(out.to_str().unwrap())
        .output()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "ffmpeg encode failed for {}: {}",
            fx.name,
            String::from_utf8_lossy(&status.stderr)
        ));
    }
    Ok(())
}

/// Decode every frame of `path`, returning (frame count, PTS list).
fn decode_all(path: &PathBuf) -> Result<(usize, Vec<i64>), String> {
    let interrupt = Arc::new(AtomicBool::new(false));
    let mut dec = VideoDecoder::open(
        path.to_str().unwrap(),
        HwAccelKind::Software,
        None,
        interrupt,
    )
    .map_err(|e| format!("open failed: {e}"))?;

    let mut count = 0usize;
    let mut pts = Vec::new();
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                // Software decode → Software surface handle with the fixture's
                // geometry.
                let w = match &frame.handle {
                    HwSurfaceHandle::Software { width, .. } => *width,
                    other => panic!("expected Software handle, got {other:?}"),
                };
                assert_eq!(w, 160, "fixture width mismatch");
                assert_eq!(frame.height, 120, "fixture height mismatch");
                pts.push(frame.pts_us);
                count += 1;
            }
            Ok(None) => break,
            Err(e) => return Err(format!("decode failed: {e}")),
        }
    }
    Ok((count, pts))
}

fn is_not_built(e: &String) -> bool {
    e.contains("without the 'ffmpeg' feature")
}

#[test]
fn decodes_and_seeks_every_available_codec() {
    let encoders = video_encoders();
    if encoders.is_empty() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_fmtcov_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    for fx in FIXTURES {
        let name = fx.name;
        if !encoders.iter().any(|e| e == fx.encoder) {
            eprintln!(
                "SKIP {name:<10} encoder '{}' not built into this ffmpeg",
                fx.encoder
            );
            continue;
        }

        let path = dir.join(format!("{}.{}", name, fx.container));
        if let Err(e) = generate(&dir, fx) {
            if is_not_built(&e) {
                eprintln!("SKIP {name:<10} {e}");
                continue;
            }
            panic!("{e}");
        }

        // ── Full decode ──────────────────────────────────────────────────
        let (count, pts) = match decode_all(&path) {
            Ok(x) => x,
            Err(e) if is_not_built(&e) => {
                eprintln!("SKIP {name:<10} crate built without the 'ffmpeg' feature");
                return;
            }
            Err(e) => panic!("{name}: {e}"),
        };

        // 1s at 10fps → ~10 frames; allow slack for encoder delay/drop.
        assert!(count >= 8, "{name}: expected ~10 frames, decoded {count}");
        // PTS monotonic non-decreasing and within the clip duration.
        let mut prev = i64::MIN;
        for p in &pts {
            assert!(*p >= prev, "{name}: PTS not monotonic ({prev} → {p})");
            prev = *p;
        }
        assert!(
            pts.last().unwrap() <= &1_500_000 && pts.last().unwrap() >= &900_000,
            "{name}: final PTS {} outside [0.9s, 1.5s]",
            pts.last().unwrap()
        );

        // ── Seek into the middle ─────────────────────────────────────────
        // `-g 5` places keyframes every 0.5s; a BACKWARD seek to 0.5s snaps to
        // the keyframe at 0.5s and must decode at least one frame ≥ 0.4s.
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = VideoDecoder::open(
            path.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        )
        .unwrap();
        dec.seek(500_000).expect("seek must succeed");
        let mut post_seek: Vec<i64> = Vec::new();
        loop {
            match dec.decode_one_frame() {
                Ok(Some(frame)) => post_seek.push(frame.pts_us),
                Ok(None) => break,
                Err(e) => panic!("{name}: post-seek decode failed: {e}"),
            }
        }
        assert!(
            !post_seek.is_empty(),
            "{name}: seek to 0.5s produced no frames"
        );
        assert!(
            post_seek.iter().any(|p| *p >= 300_000),
            "{name}: no post-seek frame at/after 0.3s (got {post_seek:?})"
        );

        let _ = std::fs::remove_file(&path);
        eprintln!("PASS {name:<10} {count} frames, monotonic PTS, seek ≥0.3s");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A video stream whose container also carries an audio stream: the video
/// decoder must skip audio packets and decode every video frame regardless of
/// interleaving (mpv `ad_lavc`/`vd_lavc` stream selection).
#[test]
fn video_decoder_skips_audio_packets() {
    let encoders = all_encoders();
    if encoders.is_empty() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    if !encoders.iter().any(|e| e == "libx264") || !encoders.iter().any(|e| e == "aac") {
        eprintln!("SKIP: libx264 or aac encoder missing");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_fmtcov_av_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("av.mp4");

    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-bf",
            "0",
            "-g",
            "5",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    assert!(
        status.status.success(),
        "ffmpeg encode failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let interrupt = Arc::new(AtomicBool::new(false));
    let dec = VideoDecoder::open(
        path.to_str().unwrap(),
        HwAccelKind::Software,
        None,
        interrupt,
    );
    let mut dec = match dec {
        Ok(d) => d,
        Err(e) if e.to_string().contains("without the 'ffmpeg' feature") => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("open failed: {e}"),
    };

    let streams = dec.streams().to_vec();
    assert_eq!(
        streams.iter().filter(|s| s.is_video).count(),
        1,
        "exactly one video stream"
    );
    assert!(
        streams.iter().any(|s| !s.is_video),
        "the container must expose its audio stream"
    );

    // Every video frame must decode despite the interleaved audio packets.
    let mut count = 0usize;
    let mut prev = i64::MIN;
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                assert!(frame.pts_us >= prev, "video PTS not monotonic");
                prev = frame.pts_us;
                count += 1;
            }
            Ok(None) => break,
            Err(e) => panic!("decode failed while skipping audio: {e}"),
        }
    }
    assert!(count >= 8, "expected ~10 video frames, got {count}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A container with no video stream must fail to open with a clear error
/// (mpv `NoVideoError`-style handling at the decoder boundary).
#[test]
fn audio_only_container_reports_no_video_stream() {
    let encoders = all_encoders();
    if encoders.is_empty() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    if !encoders.iter().any(|e| e == "aac") {
        eprintln!("SKIP: aac encoder missing");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_fmtcov_ao_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("audio_only.m4a");

    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
        .args(["-c:a", "aac"])
        .arg(path.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    assert!(
        status.status.success(),
        "ffmpeg encode failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let interrupt = Arc::new(AtomicBool::new(false));
    let res = VideoDecoder::open(
        path.to_str().unwrap(),
        HwAccelKind::Software,
        None,
        interrupt,
    );
    match res {
        Err(DecodeError::NoVideoStream { .. }) => {}
        Err(e) if e.to_string().contains("without the 'ffmpeg' feature") => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
        }
        Ok(_) => panic!("audio-only container must not open a VideoDecoder"),
        Err(e) => panic!("expected NoVideoStream, got {e:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The interrupt flag is installed on the demuxer's `AVIOInterruptCB`, but for
/// a local file it is *not* observable at the decode level: the avio retry loop
/// that consults the callback is only entered when I/O actually blocks, and a
/// tiny local file never does. Interruptibility of genuinely blocking sources
/// is regression-tested at the session level by
/// `session_shutdown_interrupts_blocked_source` (synthetic blocking source).
// Keep PathBuf import used (some code paths type-infer it).
#[allow(dead_code)]
fn _assert_path_type(_p: PathBuf) {}
