//! A/V sync round-trip (Phase 2c capstone): decode real audio → buffer in a
//! PTS-ordered queue → drain into a null sink → derive the speaker position and
//! correct the master clock.
//!
//! This is the headless-only thing the design doc (`docs/08-audio-design.md`
//! §6) allows us to validate: the *math* of the sync layer against real decoded
//! data. Skips gracefully when the `ffmpeg` CLI or the crate's `ffmpeg` feature
//! is unavailable.

use engine_audio::{AudioBackend, NullBackend};
use engine_core::{AvSync, ClockMaster, PtsQueue};
use engine_decode::{AudioDecoder, AudioFrame};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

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

/// Decode every frame of `path`, returning them in PTS order.
fn decode_all(path: &PathBuf) -> Vec<AudioFrame> {
    let interrupt = Arc::new(AtomicBool::new(false));
    let mut dec = AudioDecoder::open(path.to_str().unwrap(), interrupt)
        .map_err(|e| e.to_string())
        .expect("open decoder");
    let mut frames = Vec::new();
    loop {
        match dec.decode_one_frame() {
            Ok(Some(f)) => frames.push(f),
            Ok(None) => break,
            Err(e) => panic!("decode failed: {e}"),
        }
    }
    frames
}

#[test]
fn decoded_audio_buffered_by_pts_and_clock_follows_speaker() {
    if !ffmpeg_available() {
        eprintln!("SKIP: no ffmpeg CLI");
        return;
    }
    let dir = std::env::temp_dir().join("engine-av-sync");
    std::fs::create_dir_all(&dir).unwrap();
    // 1 s of 48 kHz stereo sine, uncompressed PCM.
    let path = generate(
        &dir,
        "sync_1s.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
        ],
    );

    let frames = decode_all(&path);
    assert!(
        frames.len() >= 2,
        "expected several frames, got {}",
        frames.len()
    );
    let rate = frames[0].sample_rate;
    let total_samples: u64 = frames.iter().map(|f| f.nb_samples as u64).sum();

    // ── Buffer by PTS ──────────────────────────────────────────────────────
    let mut queue: PtsQueue<AudioFrame> = PtsQueue::new();
    // Deliberately feed in reverse PTS order to prove ordering by PTS, not
    // arrival (a later frame's PTS is still after the front's).
    for f in frames.iter().rev() {
        queue.push(AudioFrame {
            pts_us: f.pts_us,
            sample_rate: f.sample_rate,
            channels: f.channels,
            sample_fmt: f.sample_fmt,
            nb_samples: f.nb_samples,
            data: f.data.clone(),
            frame_number: f.frame_number,
        });
    }
    let mut prev_pts = i64::MIN;
    while let Some(f) = queue.pop_front() {
        assert!(
            f.pts_us >= prev_pts,
            "queue must drain in non-decreasing PTS order"
        );
        prev_pts = f.pts_us;
    }

    // Re-buffer in arrival order for the sink phase (the ordering check above
    // consumed the queue).
    let mut queue: PtsQueue<AudioFrame> = PtsQueue::new();
    for f in frames.into_iter() {
        queue.push(f);
    }

    // ── Sink + clock correction ────────────────────────────────────────────
    let mut sink = NullBackend::new();
    sink.init(engine_audio::AudioFormat {
        sample_rate: rate,
        channels: 2,
        format: engine_audio::SampleFormat::S16,
    })
    .unwrap();
    sink.start();

    let clock = Arc::new(engine_core::MediaClock::new());
    clock.start(Duration::from_micros(0));
    let mut sync = AvSync::new(clock.clone());
    sync.set_master(ClockMaster::Audio);

    // Drain everything into the sink and let the backend "play" it all.
    for f in queue.drain_upto(i64::MAX) {
        sync.audio_mut().on_write(f.pts_us, f.duration_seconds());
        sink.write(&f).unwrap();
    }
    let played = sink.advance(10.0);
    let expected = total_samples as f64 / rate as f64;
    assert!(
        (played - expected).abs() < 1e-3,
        "sink should consume the whole file: played {played:.4}s vs expected {expected:.4}s (total {total_samples} @ {rate})"
    );
    // Sink drained → delay 0 → speaker PTS == end of the stream.
    sync.audio_mut()
        .set_sink_delay(sink.get_state().delay_seconds);
    assert!(sync.audio().sink_delay_seconds().abs() < 1e-9);

    let written_end = sync.audio().written_pts_us();
    let expected_end = (total_samples as f64 / rate as f64 * 1e6) as i64;
    assert!(
        (written_end - expected_end).abs() < 1_000,
        "written end {written_end} ≈ {expected_end}"
    );
    assert_eq!(sync.playing_audio_pts_us(), written_end);

    // Master audio + zero delay → the speaker is at the end of the stream, so
    // clock correction pulls the master clock there.
    sync.correct_clock();
    let now = clock.now_us();
    assert!(
        (now - written_end).abs() <= engine_core::sync::SYNC_TOLERANCE_US,
        "clock should follow the speaker to {written_end}, got {now}"
    );
}

