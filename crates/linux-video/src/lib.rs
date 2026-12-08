//! Vulkan video presentation in an owned X11 window on Linux.
//!
//! The renderer is thread-affine. Its platform modules keep the Vulkan instance,
//! device, surface, swapchain, and XCB connection alive in dependency order.
//! Every Vulkan submission and native window operation runs on the owning
//! playback thread. The adapter exposes no raw handles or unsafe public API.
#![cfg(target_os = "linux")]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

mod pixels;
mod vulkan;
mod window;

use playback_core::{
    Error, PixelFormat, Renderer, RendererFactory, Result, VideoFormat, VideoFrame,
};

use vulkan::Presenter;
use window::{Events, Window};

/// Registry identifier of the Linux Vulkan renderer.
pub const RENDERER_ID: &str = "linux.vulkan";

/// Creates a Vulkan renderer in a standalone resizable X11 window.
///
/// The X server can be native X11 or XWayland. Native Wayland surfaces and
/// external GPU frame imports are outside this renderer's current scope.
pub struct VideoFactory {
    size: (u32, u32),
    title: String,
}

impl VideoFactory {
    /// Sets the initial client dimensions and window title.
    pub fn new(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            size: (width, height),
            title: title.into(),
        }
    }
}

impl RendererFactory for VideoFactory {
    fn id(&self) -> &str {
        RENDERER_ID
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        format.width > 0
            && format.height > 0
            && matches!(
                format.pixel_format,
                PixelFormat::Yuv420p | PixelFormat::Nv12 | PixelFormat::Rgba8 | PixelFormat::Bgra8
            )
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        if !self.supports(format) {
            return Err(Error::Unsupported("Linux Vulkan video format".into()));
        }
        let window = Window::new(self.size, &self.title)?;
        let presenter = Presenter::new(&window, *format)?;
        Ok(Box::new(VideoOutput {
            presenter,
            window,
            format: *format,
            pixels: Vec::new(),
        }))
    }
}

struct VideoOutput {
    // Drop the surface and its GPU resources before disconnecting from X.
    presenter: Presenter,
    window: Window,
    format: VideoFormat,
    pixels: Vec<u8>,
}

impl VideoOutput {
    fn events(&mut self, events: Events) -> Result<()> {
        if events.changed {
            self.presenter.resize(&self.window)?;
        }
        if (events.redraw || self.presenter.needs_redraw()) && !self.pixels.is_empty() {
            self.presenter.draw(&self.window, &self.pixels)?;
        }
        Ok(())
    }
}

impl Renderer for VideoOutput {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        if frame.format != self.format {
            return Err(Error::InvalidData(
                "Linux Vulkan video format changed".into(),
            ));
        }
        pixels::convert(frame, &mut self.pixels)?;
        self.presenter.draw(&self.window, &self.pixels)
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.window.resize((width, height))?;
        self.events(Events {
            changed: true,
            redraw: true,
        })
    }

    fn flush(&mut self) -> Result<()> {
        self.pixels.clear();
        self.presenter.discard_redraw()
    }

    fn pump(&mut self) -> Result<()> {
        let events = self.window.poll()?;
        self.events(events)
    }
}

fn backend(operation: &str, error: impl std::fmt::Display) -> Error {
    Error::Backend(format!("{operation}: {error}"))
}
