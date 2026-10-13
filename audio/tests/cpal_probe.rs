//! cpal device-probe test (interim audible backend, `cpal-output` feature).
//!
//! Headless VMs (like this CI box) have no audio device: this test asserts
//! that probing never panics and SKIPS gracefully when no device exists,
//! instead of failing. On a machine with audio hardware it lists what it
//! found and passes.
//!
//! This target is `required-features = ["cpal-output"]`, so it is compiled
//! only when the feature is on. No audio playback is attempted here.

use engine_audio::probe_output_devices;

#[test]
fn cpal_device_probe_skips_gracefully_without_hardware() {
    let devices = probe_output_devices();
    if devices.is_empty() {
        eprintln!("SKIP: no cpal output devices on this machine (headless)");
        return;
    }
    for d in &devices {
        eprintln!(
            "cpal device: id={:?} name={:?} default={}",
            d.id, d.name, d.is_default
        );
    }
    assert!(
        devices.iter().any(|d| d.is_default),
        "device list must flag exactly the default device"
    );
}

#[test]
fn cpal_probe_is_stable_across_calls() {
    // Headless-real: enumeration must be deterministic within a process.
    // Empty on this VM (no devices) is a valid stable answer, not a failure.
    let first = probe_output_devices();
    let second = probe_output_devices();
    assert_eq!(
        first.len(),
        second.len(),
        "two consecutive probes must agree on device count"
    );
    assert_eq!(first, second, "two consecutive probes must agree exactly");
    if first.is_empty() {
        eprintln!("SKIP: no cpal output devices on this machine (headless)");
        return;
    }
    // `probe_output_devices` guarantees exactly one default when non-empty
    // (host default, else first listed). Pin that contract here so the A1
    // box run can rely on "the default device" being unambiguous.
    let defaults = first.iter().filter(|d| d.is_default).count();
    assert_eq!(
        defaults,
        1,
        "exactly one device must be flagged default, got {defaults} of {}",
        first.len()
    );
}

// ── A1 audible + delay shape (box-gated) ─────────────────────────────────────
//
// Box runbook: `docs/18-live-environment-tests.md` §7 (A1).
//
// Fixture regen (on the box, `%TEMP%` or `/tmp`, never committed):
// ```sh
// ffmpeg -hide_banner -loglevel error -y \
//   -f lavfi -i "testsrc2=size=320x240:rate=30:duration=10" \
//   -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=10" \
//   -c:v libx264 -pix_fmt yuv420p -c:a aac -shortest "$OUT/av_sync.mp4"
// ```
// (same family as `ffi/tests/c/run.sh` `trackAV.mp4`).
//
// Box command:
// ```sh
// AVIO_BOX_AUDIBLE=1 cargo test -p engine-audio --features cpal-output --test cpal_probe
// ```
// Expected: device enumerates, `init` negotiates, queued-but-unplayed frames
// report `delay_seconds > 0` (the `engine_audio_delay` A1 delay check,
// `docs/08-audio-design.md` §4–§6: delay = samples in device + on the wire).
// Proof rule (§7): transducer-level evidence only (recorded output signal or
// measured PTS-against-wallclock for the audible half) — never "no error
// returned". The delay half is asserted here; the audible half needs ears or
// a capture device on the box.
// forge: `AVIO_BOX_AUDIBLE` unset (or no device) ⇒ SKIP-clean, never fail.
#[test]
fn a1_audible_delay_shape_gated_on_box_env() {
    use engine_audio::{AudioBackend, AudioFormat, CpalBackend, SampleFormat};
    use engine_decode::AudioFrame;

    if std::env::var_os("AVIO_BOX_AUDIBLE").is_none() {
        eprintln!("SKIP: audible proof is box-gated (docs/18 §7 A1); set AVIO_BOX_AUDIBLE=1 on a machine with audio hardware");
        return;
    }
    if probe_output_devices().is_empty() {
        eprintln!("SKIP: AVIO_BOX_AUDIBLE=1 but no cpal output devices (triage the machine per docs/18 §10, not the code)");
        return;
    }
    let mut backend = CpalBackend::new();
    let adopted = backend
        .init(AudioFormat {
            sample_rate: 48000,
            channels: 2,
            format: SampleFormat::S16,
        })
        .expect("box must open the default output device");
    eprintln!(
        "A1: adopted device format: {} Hz, {} ch, {:?}",
        adopted.sample_rate, adopted.channels, adopted.format
    );
    // One synthetic 440 Hz frame (10 ms @ 48 kHz stereo S16).
    let n = 480u32;
    let mut data = Vec::with_capacity((n * 2 * 2) as usize);
    for i in 0..n {
        let t = i as f32 / 48000.0;
        let v = (0.3 * (2.0 * std::f32::consts::PI * 440.0 * t).sin() * i16::MAX as f32) as i16;
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    let frame = AudioFrame {
        pts_us: 0,
        sample_rate: 48000,
        channels: 2,
        sample_fmt: SampleFormat::S16.av_value(),
        nb_samples: n,
        data,
        frame_number: 0,
    };
    // `write` must NOT start playback (mpv `ao_driver::write` contract), so
    // queued-but-unplayed samples report a strictly positive delay even
    // before `start` — deterministic, no wall-clock race.
    backend.write(&frame).expect("write must queue");
    let st = backend.get_state();
    assert!(
        !st.playing,
        "write must not start playback (mpv ao_driver contract)"
    );
    assert!(
        st.delay_seconds > 0.0,
        "A1 delay check: queued audio must report delay > 0, got {}",
        st.delay_seconds
    );
    eprintln!("A1: delay while queued = {:.6}s", st.delay_seconds);
    backend.reset();
    let st = backend.get_state();
    assert_eq!(
        st.delay_seconds, 0.0,
        "reset must drain the delay (mpv ao_driver::reset)"
    );
    backend.uninit();
}
