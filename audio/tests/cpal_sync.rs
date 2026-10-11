//! A/V-sync proof scaffolding for the interim cpal path (Track D).
//!
//! Headless part (always runs with `cpal-output`): synthetic decoded frames
//! are driven through the exact [`OutputPipeline`](engine_audio::OutputPipeline)
//! queue + delay math the live [`CpalBackend`](engine_audio::CpalBackend) uses,
//! and the [`AvSync`](engine_core::AvSync) clock-correction policy is asserted
//! against it — the `av_sync_roundtrip` shape, with the cpal device-rate queue
//! as the sink. This proves the sync *math* within the 40 ms design tolerance
//! ([`SYNC_TOLERANCE_US`](engine_core::sync::SYNC_TOLERANCE_US)), never audible
//! output.
//!
//! Live part (graceful skip): when an output device enumerates, a real
//! `CpalBackend` is opened, fed, and reset; on a headless VM this section
//! skips exactly like `cpal_probe`. Audible output itself can only be proven
//! on the Windows box (transducer-level proof per `docs/21` Track D).
//!
//! This target is `required-features = ["cpal-output"]`, so it compiles only
//! when the feature is on. No ffmpeg CLI or media file is needed.

use engine_audio::{
    AudioBackend, AudioFormat, CpalBackend, OutputPipeline, SampleFormat,
    open_default_backend, probe_output_devices,
};
use engine_core::sync::SYNC_TOLERANCE_US;
use engine_core::{AvSync, ClockMaster};
use engine_decode::AudioFrame;
use std::time::Duration;

const SRC_RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
const FRAME_SAMPLES: u32 = 1024;
/// 46 × 1024 = 47104 samples ≈ 0.981 s of audio.
const N_FRAMES: usize = 46;

/// One interleaved f32 stereo frame of 440 Hz sine, `index`-th in the stream.
fn sine_frame(index: usize) -> AudioFrame {
    let start_sample = index * FRAME_SAMPLES as usize;
    let mut data = Vec::with_capacity(FRAME_SAMPLES as usize * 8);
    for i in 0..FRAME_SAMPLES as usize {
        let t = (start_sample + i) as f32 / SRC_RATE as f32;
        let v = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
        data.extend_from_slice(&v.to_ne_bytes());
        data.extend_from_slice(&v.to_ne_bytes());
    }
    AudioFrame {
        pts_us: (start_sample as u64 * 1_000_000 / SRC_RATE as u64) as i64,
        sample_rate: SRC_RATE,
        channels: CHANNELS,
        sample_fmt: SampleFormat::Float.av_value(),
        nb_samples: FRAME_SAMPLES,
        data,
        frame_number: index as u64,
    }
}

fn total_samples() -> u64 {
    N_FRAMES as u64 * FRAME_SAMPLES as u64
}

/// Push the whole synthetic stream through `pipe`, reporting each frame to
/// `sync` exactly as the playback layer would (mpv `ao->pts` bookkeeping).
fn feed_all(pipe: &mut OutputPipeline, sync: &mut AvSync) {
    for i in 0..N_FRAMES {
        let f = sine_frame(i);
        sync.audio_mut()
            .on_write(f.pts_us, f.duration_seconds());
        pipe.push_frame(&f).unwrap();
    }
}

/// Consume `frames` device-rate frames from the pipeline, as cpal callbacks
/// would. Returns the delay the backend would now report.
fn play_frames(pipe: &mut OutputPipeline, frames: u64, channels: usize) -> f64 {
    let mut out = vec![0.0f32; frames as usize * channels];
    pipe.fill(&mut out);
    pipe.delay_seconds(0)
}

#[test]
fn pipeline_sink_delay_drives_clock_correction_within_tolerance() {
    // Device rate == source rate: fast path, sample-exact accounting.
    let mut pipe = OutputPipeline::new(SRC_RATE, CHANNELS as usize);
    let clock = std::sync::Arc::new(engine_core::MediaClock::new());
    clock.start(Duration::from_micros(0));
    let mut sync = AvSync::new(clock.clone());
    sync.set_master(ClockMaster::Audio);

    feed_all(&mut pipe, &mut sync);
    assert_eq!(pipe.produced_frames(), total_samples());
    let full_delay = pipe.delay_seconds(0);
    let expected_full = total_samples() as f64 / SRC_RATE as f64;
    assert!(
        (full_delay - expected_full).abs() < 1e-9,
        "full-stream delay {full_delay} != {expected_full}"
    );

    // Simulate the device playing everything: delay drains to 0, the speaker
    // reaches end-of-stream, and correction re-anchors the clock there.
    sync.audio_mut().set_sink_delay(full_delay);
    let delay = play_frames(&mut pipe, total_samples(), CHANNELS as usize);
    assert_eq!(pipe.queued_frames(), 0);
    sync.audio_mut().set_sink_delay(delay);
    assert!(delay.abs() < 1e-9);

    let written_end = sync.audio().written_pts_us();
    let expected_end = (total_samples() as f64 / SRC_RATE as f64 * 1e6) as i64;
    assert!(
        (written_end - expected_end).abs() <= 1_000,
        "written end {written_end} ≈ {expected_end}"
    );
    assert_eq!(sync.playing_audio_pts_us(), written_end);

    sync.correct_clock();
    let now = clock.now_us();
    assert!(
        (now - written_end).abs() <= SYNC_TOLERANCE_US,
        "clock should follow the speaker to {written_end}, got {now}"
    );
}

