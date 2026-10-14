use super::*;
use crate::{AudioBackend, AudioError, AudioFormat, SampleFormat};

fn mix(rate: u32, ch: u32) -> WasapiMixFormat {
    WasapiMixFormat {
        sample_rate: rate,
        channels: ch,
        bits_per_sample: 32,
        is_float: true,
    }
}

fn req(rate: u32, ch: u32) -> AudioFormat {
    AudioFormat {
        sample_rate: rate,
        channels: ch,
        format: SampleFormat::S16,
    }
}

fn cand(rate: u32, ch: u32, bits: u16, float: bool) -> ExclusiveCandidate {
    ExclusiveCandidate {
        sample_rate: rate,
        channels: ch,
        bits_per_sample: bits,
        is_float: float,
    }
}

// ── shared negotiation ───────────────────────────────────────────

#[test]
fn shared_exact_match_adopts_mix_rate_with_requested_channels() {
    let adopted = negotiate_shared(req(44_100, 2), mix(48_000, 2), true).unwrap();
    // WASAPI performs no resampling: the mix rate always wins (mpv
    // `find_formats_shared`); the probed channel count is kept.
    assert_eq!(adopted.sample_rate, 48_000);
    assert_eq!(adopted.channels, 2);
    assert_eq!(adopted.format, SampleFormat::Float);
}

#[test]
fn shared_channel_probe_rejection_falls_back_to_mix_channels() {
    let adopted = negotiate_shared(req(48_000, 6), mix(48_000, 2), false).unwrap();
    assert_eq!(adopted.channels, 2);
    assert_eq!(adopted.sample_rate, 48_000);
}

