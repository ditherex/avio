//! SAR/DAR coverage: an anamorphic clip must report its sample aspect ratio
//! at both the stream and frame level, and 1:1 content must stay untouched.
//!
//! Regression test for the stretched-1080x1080-WebM symptom: the engine read
//! SAR nowhere (zero `sample_aspect` hits), so any SAR≠1:1 file presented at
//! container w×h. mpv flows `AVFrame.sample_aspect_ratio` verbatim into
//! `mp_image_params.p_w/p_h` (`../mpv/video/mp_image.c:1102-1103`) and derives
//! every display size from `mp_image_params_get_dsize` (`:779-795`).
//!
//! Fixtures are generated with the `ffmpeg` CLI (same pattern as
//! `format_coverage.rs`): a 160×120 VP9/WebM at SAR 4:3 (the box codec —
//! Matroska stores display dims, so FFmpeg reports the rounded 213:160 pair)
//! plus a 1:1 VP9 control. Missing CLI or a stub (`--no-default-features`)
//! build skips, never fails.

use engine_decode::demux::Demuxer;
use engine_decode::{fit_content_rect, HwAccelKind, HwSurfaceHandle, VideoDecoder};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn ffmpeg_cli() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn has_encoder(name: &str) -> bool {
    let out = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output();
    let Ok(out) = out else { return false };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some(name))
}

fn fixture_dir() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    dir.push("target");
    dir.push("tmp");
    dir.push(format!("sar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("fixture dir");
    dir
}

/// Generate a 1s 10fps VP9/WebM clip; `setsar` is `None` for the 1:1 control.
fn generate(dir: &PathBuf, name: &str, setsar: Option<&str>) -> Result<PathBuf, String> {
    let out = dir.join(format!("{name}.webm"));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc=size=160x120:rate=10:duration=1"]);
    if let Some(sar) = setsar {
        cmd.args(["-vf", &format!("setsar={sar}")]);
    }
    let status = cmd
        .args(["-c:v", "libvpx-vp9", "-b:v", "0"])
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

fn video_stream(path: &PathBuf) -> Result<(u32, u32, i32, i32), String> {
    let interrupt = Arc::new(AtomicBool::new(false));
    let demuxer = Demuxer::open(
        path.to_str().unwrap(),
        HwAccelKind::Software,
        interrupt,
    )
    .map_err(|e| {
        if e.to_string().contains("without the 'ffmpeg' feature") {
            "SKIP: stub build".to_owned()
        } else {
            format!("demux open failed: {e}")
        }
    })?;
    let s = demuxer
        .streams()
        .iter()
        .find(|s| s.is_video)
        .ok_or_else(|| "no video stream".to_owned())?;
    Ok((s.width, s.height, s.sar.num, s.sar.den))
}

fn first_frame_sar(path: &PathBuf) -> Result<(u32, u32, i32, i32), String> {
    let interrupt = Arc::new(AtomicBool::new(false));
    let mut dec = VideoDecoder::open(
        path.to_str().unwrap(),
        HwAccelKind::Software,
        None,
        interrupt,
    )
    .map_err(|e| format!("decoder open failed: {e}"))?;
    loop {
        match dec.decode_one_frame() {
            Ok(Some(frame)) => {
                // VP9 software-decodes to a Software handle (possibly via the
                // Tier-2 YUV420P repack — SAR rides the HwFrame either way).
                assert!(
                    matches!(frame.handle, HwSurfaceHandle::Software { .. }),
                    "expected Software handle, got {:?}",
                    frame.handle
                );
                return Ok((frame.width, frame.height, frame.sar.num, frame.sar.den));
            }
            Ok(None) => return Err("decoder hit EOF with no frames".into()),
            Err(e) => return Err(format!("decode failed: {e}")),
        }
    }
}

#[test]
fn anamorphic_vp9_reports_sar_at_stream_and_frame_level() {
    if !ffmpeg_cli() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    if !has_encoder("libvpx-vp9") {
        eprintln!("SKIP: libvpx-vp9 not built into this ffmpeg");
        return;
    }
    let dir = fixture_dir();
    let path = match generate(&dir, "sar_anamorphic", Some("4/3")) {
        Ok(p) => p,
        Err(e) if e.contains("SKIP") => {
            eprintln!("{e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    // Stream level: 160x120 storage, 213:160 SAR (Matroska display-width
    // rounding of 4:3 — verified with ffprobe against ffmpeg 7.1.1).
    let (w, h, num, den) = match video_stream(&path) {
        Ok(v) => v,
        Err(e) if e.contains("SKIP") => {
            eprintln!("{e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!((w, h), (160, 120));
    assert_eq!((num, den), (213, 160), "stream SAR mismatch");

    // Frame level: the decoded HwFrame carries the same pair.
    let (fw, fh, fnum, fden) = first_frame_sar(&path).expect("decode first frame");
    assert_eq!((fw, fh), (160, 120));
    assert_eq!((fnum, fden), (213, 160), "frame SAR mismatch");

    // DAR chain: 160x120 at 213:160 displays as 213x120; in a 160x120
    // backbuffer the width fits and the height pillarbars:
    // h = 120*160/213 = 90 (floor), y0 = (120-90)/2 = 15.
    let sar = engine_decode::SampleAspectRatio { num, den };
    assert_eq!(sar.display_size(w, h), (213, 120));
    assert_eq!(fit_content_rect(213, 120, 160, 120), (0, 15, 160, 105));
}

#[test]
fn square_pixel_vp9_is_unchanged() {
    if !ffmpeg_cli() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    if !has_encoder("libvpx-vp9") {
        eprintln!("SKIP: libvpx-vp9 not built into this ffmpeg");
        return;
    }
    let dir = fixture_dir();
    let path = generate(&dir, "sar_control", None).expect("generate 1:1 control");

    // 1:1 behaviour golden vector: SAR is 1:1 (or unspecified on builds that
    // report none) and the DAR chain is the identity — the present path must
    // behave byte-identically to before for this content.
    let (w, h, num, den) = match video_stream(&path) {
        Ok(v) => v,
        Err(e) if e.contains("SKIP") => {
            eprintln!("{e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!((w, h), (160, 120));
    assert!(
        (num, den) == (1, 1) || (num, den) == (0, 0),
        "control SAR must be 1:1 or unspecified, got {num}:{den}"
    );
    let sar = engine_decode::SampleAspectRatio { num, den };
    assert_eq!(sar.display_size(w, h), (w, h));
    assert_eq!(fit_content_rect(w, h, w, h), (0, 0, w, h));

    let (fw, fh, fnum, fden) = first_frame_sar(&path).expect("decode first frame");
    assert_eq!((fw, fh), (160, 120));
    let fsar = engine_decode::SampleAspectRatio {
        num: fnum,
        den: fden,
    };
    assert_eq!(fsar.display_size(fw, fh), (fw, fh));
}
