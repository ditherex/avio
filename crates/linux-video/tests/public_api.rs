#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

#[path = "../../../tests/support/renderer.rs"]
mod support;

use linux_video::VideoFactory;

#[test]
fn public_factory_contract() {
    support::factory_contract(
        &VideoFactory::new(120, 72, "Vulkan contract"),
        linux_video::RENDERER_ID,
    );
}

#[test]
#[ignore = "requires X11 and a Vulkan ICD with XCB surface support; unset WAYLAND_DISPLAY"]
fn x11_renderer_lifecycle() {
    assert!(std::env::var_os("WAYLAND_DISPLAY").is_none());
    assert!(std::env::var_os("DISPLAY").is_some());
    support::lifecycle(&VideoFactory::new(120, 72, "X11 Vulkan lifecycle"));
}

#[test]
#[ignore = "requires a Wayland compositor and Vulkan Wayland WSI; unset DISPLAY to forbid X11 fallback"]
fn wayland_renderer_lifecycle() {
    assert!(
        std::env::var_os("DISPLAY").is_none(),
        "X11 fallback must be impossible"
    );
    assert!(std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()));
    assert!(std::env::var_os("XDG_RUNTIME_DIR").is_some());
    support::lifecycle(&VideoFactory::new(120, 72, "Wayland Vulkan lifecycle"));
}
