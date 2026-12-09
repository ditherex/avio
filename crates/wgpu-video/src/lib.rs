//! SDR video presentation through wgpu's Vulkan backend on Linux.
//!
//! The host supplies a window and forwards physical size changes. Presentation
//! runs on the playback thread. wgpu retains a reference to the window while
//! the surface is alive.
#![cfg(all(target_os = "linux", feature = "vulkan"))]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod picture;
mod presenter;

use std::sync::Arc;

use playback_core::{Error, Renderer, RendererFactory, Result, VideoFormat};

use presenter::Presenter;

/// Registry identifier of the wgpu Vulkan renderer.
pub const RENDERER_ID: &str = "wgpu.vulkan";

/// Creates a wgpu renderer for a host-owned Linux window.
pub struct VideoFactory<W> {
    window: Arc<W>,
    width: u32,
    height: u32,
}

impl<W> VideoFactory<W>
where
    W: wgpu::DisplayAndWindowHandle + 'static,
{
    /// Wraps a window with its initial physical pixel size.
    ///
    /// Keep the native window and its display valid until the player releases
    /// the renderer. Use a single active renderer per window and forward
    /// size changes (including zero while minimized) with [playback_core::Player::resize].
    pub fn new(window: Arc<W>, width: u32, height: u32) -> Self {
        Self {
            window,
            width,
            height,
        }
    }
}

impl<W> RendererFactory for VideoFactory<W>
where
    W: wgpu::DisplayAndWindowHandle + 'static,
{
    fn id(&self) -> &str {
        RENDERER_ID
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        format.width != 0 && format.height != 0
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        if !self.supports(format) {
            return Err(Error::InvalidData("zero video width or height".into()));
        }
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        descriptor.flags = descriptor.flags.with_env();
        let instance = wgpu::Instance::new(descriptor);
        // With no Vulkan loader/ICD, surface creation fails before adapter
        // selection. Probe first so registry fallback remains available without
        // hiding genuine native-window or surface creation failures.
        if pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN)).is_empty() {
            return Err(Error::Unsupported(
                "no wgpu Vulkan adapter is available".into(),
            ));
        }
        let surface = instance
            .create_surface(Arc::clone(&self.window))
            .map_err(|error| backend("create wgpu surface", error))?;
        Ok(Box::new(Presenter::new(
            surface,
            &instance,
            *format,
            self.width,
            self.height,
        )?))
    }
}

fn backend(operation: &str, error: impl std::fmt::Display) -> Error {
    Error::Backend(format!("{operation}: {error}"))
}
