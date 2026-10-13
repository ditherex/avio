//! Demux-layer chapter + track metadata foundations (libmpv-parity prep).
//!
//! Generates small synthetic clips with the `ffmpeg` CLI (native `mpeg4` +
//! `aac` encoders only) into a `target/` scratch dir at test time — nothing
//! is committed — and asserts `engine-decode` exposes chapters
//! ([`ChapterEntry`]) and the audio/video/subtitle track list
//! ([`TrackEntry`]) through [`Demuxer`].
//!
//! Robustness rules (same as `tests/demux_metadata.rs`):
//! - If the `ffmpeg` CLI is missing, the tests are skipped.
//! - If the needed encoders are not present, the tests are skipped.
//! - If the crate is built without the `ffmpeg` feature, `open` returns
//!   `DecodeError::NotBuilt` and the tests are skipped.
//! - A present encoder that fails to produce the fixture is a hard failure.

use engine_decode::demux::{Demuxer, TrackKind};
use engine_decode::HwAccelKind;
use std::path::{Path, PathBuf};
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

/// Scratch dir under `target/` (Cargo's per-test tmpdir), falling back to the
/// system temp dir when the variable is unset (e.g. `rustc --test` directly).
fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join(format!("{name}_{}", std::process::id()))
}

fn open_demuxer(path: &Path) -> Option<Demuxer> {
    let interrupt = Arc::new(AtomicBool::new(false));
    match Demuxer::open(path.to_str().unwrap(), HwAccelKind::Software, interrupt) {
        Ok(d) => Some(d),
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            None
        }
        Err(e) => panic!("open failed: {e}"),
    }
}

/// 1s A/V MP4: mpeg4 video + aac audio, audio tagged `language=eng`.
/// The mov muxer tags the video stream `language=und`, which must surface
/// as `None` (mpv drops `"und"` — `demux_lavf.c:885-887`).
fn generate_av(dir: &Path) -> Result<PathBuf, String> {
    let out = dir.join("av.mp4");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
        .args(["-c:v", "mpeg4", "-bf", "0", "-g", "5", "-c:a", "aac"])
        .args(["-metadata:s:a:0", "language=eng", "-shortest"])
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

/// Mux two ffmetadata chapters (0–0.5s `Intro`, 0.5–1s `Main`) onto `src`
/// via stream copy. Note: the mov chapter track appears as an extra `data`
/// stream, which must NOT leak into the track list.
fn add_chapters(dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let meta = dir.join("chapters.ffmeta");
    std::fs::write(
        &meta,
        ";FFMETADATA1\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=Intro\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=500\nEND=1000\ntitle=Main\n",
    )
    .map_err(|e| format!("write ffmeta failed: {e}"))?;
    let out = dir.join("chap.mp4");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-i", src.to_str().unwrap(), "-i", meta.to_str().unwrap()])
        .args(["-map_metadata", "1", "-codec", "copy"])
        .arg(out.to_str().unwrap())
        .output()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "ffmpeg chapter mux failed: {}",
            String::from_utf8_lossy(&status.stderr)
        ));
    }
    Ok(out)
}

fn require_encoders() -> Option<()> {
    let encoders = all_encoders();
    if encoders.is_empty() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return None;
    }
    if !encoders.iter().any(|e| e == "mpeg4") || !encoders.iter().any(|e| e == "aac") {
        eprintln!("SKIP: mpeg4 or aac encoder missing");
        return None;
    }
    Some(())
}

#[test]
fn chapterless_file_reports_no_chapters() {
    if require_encoders().is_none() {
        return;
    }
    let dir = scratch_dir("engine_chapters_none");
    std::fs::create_dir_all(&dir).unwrap();
    let path = generate_av(&dir).unwrap_or_else(|e| panic!("{e}"));
    let demux = match open_demuxer(&path) {
        Some(d) => d,
        None => return,
    };
    assert!(
        demux.chapters().is_empty(),
        "chapter-less file must report no chapters (got {:?})",
        demux.chapters()
    );
    eprintln!("PASS chapterless file → empty chapter list");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multistream_probe_reports_audio_video_tracks() {
    if require_encoders().is_none() {
        return;
    }
    let dir = scratch_dir("engine_tracks_av");
    std::fs::create_dir_all(&dir).unwrap();
    let path = generate_av(&dir).unwrap_or_else(|e| panic!("{e}"));
    let demux = match open_demuxer(&path) {
        Some(d) => d,
        None => return,
    };

    let tracks = demux.tracks();
    let video: Vec<_> = tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .collect();
    let audio: Vec<_> = tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .collect();
    assert_eq!(video.len(), 1, "one video track (got {tracks:?})");
    assert_eq!(audio.len(), 1, "one audio track (got {tracks:?})");
    assert!(
        !tracks.iter().any(|t| t.kind == TrackKind::Subtitle),
        "no subtitle track in this fixture (got {tracks:?})"
    );
    assert_eq!(
        video[0].codec_name.as_deref(),
        Some("mpeg4"),
        "video codec_name from avcodec_get_name"
    );
    assert_eq!(
        audio[0].codec_name.as_deref(),
        Some("aac"),
        "audio codec_name from avcodec_get_name"
    );
    assert_eq!(
        audio[0].language.as_deref(),
        Some("eng"),
        "audio language tag round-trip (got {tracks:?})"
    );
    // Track ids are the FFmpeg stream indices.
    let streams = demux.streams();
    assert_eq!(
        video[0].index,
        streams.iter().find(|s| s.is_video).unwrap().index
    );
    // `"und"` never surfaces as a language (mpv demux_lavf.c:885-887).
    assert!(
        tracks.iter().all(|t| t.language.as_deref() != Some("und")),
        "\"und\" must map to None (got {tracks:?})"
    );
    assert_eq!(
        video[0].language, None,
        "mov muxer tags video `und` → None (got {:?})",
        video[0].language
    );

    eprintln!("PASS tracks={tracks:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chaptered_file_reports_ordered_chapters_with_titles() {
    if require_encoders().is_none() {
        return;
    }
    let dir = scratch_dir("engine_chapters");
    std::fs::create_dir_all(&dir).unwrap();
    let base = generate_av(&dir).unwrap_or_else(|e| panic!("{e}"));
    let path = add_chapters(&dir, &base).unwrap_or_else(|e| panic!("{e}"));
    let demux = match open_demuxer(&path) {
        Some(d) => d,
        None => return,
    };

    let chapters = demux.chapters();
    assert_eq!(chapters.len(), 2, "two chapters (got {chapters:?})");
    assert_eq!(chapters[0].id, 0);
    assert_eq!(chapters[0].title.as_deref(), Some("Intro"));
    assert_eq!((chapters[0].start_us, chapters[0].end_us), (0, 500_000));
    assert_eq!(chapters[1].id, 1);
    assert_eq!(chapters[1].title.as_deref(), Some("Main"));
    assert_eq!(
        (chapters[1].start_us, chapters[1].end_us),
        (500_000, 1_000_000)
    );

    // The mov chapter track is a `data` stream: visible in `streams()` but
    // never in the track list (mirroring mpv `add_new_streams`).
    assert!(
        demux.streams().len() > demux.tracks().len(),
        "chapter data stream must inflate streams() but not tracks() \
         (streams={}, tracks={})",
        demux.streams().len(),
        demux.tracks().len()
    );
    assert!(
        demux.tracks().iter().all(|t| matches!(
            t.kind,
            TrackKind::Audio | TrackKind::Video | TrackKind::Subtitle
        )),
        "track list holds only A/V/S kinds (got {:?})",
        demux.tracks()
    );

    eprintln!("PASS chapters={chapters:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
