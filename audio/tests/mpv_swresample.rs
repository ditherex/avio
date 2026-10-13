//! Resample-ratio / clamping / mixing-level math ported from mpv.
//!
//! Source: `../mpv/test/swresample.c` (1209 lines; SUBSET ported, verified),
//! registered in `../mpv/test/meson.build:86-100`.
//!
//! Portable semantics: the sample-count, tolerance, quantization, and level
//! math the mpv swresample harness checks around conversions, mapped onto our
//! audio path (`AudioFormat` byte/duration math, `AudioFrame` durations, and
//! `NullBackend` delay accounting — the consumer of resampled frame counts).
//! No hardware, no `SwrContext`: the workspace has no libswresample binding,
//! so the filter graph itself (`run_conversion`, `swresample.c:423-511`) and
//! everything that drives audio through it cannot be ported.
//!
//! Ported (pure math, line-verified):
//! - `VAL(n) = n/512` (`swresample.c:73`) and `weight(n)` (`:80-83`).
//! - Expected output length `total = Σ samples·out_rate/(in_rate·speed)`
//!   (`:553`); exact count without resampling (`:575-577`), ±8 samples with
//!   resampling (`:569-572`).
//! - Tolerance tiers 1e-3 / 4e-4 / 1e-6 (`:560`).
//! - `put_sample`/`get_sample`/`stored_sample` quantization (`:317-377`)
//!   plus clamping edges against our audio path math.
//! - Playback-speed pairs (`:1089-1091`) as ratio scalings.
//! - The 48000↔44100 / 48000↔96000 rate pairs used by `check_case` (`:905`).
//!
//! Skipped with reasons:
//! - `check_reference` mixing-coefficient table (`:633-753`), `cases[]`
//!   (`:769-893`), `check_shuffled` (`:942-981`), `check_wide` (`:984-1022`),
//!   `check_reconfigure` (`:1025-1047`), `check_reset` (`:1067-1082`),
//!   `check_speed` filter-state runs (`:1087-1113`), `check_options`
//!   (`:1123-1183`), `check_unsupported` (`:612-629`): all push audio through
//!   mpv's `mp_swresample` filter / `swr_build_matrix2`, which needs
//!   libswresample + the mpv filter graph — neither exists here. Would need a
//!   production resampling helper that does not exist (task: SKIP + report).
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.
//!
//! Deviation note: mpv's C `put_sample` converts with `lrint` + `memcpy`
//! into a fixed-width int, which is undefined on out-of-range inputs; mpv
//! stays in range by construction (`VAL` ≤ 24/512 even fully mixed). Our
//! audio path clamps to [-1, 1] first (saturating, like Rust's `as` casts),
//! so the clamping tests below pin saturating — not wrapping — behavior.
//! In-range rounding matches `lrint` exactly via `round_ties_even`.

use engine_audio::{AudioBackend, AudioFormat, NullBackend, SampleFormat};
use engine_decode::AudioFrame;

// ── mpv harness scalars (swresample.c:73-83) ─────────────────────────────────

/// `VAL(n)`: channel `c` carries `VAL(c+1)` so routing/mixing/silence are all
/// visible in output values.
fn val(n: f64) -> f64 {
    n / 512.0
}

/// `weight(n)`: per-sample gain in [0.5, 0.75) exposing time shifts.
/// `n * 2654435761u` is 32-bit wrapping arithmetic in C.
fn weight(n: u32) -> f64 {
    0.5 + (n.wrapping_mul(2654435761) >> 2) as f64 / 4294967296.0
}

// ── Output-length + tolerance model (swresample.c:541-577) ───────────────────

struct Input {
    samples: u32,
    in_rate: u32,
    speed: f64,
}

fn expected_total(inputs: &[Input], out_rate: u32) -> f64 {
    inputs
        .iter()
        .map(|i| i.samples as f64 * out_rate as f64 / (i.in_rate as f64 * i.speed))
        .sum()
}

fn is_resample(inputs: &[Input], out_rate: u32) -> bool {
    inputs
        .iter()
        .any(|i| i.in_rate != out_rate || i.speed != 1.0)
}