#[test]
fn sink_delay_pulls_speaker_back_and_correction_reanchors_clock() {
    if !ffmpeg_available() {
        eprintln!("SKIP: no ffmpeg CLI");
        return;
    }
    let dir = std::env::temp_dir().join("engine-av-sync");
    std::fs::create_dir_all(&dir).unwrap();
    let path = generate(
        &dir,
        "sync_delay.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:sample_rate=48000:duration=1",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
        ],
    );
    let frames = decode_all(&path);
    let rate = frames[0].sample_rate;
    let total_samples: u64 = frames.iter().map(|f| f.nb_samples as u64).sum();

    let mut sink = NullBackend::new();
    sink.init(engine_audio::AudioFormat {
        sample_rate: rate,
        channels: 1,
        format: engine_audio::SampleFormat::S16,
    })
    .unwrap();

    let clock = Arc::new(engine_core::MediaClock::new());
    clock.start(Duration::from_micros(0));
    let mut sync = AvSync::new(clock.clone());
    sync.set_master(ClockMaster::Audio);

    for f in &frames {
        sync.audio_mut().on_write(f.pts_us, f.duration_seconds());
        sink.write(f).unwrap();
    }

    // Half the file is still buffered in the sink → speaker is at 0.5 s.
    let half = total_samples as f64 / rate as f64 / 2.0;
    sync.audio_mut().set_sink_delay(half);
    let expected_speaker = ((total_samples as f64 / rate as f64 - half) * 1_000_000.0) as i64;
    assert_eq!(sync.playing_audio_pts_us(), expected_speaker);

    // Clock thinks it's at end-of-file (0.0-based it has run to written_end) —
    // large desync → correction re-anchors it to the speaker position.
    sync.correct_clock();
    let now = clock.now_us();
    assert!(
        (now - expected_speaker).abs() <= engine_core::sync::SYNC_TOLERANCE_US,
        "clock should follow the speaker, got {now}, speaker {expected_speaker}"
    );
}

// ── Audible-backend delay shape (box-gated, A1) ──────────────────────────────
//
// Box runbook: `docs/18-live-environment-tests.md` §7 (A1) + §12 V6/V10.
// This is the `delay > 0` assertion shape the box runs against the real
// audible backend selected by `open_default_backend` (cpal interim today,
// PipeWire/WASAPI/AUHAL when those features are on). Headless runs select
// `NullBackend` (no device ⇒ silence by design) and SKIP-clean: a null sink
// drains instantly, so `delay > 0` is unprovable without hardware and must
// never fail here.
//
// Box command (cpal interim):
// ```sh
// cargo test -p engine-audio --features cpal-output,ffmpeg --test av_sync_roundtrip audible_backend
// ```
// Expected on the box: backend name is not `"null"`, queued frames report
// `delay_seconds > 0` while playing, and `AvSync` derives a speaker PTS
// behind the written end (the V6 revalidation: device-delay correction
// proven against a non-null sink). Fixture recipe: the sine WAVs generated
// above (no binaries committed).
#[test]
fn audible_backend_reports_positive_delay_while_playing() {
    use engine_audio::AudioBackend;

    if !ffmpeg_available() {
        eprintln!("SKIP: no ffmpeg CLI");
        return;
    }
    let mut backend = engine_audio::open_default_backend();
    if backend.name() == "null" {
        eprintln!(
            "SKIP: audible proof is box-gated (docs/18 §7 A1, §12 V6): \
             no output device selected an audible backend on this machine"
        );
        return;
    }
    eprintln!("audible backend under test: {}", backend.name());
    let adopted = backend
        .init(engine_audio::AudioFormat {
            sample_rate: 48000,
            channels: 2,
            format: engine_audio::SampleFormat::S16,
        })
        .expect("box backend must init");
    assert_eq!(adopted.channels, 2);

    // Queue 0.5 s of silence-tagged synthetic audio without starting: the
    // delay must already be positive (samples in device + on the wire,
    // `docs/08-audio-design.md` §4), deterministically, with no race.
    let n = 48_000u32 / 2;
    let frame = AudioFrame {
        pts_us: 0,
        sample_rate: 48000,
        channels: 2,
        sample_fmt: engine_audio::SampleFormat::S16.av_value(),
        nb_samples: n,
        data: vec![0u8; (n * 2 * 2) as usize],
        frame_number: 0,
    };
    let dur = frame.duration_seconds();
    backend.write(&frame).expect("write must queue");
    backend.start();
    let st = backend.get_state();
    assert!(
        st.delay_seconds > 0.0,
        "audible backend must report delay > 0 while playing, got {}",
        st.delay_seconds
    );
    // Speaker PTS = written end − delay: strictly behind the written end.
    let written_end_us = (dur * 1_000_000.0) as i64;
    let speaker_us = written_end_us - (st.delay_seconds * 1_000_000.0) as i64;
    assert!(
        speaker_us < written_end_us,
        "speaker ({speaker_us}) must trail written end ({written_end_us})"
    );
    eprintln!(
        "audible delay = {:.6}s, speaker trails by {} µs",
        st.delay_seconds,
        written_end_us - speaker_us
    );
    backend.reset();
    backend.uninit();
}
