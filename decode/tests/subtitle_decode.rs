//! Subtitle-decode tests: `SubtitleDecoder` over ffmpeg-generated fixtures
//! plus the pure timing/text/bitmap helpers (no FFmpeg needed).
//!
//! Fixtures are generated at test time with the `ffmpeg` CLI into a
//! pid-namespaced temp dir (never committed) and cover the text paths (SRT,
//! ASS in Matroska). Bitmap (PGS/DVB) live-decode stays box-gated: the
//! palette-expansion and rect-compositing math it depends on is covered here
//! on synthetic bytes. Skips gracefully when the `ffmpeg` CLI or the crate's
//! `ffmpeg` feature is unavailable (same convention as `audio_decode.rs`).

use engine_decode::subtitle::{
    composite_bitmap_rects, expand_paletted_rect, pick_text_payload, resolve_event_timing,
    DecodedBitmap, DecodedSubtitle, DecodedSubtitlePayload, SubtitleDecoder, SubtitleError,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

// ── Fixture helpers (mirror audio_decode.rs) ─────────────────────────────────

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn fixture_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("engine_subdec_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_text(dir: &PathBuf, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

/// Mux lavfi video with an external subtitle file into Matroska.
fn mux(dir: &PathBuf, subs: &PathBuf, sub_codec: &str, out: &str, duration: u32) -> PathBuf {
    let path = dir.join(out);
    let src = format!("testsrc=size=160x120:rate=10:duration={duration}");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            src.as_str(),
            "-i",
            subs.to_str().unwrap(),
        ])
        .args(["-map", "0:v", "-map", "1"])
        .args(["-c:v", "libx264", "-preset", "veryfast"])
        .args(["-c:s", sub_codec])
        .arg(path.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    assert!(
        status.status.success(),
        "ffmpeg subtitle mux failed ({sub_codec}): {}",
        String::from_utf8_lossy(&status.stderr)
    );
    path
}

fn open_decoder(path: &PathBuf) -> Result<SubtitleDecoder, String> {
    let interrupt = Arc::new(AtomicBool::new(false));
    SubtitleDecoder::open(path.to_str().unwrap(), interrupt).map_err(|e| e.to_string())
}

fn is_not_built(e: &str) -> bool {
    e.contains("without the 'ffmpeg' feature")
}

fn decode_all(path: &PathBuf) -> Result<Vec<DecodedSubtitle>, String> {
    let mut dec = open_decoder(path)?;
    let mut events = Vec::new();
    loop {
        match dec.decode_one_event() {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) => break,
            Err(e) => return Err(format!("decode failed: {e}")),
        }
    }
    Ok(events)
}

const SRT_CUES: &str = concat!(
    "1\n",
    "00:00:01,000 --> 00:00:02,000\n",
    "hello one\n",
    "\n",
    "2\n",
    "00:00:02,500 --> 00:00:03,500\n",
    "second line\n",
    "\n",
    "3\n",
    "00:00:03,600 --> 00:00:03,900\n",
    "final\n",
);

const ASS_CUES: &str = concat!(
    "[Script Info]\n",
    "ScriptType: v4.00+\n",
    "PlayResX: 640\n",
    "PlayResY: 360\n",
    "\n",
    "[V4+ Styles]\n",
    "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
    "Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n",
    "\n",
    "[Events]\n",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,ass hello\n",
    "Dialogue: 0,0:00:02.50,0:00:03.50,Default,,0,0,0,,second ass line\n",
);

fn text_of(ev: &DecodedSubtitle) -> &str {
    match &ev.payload {
        DecodedSubtitlePayload::Text(s) => s,
        DecodedSubtitlePayload::Bitmap(_) => panic!("expected text payload, got bitmap"),
    }
}

// ── Integration: SRT in Matroska ─────────────────────────────────────────────