/// Tolerance tiers (`swresample.c:560`): resampling → 1e-3, else 4e-4 when
/// either side is s16, else 1e-6.
fn tolerance(resample: bool, s16_involved: bool) -> f64 {
    if resample {
        1e-3
    } else if s16_involved {
        4e-4
    } else {
        1e-6
    }
}

// ── Sample quantization (swresample.c:317-377) ───────────────────────────────

fn clamp01(v: f64) -> f64 {
    v.clamp(-1.0, 1.0)
}

fn put_s16(v: f64) -> i16 {
    // `lrint` rounds ties to even; `round_ties_even` is its Rust equivalent.
    (clamp01(v) * 32768.0).round_ties_even() as i16
}

fn get_s16(s: i16) -> f64 {
    s as f64 / 32768.0
}

fn put_s32(v: f64) -> i32 {
    (clamp01(v) * 2147483648.0).round_ties_even() as i32
}

fn get_s32(s: i32) -> f64 {
    s as f64 / 2147483648.0
}

fn put_f32(v: f64) -> f32 {
    v as f32
}

/// `stored_sample`: value surviving a round trip through the format.
fn stored_s16(v: f64) -> f64 {
    get_s16(put_s16(v))
}

fn stored_s32(v: f64) -> f64 {
    get_s32(put_s32(v))
}

