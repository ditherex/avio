#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

#[path = "../../../tests/support/renderer.rs"]
mod support;

use linux_gl::VideoFactory;
use playback_core::{Error, PixelFormat, RendererFactory};

#[test]
fn public_factory_contract() {
    support::factory_contract(
        &VideoFactory::new(120, 72, "GLES contract"),
        linux_gl::RENDERER_ID,
    );
}

#[test]
fn dimensions_must_fit_the_native_signed_coordinate_range() {
    let factory = VideoFactory::new(120, 72, "limits");
    // supports() is a coarse preflight, not a promise about a device texture limit.
    assert!(factory.supports(&support::format(PixelFormat::Rgba8, i32::MAX as u32, 1)));
    for (width, height) in [(i32::MAX as u32 + 1, 1), (1, u32::MAX)] {
        let format = support::format(PixelFormat::Rgba8, width, height);
        assert!(!factory.supports(&format));
        assert!(matches!(
            factory.create(&format),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
#[ignore = "requires X11, EGL_EXT_platform_xcb and an OpenGL ES 3 driver"]
fn native_renderer_lifecycle() {
    support::lifecycle(&VideoFactory::new(120, 72, "GLES lifecycle"));
}