/// Three SRT cues muxed into MKV must decode to three timed text events.
#[test]
fn srt_events_decode_with_text_and_timing() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    let dir = fixture_dir("srt");
    let subs = write_text(&dir, "cues.srt", SRT_CUES);
    let clip = mux(&dir, &subs, "srt", "srt.mkv", 4);
    let events = match decode_all(&clip) {
        Ok(e) => e,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    assert_eq!(events.len(), 3, "one event per cue, got {events:?}");
    let wants = [
        ("hello one", 1_000_000, 2_000_000),
        ("second line", 2_500_000, 3_500_000),
        ("final", 3_600_000, 3_900_000),
    ];
    let mut prev_start = i64::MIN;
    for (ev, (want_text, s, e)) in events.iter().zip(wants) {
        assert!(
            text_of(ev).contains(want_text),
            "cue text mismatch: {:?}",
            text_of(ev)
        );
        assert!(
            (s - 100_000..=s + 100_000).contains(&ev.start_us),
            "start {} outside ±100ms of {s}",
            ev.start_us
        );
        assert!(
            (e - 100_000..=e + 100_000).contains(&ev.end_us),
            "end {} outside ±100ms of {e}",
            ev.end_us
        );
        assert!(
            ev.is_valid(),
            "decoded event must satisfy the carrier invariant"
        );
        assert!(ev.start_us >= prev_start, "starts must be monotonic");
        prev_start = ev.start_us;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// ASS cues must arrive as dialogue-line text on the libass path.
#[test]
fn ass_events_decode_as_dialogue_lines() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    let dir = fixture_dir("ass");
    let subs = write_text(&dir, "cues.ass", ASS_CUES);
    let clip = mux(&dir, &subs, "ass", "ass.mkv", 4);
    let events = match decode_all(&clip) {
        Ok(e) => e,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    assert_eq!(events.len(), 2, "one event per dialogue, got {events:?}");
    assert!(
        text_of(&events[0]).contains("ass hello"),
        "first dialogue: {:?}",
        text_of(&events[0])
    );
    assert!(
        text_of(&events[1]).contains("second ass line"),
        "second dialogue: {:?}",
        text_of(&events[1])
    );
    assert!((900_000..=1_100_000).contains(&events[0].start_us));
    assert!((1_900_000..=2_100_000).contains(&events[0].end_us));

    let _ = std::fs::remove_dir_all(&dir);
}

/// A container with no subtitle stream must fail with the dedicated error.
#[test]
fn video_only_container_reports_no_subtitle_stream() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    let dir = fixture_dir("nosub");
    let clip = dir.join("video_only.mp4");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
        ])
        .args(["-c:v", "libx264", "-preset", "veryfast"])
        .arg(clip.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    assert!(status.status.success());

    let interrupt = Arc::new(AtomicBool::new(false));
    match SubtitleDecoder::open(clip.to_str().unwrap(), interrupt) {
        Err(SubtitleError::NoSubtitleStream { .. }) => {}
        Err(e) if is_not_built(&e.to_string()) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
        }
        Ok(_) => panic!("video-only container must not open a SubtitleDecoder"),
        Err(e) => panic!("expected NoSubtitleStream, got {e}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Seek resumes decode from the target (stale-event discard is the render
/// thread's job per the FEED SPEC; decode just restarts the packet feed).
#[test]
fn subtitle_decoder_seek_resumes_after_target() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg CLI not available on this machine");
        return;
    }
    let dir = fixture_dir("seek");
    let subs = write_text(&dir, "cues.srt", SRT_CUES);
    let clip = mux(&dir, &subs, "srt", "seek.mkv", 4);
    let mut dec = match open_decoder(&clip) {
        Ok(d) => d,
        Err(e) if is_not_built(&e) => {
            eprintln!("SKIP: crate built without the 'ffmpeg' feature");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    dec.seek(2_500_000).expect("seek must succeed");
    let mut after = Vec::new();
    loop {
        match dec.decode_one_event() {
            Ok(Some(ev)) => after.push(ev),
            Ok(None) => break,
            Err(e) => panic!("post-seek decode failed: {e}"),
        }
    }
    assert!(
        after.iter().any(|e| e.start_us >= 2_000_000),
        "post-seek feed must reach the later cues: {after:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ── Pure helpers (run in every build: no FFmpeg, no fixtures) ───────────────

#[test]
fn timing_prefers_display_end_over_packet_end() {
    // Ordered, bounded display times win over the packet end.
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 100, 1_100, Some(9_999_999)),
        Some((1_100_000, 2_100_000))
    );
    // Unknown end (UINT32_MAX sentinel): packet end is the fallback.
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 0, u32::MAX, Some(2_000_000)),
        Some((1_000_000, 2_000_000))
    );
    // Inverted display end: packet end is the fallback.
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 500, 100, Some(3_000_000)),
        Some((1_500_000, 3_000_000))
    );
}

