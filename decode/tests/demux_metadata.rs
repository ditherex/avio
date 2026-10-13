//! Decode-layer metadata plumbing (master plan 0.6 §2.5, step 1 of §2.6).
//!
//! Generates a small synthetic clip with the `ffmpeg` CLI (tags included via
//! `-metadata title=...`) and asserts `engine-decode` exposes codec names,
//! container format names, and container tags through `Demuxer`/`StreamInfo`.
//!
//! Robustness rules (same as `tests/format_coverage.rs`):
//! - If the `ffmpeg` CLI is missing, the test is skipped.
//! - If the needed encoders are not present, the test is skipped.
//! - If the crate is built without the `ffmpeg` feature, `open` returns
//!   `DecodeError::NotBuilt` and the test is skipped.
//! - A present encoder that fails to produce the fixture is a hard failure.

use engine_decode::demux::Demuxer;
use engine_decode::HwAccelKind;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Encoder names this machine's `ffmpeg` knows about.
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

fn is_not_built(e: &impl ToString) -> bool {
    e.to_string().contains("without the 'ffmpeg' feature")
}

/// Generate a 1s A/V MP4 tagged `title=Avio Metadata Probe` (plus a second
/// custom tag so multi-entry dict iteration is exercised).
fn generate_tagged(dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let out = dir.join("tagged.mp4");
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
        .args([
            "-metadata",
            "title=Avio Metadata Probe",
            "-metadata",
            "comment=decode-plumbing-fixture",
        ])
        .arg(out.to_str().unwrap())
        .output()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "ffmpeg encode failed: {}",
            String::from_utf8_lossy(&status.stderr)
        ));
    }
    Ok(out)
}

#[test]
fn demuxer_exposes_codec_format_and_tags() {
    let encoders = all_encoders();
    if encoders.is_empty() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    if !encoders.iter().any(|e| e == "libx264") || !encoders.iter().any(|e| e == "aac") {
        eprintln!("SKIP: libx264 or aac encoder missing");
        return;
    }

    let dir = std::env::temp_dir().join(format!("engine_demuxmeta_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = match generate_tagged(&dir) {
        Ok(p) => p,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let interrupt = Arc::new(AtomicBool::new(false));
    let demux = match Demuxer::open(path.to_str().unwrap(), HwAccelKind::Software, interrupt) {
        Ok(d) => d,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("open failed: {e}"),
    };

    // ── Codec names ──────────────────────────────────────────────────────
    let streams = demux.streams();
    let video = streams
        .iter()
        .find(|s| s.is_video)
        .expect("fixture must contain a video stream");
    assert_eq!(
        video.codec_name.as_deref(),
        Some("h264"),
        "video codec_name from avcodec_get_name"
    );
    let audio = streams
        .iter()
        .find(|s| !s.is_video)
        .expect("fixture must contain an audio stream");
    assert_eq!(
        audio.codec_name.as_deref(),
        Some("aac"),
        "audio codec_name from avcodec_get_name"
    );

    // ── Container format names ───────────────────────────────────────────
    let format = demux.format_name().expect("mp4 must report iformat->name");
    assert!(
        format.contains("mp4"),
        "format_name {format:?} should mention mp4 (mov demuxer name list)"
    );
    let long = demux
        .long_format_name()
        .expect("mp4 must report iformat->long_name");
    assert!(!long.is_empty(), "long_format_name must not be empty");

    // ── Tags ─────────────────────────────────────────────────────────────
    let tags = demux.tags();
    let title = tags.iter().find(|(k, _)| k == "title");
    assert_eq!(
        title.map(|(_, v)| v.as_str()),
        Some("Avio Metadata Probe"),
        "title tag round-trip (got {tags:?})"
    );
    let comment = tags.iter().find(|(k, _)| k == "comment");
    assert_eq!(
        comment.map(|(_, v)| v.as_str()),
        Some("decode-plumbing-fixture"),
        "second tag round-trip (got {tags:?})"
    );

    eprintln!(
        "PASS codec=({},{}) format={format:?} tags={tags:?}",
        video.codec_name.as_deref().unwrap_or("?"),
        audio.codec_name.as_deref().unwrap_or("?"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}
