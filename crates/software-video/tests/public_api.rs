#![cfg(any(windows, target_os = "linux"))]
#![forbid(unsafe_code)]

#[path = "../../../tests/support/renderer.rs"]
mod support;

use playback_core::{Error, PixelFormat, RendererFactory};
use software_video::VideoFactory;

#[test]
fn public_factory_contract() {
    let factory = VideoFactory::new(120, 72, "software contract");
    support::factory_contract(&factory, software_video::RENDERER_ID);
    assert_eq!(factory.priority(), -100);
}

#[test]
fn dimension_limits_are_enforced_without_a_display() {
    let factory = VideoFactory::new(120, 72, "limits");
    for (width, height) in [(1, 1), (8192, 4320), (4320, 8192)] {
        assert!(factory.supports(&support::format(PixelFormat::Nv12, width, height)));
    }
    for (width, height) in [(8193, 1), (1, 8193), (8192, 4321), (u32::MAX, u32::MAX)] {
        let format = support::format(PixelFormat::Nv12, width, height);
        assert!(!factory.supports(&format));
        assert!(matches!(
            factory.create(&format),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn invalid_window_configuration_is_rejected_before_connecting() {
    let format = support::format(PixelFormat::Rgba8, 5, 3);
    for title in ["bad\0title".to_owned(), "x".repeat(4097)] {
        assert!(matches!(
            VideoFactory::new(120, 72, title).create(&format),
            Err(Error::InvalidData(_))
        ));
    }
    for (width, height) in [(0, 72), (120, 0), (8193, 1)] {
        assert!(matches!(
            VideoFactory::new(width, height, "invalid size").create(&format),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
#[ignore = "requires an X11 display on Linux, or a Windows GDI desktop"]
fn native_renderer_lifecycle() {
    support::lifecycle(&VideoFactory::new(120, 72, "software lifecycle"));
}