#[test]
fn timing_rejects_undisplayable_ranges() {
    // Unknown base (decoder PTS and packet PTS both unset).
    assert_eq!(resolve_event_timing(None, 0, 1_000, Some(2_000_000)), None);
    // No end from either source.
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 0, u32::MAX, None),
        None
    );
    // End at or before start.
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 0, u32::MAX, Some(1_000_000)),
        None
    );
    assert_eq!(
        resolve_event_timing(Some(1_000_000), 0, u32::MAX, Some(500_000)),
        None
    );
}

#[test]
fn text_payload_prefers_ass_and_rejects_empty() {
    let ass = vec!["Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,hi".to_owned()];
    let plain = vec!["hi".to_owned()];
    assert_eq!(pick_text_payload(&ass, &plain), Some(ass[0].clone()));
    assert_eq!(
        pick_text_payload(&[], &plain),
        Some("hi".to_owned()),
        "no ASS lines: plain-text fallback"
    );
    let multi = vec!["a".to_owned(), "b".to_owned()];
    assert_eq!(pick_text_payload(&[], &multi), Some("a\nb".to_owned()));
    assert_eq!(pick_text_payload(&[], &[]), None);
    assert_eq!(
        pick_text_payload(&[String::new()], &[String::new()]),
        None,
        "empty strings display nothing and must be dropped"
    );
}

fn bitmap(x: i32, y: i32, w: u32, h: u32, bgra: Vec<u8>) -> DecodedBitmap {
    DecodedBitmap { x, y, w, h, bgra }
}

#[test]
fn palette_expansion_premultiplies_bgra() {
    // 2x1 rect, stride 2: indices [0, 3]; palette RGBA entries:
    // opaque red, half-alpha green, transparent, opaque white.
    let palette: Vec<u8> = vec![
        255, 0, 0, 255, // 0: opaque red
        0, 255, 0, 128, // 1: half green
        0, 0, 0, 0, // 2: transparent
        255, 255, 255, 255, // 3: opaque white
    ];
    let out = expand_paletted_rect(2, 1, &[0, 3], 2, &palette, 4).expect("valid rect");
    // Red opaque → BGRA [0,0,255,255]; white → [255,255,255,255].
    assert_eq!(&out[..4], &[0, 0, 255, 255]);
    assert_eq!(&out[4..8], &[255, 255, 255, 255]);

    // Half-alpha green (0,255,0,128) premultiplies to (0,128,0,128).
    let out = expand_paletted_rect(1, 1, &[1], 1, &palette, 4).expect("valid rect");
    assert_eq!(&out[..4], &[0, 128, 0, 128]);

    // Out-of-range index paints transparent instead of reading OOB.
    let out = expand_paletted_rect(1, 1, &[9], 1, &palette, 4).expect("hostile index");
    assert_eq!(&out[..4], &[0, 0, 0, 0]);
}

