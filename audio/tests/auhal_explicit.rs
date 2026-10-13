//! AUHAL explicit-device follow-up: `HALOutput` selection contract.
//!
//! Headless-safe in every matrix (no required features): the pure subtype
//! rule and id parsing live in-module and are unit-tested there; this file
//! pins the backend-level contract through the public API only — the
//! explicit-device setter is additive (default route preserved) and changes
//! nothing headless (init/list/pause honesty unchanged). Audible proof on a
//! named device is box-gated (Mac + feature + hardware).

use engine_audio::{AudioBackend, AuhalBackend};

#[test]
fn explicit_device_defaults_to_default_route() {
    let mut backend = AuhalBackend::new();
    assert_eq!(backend.name(), "auhal");
    assert_eq!(backend.explicit_device_id(), None);
    backend.set_explicit_device_id(Some("57".to_owned()));
    assert_eq!(backend.explicit_device_id(), Some("57"));
    backend.set_explicit_device_id(None);
    assert_eq!(backend.explicit_device_id(), None);
}

#[test]
fn explicit_device_keeps_stub_honesty() {
    // Without the live HAL (any non-Mac build, or macOS without the
    // feature) an explicit id changes nothing: init/list/pause stay honest.
    // On a live Mac build this asserts nothing (box-gated).
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        use engine_audio::{AudioError, AudioFormat, SampleFormat};

        let mut backend = AuhalBackend::new();
        backend.set_explicit_device_id(Some("57".to_owned()));
        let err = backend
            .init(AudioFormat {
                sample_rate: 48_000,
                channels: 2,
                format: SampleFormat::S16,
            })
            .unwrap_err();
        assert!(matches!(err, AudioError::Init(_)), "got {err:?}");
        assert!(err.to_string().contains("unavailable"), "{err}");
        assert!(backend.list_devs().is_empty());
        assert!(matches!(
            backend.set_pause(true).unwrap_err(),
            AudioError::Control(_)
        ));
        // Clearing restores the default-route posture exactly.
        backend.set_explicit_device_id(None);
        assert_eq!(backend.explicit_device_id(), None);
        assert!(backend.list_devs().is_empty());
    }
}
