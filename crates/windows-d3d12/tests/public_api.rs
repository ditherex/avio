#![cfg(windows)]
#![forbid(unsafe_code)]

#[path = "../../../tests/support/renderer.rs"]
mod support;

use playback_core::{Error, PixelFormat, RendererFactory};
use windows_d3d12::VideoFactory;

#[test]
fn hardware_and_warp_expose_the_same_public_contract() {
    for factory in [
        VideoFactory::new(120, 72, "hardware contract"),
        VideoFactory::warp(120, 72, "WARP contract"),
    ] {
        support::factory_contract(&factory, "windows.d3d12");
        assert!(factory.supports(&support::format(PixelFormat::Nv12, 16384, 16384)));
        for (width, height) in [(16385, 1), (1, 16385), (u32::MAX, u32::MAX)] {
            let format = support::format(PixelFormat::Nv12, width, height);
            assert!(!factory.supports(&format));
            assert!(matches!(
                factory.create(&format),
                Err(Error::Unsupported(_))
            ));
        }
    }
}

#[test]
#[ignore = "requires a Windows desktop and the D3D12 WARP adapter"]
fn warp_renderer_lifecycle() {
    support::lifecycle(&VideoFactory::warp(120, 72, "D3D12 WARP lifecycle"));
}