#[test]
fn partial_playback_leaves_sync_within_tolerance() {
    let mut pipe = OutputPipeline::new(SRC_RATE, CHANNELS as usize);
    let clock = std::sync::Arc::new(engine_core::MediaClock::new());
    clock.start(Duration::from_micros(0));
    let mut sync = AvSync::new(clock.clone());
    sync.set_master(ClockMaster::Audio);

    feed_all(&mut pipe, &mut sync);

    // Device plays half the stream; the other half is still buffered.
    let half = total_samples() / 2;
    let delay = play_frames(&mut pipe, half, CHANNELS as usize);
    sync.audio_mut().set_sink_delay(delay);
    let expected_speaker =
        ((total_samples() - half) as f64 / SRC_RATE as f64 * 1_000_000.0) as i64;
    let speaker = sync.playing_audio_pts_us();
    assert!(
        (speaker - expected_speaker).abs() <= 1_000,
        "speaker {speaker} ≈ {expected_speaker} (integer-µs PTS rounding)"
    );

    // Clock (near 0) is far from the speaker (~0.49 s) → correction fires and
    // lands within the 40 ms lipsync tolerance, not sample-exact.
    sync.correct_clock();
    let now = clock.now_us();
    assert!(
        (now - expected_speaker).abs() <= SYNC_TOLERANCE_US,
        "clock should follow the speaker, got {now}, speaker {expected_speaker}"
    );
    // And the residual desync the video pipeline would slave from is bounded.
    assert!(sync.desync_seconds().abs() <= SYNC_TOLERANCE_US as f64 / 1e6);
}

#[test]
fn resampled_sink_stays_within_sync_tolerance() {
    // Device runs at 44.1 kHz against 48 kHz source: the rubato path.
    const DEV_RATE: u32 = 44_100;
    let mut pipe = OutputPipeline::new(DEV_RATE, CHANNELS as usize);
    let clock = std::sync::Arc::new(engine_core::MediaClock::new());
    clock.start(Duration::from_micros(0));
    let mut sync = AvSync::new(clock.clone());
    sync.set_master(ClockMaster::Audio);

    feed_all(&mut pipe, &mut sync);
    let produced = pipe.produced_frames();
    let ideal = total_samples() as f64 * DEV_RATE as f64 / SRC_RATE as f64;
    assert!(
        (produced as f64 - ideal).abs() < 1500.0,
        "produced {produced} vs ideal {ideal:.0}"
    );
    // Delay math is over the *device* rate.
    let delay = pipe.delay_seconds(0);
    assert!((delay - produced as f64 / DEV_RATE as f64).abs() < 1e-9);

    // Play the resampled stream to the end; the speaker still lands at the
    // source-stream end (same wall duration, modulo resampler rounding), and
    // correction stays inside tolerance.
    sync.audio_mut().set_sink_delay(delay);
    let delay = play_frames(&mut pipe, produced, CHANNELS as usize);
    sync.audio_mut().set_sink_delay(delay);
    sync.correct_clock();
    let speaker = sync.playing_audio_pts_us();
    let expected_end = (total_samples() as f64 / SRC_RATE as f64 * 1e6) as i64;
    assert!(
        (speaker - expected_end).abs() <= SYNC_TOLERANCE_US,
        "resampled speaker {speaker} vs source end {expected_end}"
    );
    assert!(sync.desync_seconds().abs() <= SYNC_TOLERANCE_US as f64 / 1e6);
}

#[test]
fn live_cpal_backend_feeds_or_skips_gracefully() {
    // Selection agrees with probing: no device → null, device → cpal.
    let devices = probe_output_devices();
    let backend = open_default_backend();
    if devices.is_empty() {
        eprintln!("SKIP: no cpal output devices on this machine (headless)");
        assert_eq!(backend.name(), "null");
        return;
    }
    assert_eq!(backend.name(), "cpal");

    let mut backend = backend;
    let adopted = match backend.init(AudioFormat {
        sample_rate: SRC_RATE,
        channels: CHANNELS,
        format: SampleFormat::Float,
    }) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("SKIP: cpal device went away at init: {e}");
            return;
        }
    };
    eprintln!("cpal adopted: {adopted}");
    // Feed a few frames through the real backend (any source format converts
    // on the fly); this proves the write path, not audible output.
    for i in 0..4 {
        if let Err(e) = backend.write(&sine_frame(i)) {
            eprintln!("SKIP: cpal write failed (device busy?): {e}");
            return;
        }
    }
    backend.start();
    let st = backend.get_state();
    assert!(st.playing);
    assert!(st.delay_seconds >= 0.0);
    // Seek analog: reset returns to the post-init state.
    backend.reset();
    let st = backend.get_state();
    assert!(!st.playing);
    assert_eq!(st.delay_seconds, 0.0);
    assert_eq!(st.queued_samples, 0);
    // Concrete-type path as well (exercises CpalBackend directly).
    let mut direct = CpalBackend::new();
    assert_eq!(direct.name(), "cpal");
    let _ = direct.init(AudioFormat {
        sample_rate: SRC_RATE,
        channels: CHANNELS,
        format: SampleFormat::S16,
    });
}
