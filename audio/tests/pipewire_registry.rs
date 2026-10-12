//! PipeWire registry follow-up: explicit target + enumeration contract.
//!
//! Headless-safe in every matrix (no required features): the pure filter and
//! descriptor halves live in-module and are unit-tested there; this file pins
//! the backend-level contract through the public API only — the explicit
//! target setter is additive (default route preserved), the headless
//! graceful-unavailable behavior is unchanged, and selection still probes the
//! socket, not the device list. Live enumeration (daemon + feature) is
//! box-gated: where a socket exists the assertions below step aside.

use engine_audio::{pipewire_probe_has_server, AudioBackend, PipewireBackend};

// The live walk appends enumerated sinks after this entry.
const DEFAULT_ID: &str = "default";

#[test]
fn explicit_target_defaults_to_default_route() {
    let mut backend = PipewireBackend::new();
    assert_eq!(backend.name(), "pipewire");
    assert_eq!(backend.target_object(), None);
    backend.set_target_object(Some("alsa_output.usb".to_owned()));
    assert_eq!(backend.target_object(), Some("alsa_output.usb"));
    backend.set_target_object(None);
    assert_eq!(backend.target_object(), None);
}

#[test]
fn headless_list_stays_default_first_or_empty() {
    // Without a daemon socket there is nothing to enumerate: empty, never a
    // failure. With a socket (box-gated) the default route stays first and
    // enumerated sinks follow — selection order never changes.
    let backend = PipewireBackend::new();
    if !pipewire_probe_has_server() {
        assert!(backend.list_devs().is_empty());
        return;
    }
    let devs = backend.list_devs();
    assert!(!devs.is_empty());
    assert_eq!(devs[0].id, DEFAULT_ID);
    assert!(devs[0].is_default);
    assert!(devs[1..].iter().all(|d| !d.is_default));
}

#[test]
fn explicit_target_keeps_headless_honesty() {
    // An explicit target with no daemon behind it must still fail honestly at
    // `init` — never hang, never claim success.
    #[cfg(not(feature = "pipewire-output"))]
    {
        use engine_audio::{AudioFormat, SampleFormat};

        let mut backend = PipewireBackend::new();
        backend.set_target_object(Some("alsa_output.usb".to_owned()));
        let err = backend
            .init(AudioFormat {
                sample_rate: 48_000,
                channels: 2,
                format: SampleFormat::S16,
            })
            .unwrap_err();
        assert!(err.to_string().contains("pipewire"), "{err}");
        if !pipewire_probe_has_server() {
            assert!(backend.list_devs().is_empty());
        }
    }
}
