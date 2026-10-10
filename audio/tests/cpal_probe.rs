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
