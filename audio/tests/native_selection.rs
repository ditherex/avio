//! Native-backend selection contract: platform default → fallbacks → Null.
//!
//! Runs in the default matrix (no required features): every assertion here is
//! headless-safe. Feature-on audible halves are box-gated (a PipeWire daemon
//! / Apple SDK / Windows endpoint is needed) and documented, not asserted.

use engine_audio::{
    auhal_backend, auhal_probe_has_output, open_default_backend, pipewire_backend,
    pipewire_probe_has_server, AudioBackend, AudioFormat, SampleFormat,
};

fn stereo_48k() -> AudioFormat {
    AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::S16,
    }
}

#[test]
fn default_build_selects_null_and_inits() {
    // Default matrix: no native features, so selection is always Null and
    // init on it adopts (the pump's first-frame negotiation works).
    let mut backend = open_default_backend();
    #[cfg(not(feature = "cpal-output"))]
    assert_eq!(backend.name(), "null");
    #[cfg(feature = "cpal-output")]
    assert!(matches!(backend.name(), "null" | "cpal"));
    if backend.name() == "null" {
        assert_eq!(backend.init(stereo_48k()).unwrap(), stereo_48k());
    }
}

#[test]
fn native_backends_name_themselves_and_probe_headless_safe() {
    // Naming never needs a device; probing never hangs and finds nothing
    // headless (no daemon socket / no Apple SDK on this VM).
    assert_eq!(pipewire_backend().name(), "pipewire");
    assert_eq!(auhal_backend().name(), "auhal");
    let _ = pipewire_probe_has_server();
    assert!(!pipewire_probe_has_server());
    let _ = auhal_probe_has_output();
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    assert!(!auhal_probe_has_output());
}

#[test]
fn native_backends_fail_init_honestly_without_devices() {
    // Box-gated note: on a live PipeWire/Mac box with the matching feature,
    // these same calls succeed — CI only pins the honest failure.
    #[cfg(not(feature = "pipewire-output"))]
    {
        let mut backend = pipewire_backend();
        let err = backend.init(stereo_48k()).unwrap_err();
        assert!(err.to_string().contains("pipewire"), "{err}");
        assert!(backend.list_devs().is_empty());
    }
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        let mut backend = auhal_backend();
        let err = backend.init(stereo_48k()).unwrap_err();
        assert!(err.to_string().contains("unavailable"), "{err}");
        assert!(backend.list_devs().is_empty());
    }
}

#[test]
fn selection_prefers_the_platform_default_over_null() {
    // Structural pin of the order in `open_default_backend`: on a host where
    // a native probe hits, selection must NOT be null. Headless this asserts
    // nothing audible — the probes above already proved false here.
    let backend = open_default_backend();
    #[cfg(all(target_os = "linux", feature = "pipewire-output"))]
    {
        if pipewire_probe_has_server() {
            assert_eq!(backend.name(), "pipewire");
            return;
        }
    }
    #[cfg(all(target_os = "macos", feature = "auhal-output"))]
    {
        if auhal_probe_has_output() {
            assert_eq!(backend.name(), "auhal");
            return;
        }
    }
    // No probe hit: null (default matrix) or the cpal interim backend.
    #[cfg(not(feature = "cpal-output"))]
    assert_eq!(backend.name(), "null");
    #[cfg(feature = "cpal-output")]
    assert!(matches!(backend.name(), "null" | "cpal"));
}

#[test]
fn wasapi_backend_names_itself_and_probes_headless_safe() {
    // Naming never needs a device; probing never hangs. Off Windows the
    // `windows` calls compile out, so enumeration is empty by construction
    // (pinned); on Windows the count is reported, never asserted here.
    #[cfg(feature = "wasapi")]
    {
        assert_eq!(engine_audio::wasapi_backend().name(), "wasapi");
        let devs = engine_audio::wasapi_backend().list_devs();
        #[cfg(not(target_os = "windows"))]
        assert!(devs.is_empty());
        #[cfg(target_os = "windows")]
        eprintln!("wasapi render endpoints enumerated: {}", devs.len());
    }
}

#[test]
fn wasapi_selection_prefers_shared_mode_over_null_when_built() {
    // W-1 selection contract (docs/38-win-audio-gaps.md item 1): with the
    // `wasapi` feature built, `open_default_backend()` prefers shared-mode
    // WASAPI whenever a render endpoint enumerates, and falls back (with a
    // diagnostic, never silent, never a panic) otherwise. Headless this
    // pins the fallback half; the audible half is box-gated (W-2).
    #[cfg(feature = "wasapi")]
    {
        let backend = open_default_backend();
        if engine_audio::wasapi_backend().list_devs().is_empty() {
            eprintln!(
                "SKIP: no WASAPI render endpoints on this machine (headless) — selection falls back past wasapi"
            );
            assert!(
                matches!(backend.name(), "null" | "cpal" | "pipewire" | "auhal"),
                "wasapi with no endpoints must fall back, got {}",
                backend.name()
            );
        } else {
            // An endpoint enumerates (Windows-only by construction): the
            // higher-priority arms cannot fire there, so shared-mode WASAPI
            // must win. Audible proof stays box-gated (docs/38 W-2).
            #[cfg(target_os = "windows")]
            assert_eq!(backend.name(), "wasapi");
            #[cfg(not(target_os = "windows"))]
            eprintln!("SKIP: WASAPI endpoints off Windows are unexpected — triage the machine, not the code");
        }
    }
    #[cfg(not(feature = "wasapi"))]
    {
        // Unbuilt: the wasapi arm compiles out, so selection never names it.
        assert_ne!(open_default_backend().name(), "wasapi");
    }
}