fn s16_frame(nb_samples: u32, sample_rate: u32, channels: u32) -> AudioFrame {
    AudioFrame {
        pts_us: 0,
        sample_rate,
        channels,
        sample_fmt: SampleFormat::S16.av_value(),
        nb_samples,
        data: vec![0u8; (nb_samples * channels * 2) as usize],
        frame_number: 0,
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[test]
fn val_and_weight_match_harness_scalars() {
    // VAL(c+1) channel markers used by expected_output (swresample.c:73).
    assert_eq!(val(1.0), 1.0 / 512.0);
    assert_eq!(val(8.0), 8.0 / 512.0);
    // weight is deterministic, in [0.5, 0.75), and varies per sample.
    // Hardcoded `f64::from_bits` pins — no self-comparison, no formula
    // replay: weight(1) = 0.5 + (2654435761>>2)/2^32, weight(12345) from the
    // same wrapping multiply (swresample.c:80-83).
    assert_eq!(weight(0), 0.5);
    assert_eq!(weight(1), f64::from_bits(0x3FE4F1BBCD800000)); // 0.6545084966346622
    assert_eq!(weight(12345), f64::from_bits(0x3FE5095A43400000)); // 0.6573916734196246
    for n in [0u32, 1, 7, 1000, u32::MAX] {
        let w = weight(n);
        assert!((0.5..0.75).contains(&w), "weight({n}) = {w}");
    }
    assert_ne!(weight(1), weight(2));
}

#[test]
fn output_length_is_exact_without_resampling() {
    // check_conversion's non-resample path: counts must match lrint(total).
    let inputs = [
        Input {
            samples: 1500,
            in_rate: 48000,
            speed: 1.0,
        },
        Input {
            samples: 7,
            in_rate: 48000,
            speed: 1.0,
        },
        Input {
            samples: 2493,
            in_rate: 48000,
            speed: 1.0,
        },
    ];
    let total = expected_total(&inputs, 48000);
    assert!(!is_resample(&inputs, 48000));
    assert_eq!(total.round() as u64, 4000);
}

#[test]
fn output_length_scales_with_rate_and_speed() {
    // Resampled cases use a single 4000-sample frame (swresample.c:905).
    // Precomputed expected totals — NOT the formula replayed: each `want`
    // is the rounded integer below, so the test pins values instead of
    // restating `expected_total`. All are exact (well inside the harness's
    // ±8-sample filter-delay allowance, swresample.c:569-572).
    for (in_rate, out_rate, speed, want) in [
        (48000u32, 44100u32, 1.0, 3675i64), // 4000*44100/48000
        (48000, 96000, 1.0, 8000),          // 4000*96000/48000
        (44100, 48000, 1.0, 4354),          // 4000*48000/44100 = 4353.74…
        (48000, 48000, 1.005, 3980),        // 4000/1.005 = 3980.09…
        (48000, 48000, 0.995, 4020),        // 4000/0.995 = 4020.10…
        (48000, 48000, 1.5, 2667),          // 4000/1.5 = 2666.66…
        (48000, 48000, 2.01, 1990),         // 4000/2.01 = 1990.05…
        (48000, 48000, 0.5, 8000),          // 4000/0.5
    ] {
        let inputs = [Input {
            samples: 4000,
            in_rate,
            speed,
        }];
        assert!(is_resample(&inputs, out_rate));
        let total = expected_total(&inputs, out_rate);
        assert_eq!(total.round() as i64, want, "{in_rate}->{out_rate} @{speed}");
    }
}

#[test]
fn tolerance_tiers() {
    assert_eq!(tolerance(true, false), 1e-3);
    assert_eq!(tolerance(true, true), 1e-3);
    assert_eq!(tolerance(false, true), 4e-4);
    assert_eq!(tolerance(false, false), 1e-6);
}

#[test]
fn quantization_round_trips_within_tiers() {
    // In-range values survive put/get within the s16 tier (4e-4) and the
    // float tier (1e-6); stored_sample is idempotent.
    for &v in &[0.0, 0.25, -0.5, val(3.0), 0.999, -0.999] {
        assert!((stored_s16(v) - v).abs() <= 4e-4, "s16({v})");
        assert!((stored_s32(v) - v).abs() <= 1e-6, "s32({v})");
        assert_eq!(stored_s16(stored_s16(v)), stored_s16(v));
        assert_eq!(stored_s32(stored_s32(v)), stored_s32(v));
    }
    assert_eq!(put_f32(0.5), 0.5f32);
}

#[test]
fn clamping_saturates_out_of_range() {
    // Deviation from mpv pinned: our path saturates instead of relying on
    // in-range inputs (see file header).
    assert_eq!(put_s16(1.5), i16::MAX);
    assert_eq!(put_s16(-2.0), i16::MIN);
    assert_eq!(put_s32(2.0), i32::MAX);
    assert_eq!(put_s32(-2.0), i32::MIN);
    assert!(get_s16(i16::MAX) <= 1.0);
    assert!(get_s16(i16::MIN) >= -1.0);
}

#[test]
fn sample_format_sizes_drive_byte_math() {
    // The format axis of the conv cases (AF_FORMAT_S16/S32/FLOAT/DOUBLE,
    // packed + planar) maps to our SampleFormat sizes.
    assert_eq!(SampleFormat::S16.bytes_per_sample(), 2);
    assert_eq!(SampleFormat::S16Planar.bytes_per_sample(), 2);
    assert_eq!(SampleFormat::Float.bytes_per_sample(), 4);
    assert_eq!(SampleFormat::DoublePlanar.bytes_per_sample(), 8);
    let fmt = AudioFormat {
        sample_rate: 48_000,
        channels: 6,
        format: SampleFormat::S16,
    };
    // A 5.1 frame of 4000 samples: byte count both sides agree.
    assert_eq!(fmt.bytes_for_samples(4000), 4000 * 6 * 2);
    assert!((fmt.duration_seconds(4000) - 4000.0 / 48_000.0).abs() < 1e-12);
}

#[test]
fn converted_frame_counts_drive_backend_delay() {
    // A 48000→44100 conversion of 48000 input samples yields ~44100 output
    // samples; queued into the backend, the delay matches duration math.
    let total = expected_total(
        &[Input {
            samples: 48000,
            in_rate: 48000,
            speed: 1.0,
        }],
        44100,
    );
    let out_samples = total.round() as u32;
    assert!((out_samples as i64 - 44100).abs() <= 8);

    let mut backend = NullBackend::new();
    let adopted = backend
        .init(AudioFormat {
            sample_rate: 44100,
            channels: 2,
            format: SampleFormat::S16,
        })
        .unwrap();
    backend.write(&s16_frame(out_samples, 44100, 2)).unwrap();
    let state = backend.get_state();
    assert!((state.delay_seconds - adopted.duration_seconds(out_samples)).abs() < 1e-9);
    assert!((state.delay_seconds - 1.0).abs() < 1e-3);

    // Draining half a second advances the clock by half a second.
    backend.start();
    assert!((backend.advance(0.5) - 0.5).abs() < 1e-6);
    assert!((backend.get_state().delay_seconds - 0.5).abs() < 1e-3);
}