#[test]
fn shared_rejects_degenerate_requests_and_mix() {
    assert!(matches!(
        negotiate_shared(req(0, 2), mix(48_000, 2), true),
        Err(AudioError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        negotiate_shared(req(48_000, 0), mix(48_000, 2), true),
        Err(AudioError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        negotiate_shared(req(48_000, 2), mix(0, 2), true),
        Err(AudioError::Init(_))
    ));
}

#[test]
fn shared_integer_mix_adopts_integer_format() {
    let int_mix = WasapiMixFormat {
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 16,
        is_float: false,
    };
    let adopted = negotiate_shared(req(48_000, 2), int_mix, true).unwrap();
    assert_eq!(adopted.format, SampleFormat::S16);
}

// ── exclusive negotiation ────────────────────────────────────────

#[test]
fn exclusive_exact_match_wins() {
    let supported = vec![cand(48_000, 2, 16, false), cand(48_000, 2, 32, true)];
    let adopted = negotiate_exclusive(req(48_000, 2), &supported).unwrap();
    assert_eq!(adopted.sample_rate, 48_000);
    assert_eq!(adopted.channels, 2);
    assert_eq!(adopted.format, SampleFormat::S16);
}

#[test]
fn exclusive_falls_back_across_sample_formats() {
    // Device takes float32 only; S16 stereo @ 48 kHz must still adopt.
    let supported = vec![cand(48_000, 2, 32, true)];
    let adopted = negotiate_exclusive(req(48_000, 2), &supported).unwrap();
    assert_eq!(adopted.format, SampleFormat::Float);
    assert_eq!(adopted.sample_rate, 48_000);
}

#[test]
fn exclusive_falls_back_across_rates() {
    // No 44.1 kHz anywhere; 48 kHz heads the common-rate table.
    let supported = vec![cand(48_000, 2, 32, true)];
    let adopted = negotiate_exclusive(
        AudioFormat {
            sample_rate: 44_100,
            channels: 2,
            format: SampleFormat::S16,
        },
        &supported,
    )
    .unwrap();
    assert_eq!(adopted.sample_rate, 48_000);
    assert_eq!(adopted.channels, 2);
}

#[test]
fn exclusive_falls_back_across_channels() {
    // 6-channel request, stereo-only device.
    let supported = vec![cand(48_000, 2, 32, true)];
    let adopted = negotiate_exclusive(
        AudioFormat {
            sample_rate: 48_000,
            channels: 6,
            format: SampleFormat::Float,
        },
        &supported,
    )
    .unwrap();
    assert_eq!(adopted.channels, 2);
}

#[test]
fn exclusive_no_match_or_degenerate_errors() {
    assert!(matches!(
        negotiate_exclusive(req(48_000, 2), &[]),
        Err(AudioError::Init(_))
    ));
    let supported = vec![cand(48_000, 2, 32, true)];
    assert!(matches!(
        negotiate_exclusive(req(48_000, 0), &supported),
        Err(AudioError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        negotiate_exclusive(req(0, 2), &supported),
        Err(AudioError::UnsupportedFormat(_))
    ));
}

// ── feed planner ─────────────────────────────────────────────────

#[test]
fn shared_feed_fills_free_space_only() {
    // Full buffer → nothing to do (never overwrite unplayed samples).
    assert_eq!(
        plan_feed(WasapiShareMode::Shared, 1024, 1024),
        FeedPlan {
            frames_to_fill: 0,
            refill_immediately: false,
        }
    );
    // Half played → fill exactly the free half.
    assert_eq!(
        plan_feed(WasapiShareMode::Shared, 1024, 512),
        FeedPlan {
            frames_to_fill: 512,
            refill_immediately: false,
        }
    );
    // Empty device → whole buffer.
    assert_eq!(
        plan_feed(WasapiShareMode::Shared, 1024, 0).frames_to_fill,
        1024
    );
}

#[test]
fn exclusive_feed_exchanges_whole_buffers() {
    // Two full buffers queued → nothing to do.
    let p = plan_feed(WasapiShareMode::Exclusive, 512, 1024);
    assert_eq!(p.frames_to_fill, 0);
    assert!(!p.refill_immediately);
    // Less than one buffer queued → whole buffer + immediate re-feed
    // (mpv's underrun-avoidance `refill`).
    let p = plan_feed(WasapiShareMode::Exclusive, 512, 100);
    assert_eq!(p.frames_to_fill, 512);
    assert!(p.refill_immediately);
    // Between one and two buffers → whole buffer, no rush.
    let p = plan_feed(WasapiShareMode::Exclusive, 512, 700);
    assert_eq!(p.frames_to_fill, 512);
    assert!(!p.refill_immediately);
}

// ── delay math ───────────────────────────────────────────────────

#[test]
fn device_delay_is_committed_minus_played_over_rate() {
    assert_eq!(device_delay_seconds(48_000, 0, 48_000), 1.0);
    assert_eq!(device_delay_seconds(48_000, 24_000, 48_000), 0.5);
    // Clock ahead of commits saturates at zero (mpv's underrun branch).
    assert_eq!(device_delay_seconds(100, 200, 48_000), 0.0);
    assert_eq!(device_delay_seconds(100, 0, 0), 0.0);
}

// ── COM apartment classification (the audio-null root cause) ──────
//
// `d3d11_player` creates its winit window (STA via `OleInitialize`,
// drag-drop default-on) on the event-loop thread *before* calling
// `engine_load_file` there, so selection-time `CoInitializeEx(MTA)`
// returns `RPC_E_CHANGED_MODE`. The backend must proceed as a guest —
// never fail the probe, never uninitialize. These pin the pure
// classifier headless (the `windows` `HRESULT` type never leaves
// `win32`); the COM calls themselves stay box-gated.

#[test]
fn coinit_success_codes_take_ownership() {
    // S_OK: this call initialized MTA; S_FALSE: already MTA. Both are
    // refcounted, so both owe exactly one `CoUninitialize`.
    assert_eq!(classify_coinit_hresult(0), Ok(CoinitOwnership::Owned));
    assert_eq!(classify_coinit_hresult(1), Ok(CoinitOwnership::Owned));
}

#[test]
fn coinit_changed_mode_is_a_guest_not_a_failure() {
    // RPC_E_CHANGED_MODE (0x80010106): a foreign STA owner lives on this
    // thread — enumerate anyway, skip `CoUninitialize`. Treating this as
    // a failure is what forced every player load onto the null backend.
    assert_eq!(
        classify_coinit_hresult(0x80010106u32 as i32),
        Ok(CoinitOwnership::Guest)
    );
    assert_ne!(
        classify_coinit_hresult(0x80010106u32 as i32),
        Ok(CoinitOwnership::Owned),
        "a guest must never uninitialize the foreign apartment"
    );
}

#[test]
fn coinit_other_failures_stay_failures() {
    // E_FAIL / E_ACCESSDENIED / E_INVALIDARG / E_OUTOFMEMORY: honest
    // errors — the probe still yields an empty list, never a guest pass.
    for hr in [
        0x80004005u32 as i32,
        0x80070005u32 as i32,
        0x80070057u32 as i32,
        0x8007000Eu32 as i32,
    ] {
        assert_eq!(classify_coinit_hresult(hr), Err(()), "hr {hr:#x}");
    }
}

// ── staging: conversion, mixing, resampling ──────────────────────

fn s16_frame(rate: u32, ch: u32, nb: u32) -> AudioFrame {
    AudioFrame {
        pts_us: 0,
        sample_rate: rate,
        channels: ch,
        sample_fmt: 1, // AV_SAMPLE_FMT_S16
        nb_samples: nb,
        data: vec![0u8; nb as usize * ch as usize * 2],
        frame_number: 0,
    }
}

fn float_frame(rate: u32, nb: u32, l: f32, r: f32) -> AudioFrame {
    let mut data = Vec::with_capacity(nb as usize * 8);
    for _ in 0..nb {
        data.extend_from_slice(&l.to_ne_bytes());
        data.extend_from_slice(&r.to_ne_bytes());
    }
    AudioFrame {
        pts_us: 0,
        sample_rate: rate,
        channels: 2,
        sample_fmt: 3, // AV_SAMPLE_FMT_FLT
        nb_samples: nb,
        data,
        frame_number: 0,
    }
}

#[test]
fn staging_push_drain_roundtrips_exactly() {
    let mut staging = WasapiStaging::new(48_000, 2);
    staging
        .push_frame(&float_frame(48_000, 1024, 0.5, -0.5))
        .unwrap();
    assert_eq!(staging.queued_frames(), 1024);
    let (out, short) = staging.drain_frames(1024);
    assert_eq!(short, 0);
    assert_eq!(out.len(), 2048);
    assert_eq!(staging.queued_frames(), 0);
    for (i, &v) in out.iter().enumerate() {
        let expect = if i % 2 == 0 { 0.5 } else { -0.5 };
        assert_eq!(v, expect, "interleaved order at sample {i}");
    }
}

#[test]
fn staging_mono_broadcasts_to_device_channels() {
    let mut staging = WasapiStaging::new(48_000, 2);
    let frame = AudioFrame {
        channels: 1,
        ..s16_frame(48_000, 1, 4)
    };
    staging.push_frame(&frame).unwrap();
    let (out, short) = staging.drain_frames(4);
    assert_eq!(short, 0);
    // S16 zeros → f32 silence on both channels.
    assert_eq!(out, vec![0.0f32; 8]);
}

#[test]
fn staging_resamples_44100_to_48000() {
    let mut staging = WasapiStaging::new(48_000, 2);
    for _ in 0..43 {
        staging
            .push_frame(&float_frame(44_100, 1024, 0.25, 0.25))
            .unwrap();
    }
    // 44032 in → ~47902 ideal; linear interpolation lands within a
    // small tolerance (phase carry, no startup transient).
    let queued = staging.queued_frames();
    let ideal = 44032.0 * 48_000.0 / 44_100.0;
    assert!(
        (queued as f64 - ideal).abs() < 1500.0,
        "queued {queued} vs ideal {ideal:.0}"
    );
    // DC in → DC out everywhere (no filter warmup to skip).
    let (out, _) = staging.drain_frames(queued as u32);
    for &v in &out {
        assert!((v - 0.25).abs() < 1e-6, "DC resample drifted: {v}");
    }
}

#[test]
fn staging_underrun_pads_silence_and_reports_shortfall() {
    let mut staging = WasapiStaging::new(48_000, 2);
    staging
        .push_frame(&float_frame(48_000, 16, 0.5, 0.5))
        .unwrap();
    let (out, short) = staging.drain_frames(64);
    assert_eq!(out.len(), 128);
    assert_eq!(short, 48);
    assert_eq!(&out[..32], &[0.5f32; 32]);
    assert_eq!(&out[32..], &[0.0f32; 96]);
}

#[test]
fn staging_clear_returns_to_post_init_state() {
    let mut staging = WasapiStaging::new(48_000, 2);
    staging
        .push_frame(&float_frame(48_000, 64, 0.5, 0.5))
        .unwrap();
    assert!(staging.queued_frames() > 0);
    staging.clear();
    assert_eq!(staging.queued_frames(), 0);
    // Usable immediately after.
    staging
        .push_frame(&float_frame(48_000, 16, 0.1, 0.1))
        .unwrap();
    assert_eq!(staging.queued_frames(), 16);
}

#[test]
fn staging_rejects_degenerate_frames() {
    let mut staging = WasapiStaging::new(48_000, 2);
    let zero_rate = AudioFrame {
        sample_rate: 0,
        ..s16_frame(48_000, 2, 8)
    };
    assert!(matches!(
        staging.push_frame(&zero_rate),
        Err(AudioError::Write(_))
    ));
    let unknown_fmt = AudioFrame {
        sample_fmt: 99,
        ..s16_frame(48_000, 2, 8)
    };
    assert!(matches!(
        staging.push_frame(&unknown_fmt),
        Err(AudioError::UnsupportedFormat(_))
    ));
}

// ── backend lifecycle (headless) ─────────────────────────────────

#[test]
fn backend_reports_name_and_mode() {
    let shared = WasapiBackend::new();
    assert_eq!(shared.name(), "wasapi");
    assert_eq!(shared.mode(), WasapiShareMode::Shared);
    let exclusive = WasapiBackend::with_mode(WasapiShareMode::Exclusive);
    assert!(exclusive.mode().is_exclusive());
    let boxed = wasapi_backend();
    assert_eq!(boxed.name(), "wasapi");
}

#[test]
fn backend_write_before_init_errors_without_panicking() {
    let mut b = WasapiBackend::new();
    assert!(matches!(
        b.write(&s16_frame(48_000, 2, 8)),
        Err(AudioError::Write(_))
    ));
    // Pre-init state is idle zeros, never garbage.
    let st = b.get_state();
    assert!(!st.playing);
    assert_eq!(st.delay_seconds, 0.0);
    assert_eq!(st.queued_samples, 0);
}

#[test]
fn backend_lifecycle_flags_work_without_a_device() {
    let mut b = WasapiBackend::new();
    b.start();
    assert!(b.get_state().playing);
    b.set_pause(true).unwrap();
    // A paused device delivers no samples (see `get_state`).
    assert!(!b.get_state().playing);
    b.set_pause(false).unwrap();
    assert!(b.get_state().playing);
    b.reset();
    let st = b.get_state();
    assert!(!st.playing);
    assert_eq!(st.delay_seconds, 0.0);
    b.uninit();
    assert!(!b.get_state().playing);
}

// Graceful-unavailable pins: off Windows there is no WASAPI, so `init`
// must fail honestly and enumeration must be empty. On Windows these
// compile out — the live-device equivalents are box-gated (audible
// proof + sync timing belong to a Windows machine, not this VM).
#[cfg(not(windows))]
#[test]
fn headless_init_fails_gracefully_off_windows() {
    let mut b = WasapiBackend::new();
    assert!(matches!(b.init(req(48_000, 2)), Err(AudioError::Init(_))));
}

#[cfg(not(windows))]
#[test]
fn headless_list_devs_is_empty_off_windows() {
    let b = WasapiBackend::new();
    assert!(b.list_devs().is_empty());
}