#[test]
fn palette_expansion_rejects_hostile_input() {
    let palette = vec![255u8; 4];
    assert!(expand_paletted_rect(0, 1, &[0], 1, &palette, 1).is_none());
    assert!(expand_paletted_rect(1, 0, &[0], 1, &palette, 1).is_none());
    assert!(expand_paletted_rect(1, 1, &[0], 1, &palette, 0).is_none());
    assert!(expand_paletted_rect(1, 1, &[0], 1, &palette, 257).is_none());
    assert!(expand_paletted_rect(1, 1, &[0], 1, &[], 1).is_none());
    assert!(expand_paletted_rect(2, 1, &[0], 1, &palette, 1).is_none());
    assert!(expand_paletted_rect(1, 1, &[], 1, &palette, 1).is_none());
}

#[test]
fn composite_unions_rects_with_paint_order() {
    // Opaque red 2x2 at (0,0); opaque green 2x2 at (1,1): union is 3x3.
    let red = bitmap(0, 0, 2, 2, vec![0u8, 0, 255, 255].repeat(4));
    let green = bitmap(1, 1, 2, 2, vec![0u8, 255, 0, 255].repeat(4));
    let canvas = composite_bitmap_rects(&[red, green]).expect("union canvas");
    assert_eq!((canvas.x, canvas.y, canvas.w, canvas.h), (0, 0, 3, 3));
    let px = |x: usize, y: usize| -> [u8; 4] {
        let o = (y * 3 + x) * 4;
        [
            canvas.bgra[o],
            canvas.bgra[o + 1],
            canvas.bgra[o + 2],
            canvas.bgra[o + 3],
        ]
    };
    assert_eq!(px(0, 0), [0, 0, 255, 255], "first rect keeps its corner");
    assert_eq!(px(2, 2), [0, 255, 0, 255], "second rect extends the canvas");
    assert_eq!(px(1, 1), [0, 255, 0, 255], "later rect paints over earlier");
    assert_eq!(px(2, 0), [0, 0, 0, 0], "untouched canvas stays transparent");
}

#[test]
fn composite_handles_negative_origins_and_invalid_rects() {
    // Rect hanging off the top-left: canvas origin stays negative (the
    // renderer clips); the visible bytes shift accordingly.
    let r = bitmap(-2, -1, 4, 4, vec![9u8; 64]);
    let canvas = composite_bitmap_rects(&[r]).expect("negative origin");
    assert_eq!((canvas.x, canvas.y, canvas.w, canvas.h), (-2, -1, 4, 4));
    assert_eq!(canvas.bgra, vec![9u8; 64]);

    // Invalid rects are skipped per-rect; all-invalid is None.
    let bad = bitmap(0, 0, 2, 2, vec![0u8; 4]); // needs 16 bytes
    assert!(composite_bitmap_rects(&[bad.clone()]).is_none());
    assert!(composite_bitmap_rects(&[]).is_none());
    let good = bitmap(5, 5, 1, 1, vec![1, 2, 3, 255]);
    let canvas = composite_bitmap_rects(&[bad, good]).expect("best-effort per rect");
    assert_eq!((canvas.x, canvas.y, canvas.w, canvas.h), (5, 5, 1, 1));
}

#[test]
fn decoded_event_validity_mirrors_carrier() {
    let text = DecodedSubtitle {
        start_us: 1_000,
        end_us: 2_000,
        payload: DecodedSubtitlePayload::Text("hi".into()),
    };
    assert!(text.is_valid());
    assert!(text.is_active_at(1_000));
    assert!(text.is_active_at(1_999));
    assert!(!text.is_active_at(2_000));
    assert!(
        !DecodedSubtitle {
            start_us: 2_000,
            end_us: 2_000,
            payload: DecodedSubtitlePayload::Text("hi".into())
        }
        .is_valid(),
        "zero duration is undisplayable"
    );
    assert!(
        !DecodedSubtitle {
            start_us: 0,
            end_us: 1_000,
            payload: DecodedSubtitlePayload::Bitmap(bitmap(0, 0, 2, 2, vec![0u8; 4])),
        }
        .is_valid(),
        "mismatched bitmap bytes are undisplayable"
    );
}
