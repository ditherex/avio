//! CPU video presentation for Linux X11 and Windows GDI.
//!
//! The Windows adapter owns each window and its class on the creating thread.
//! It borrows pixel and bitmap description storage only for synchronous GDI
//! operations. The X11 adapter uses a safe Rust client and owns its connection.
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg(any(windows, target_os = "linux"))]

mod pixels;
#[cfg(windows)]
#[path = "win32.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "x11.rs"]
mod platform;

use playback_core::{Error, Renderer, RendererFactory, Result, VideoFormat, VideoFrame};

use pixels::{Image, Size};
use platform::Window;

/// Registry identifier of the software video renderer.
pub const RENDERER_ID: &str = "desktop.software";

const WINDOW_CLOSED: &str = "video window was closed";

/// Creates a windowed CPU renderer for decoded RGBA, BGRA, NV12 or YUV420p.
///
/// Register this factory to select X11 on Linux or GDI on Windows. Create, pump,
/// and drop each renderer on the thread that owns its window.
pub struct VideoFactory {
    width: u32,
    height: u32,
    title: String,
}

impl VideoFactory {
    /// Configure an initial client area and title for the desktop window.
    pub fn new(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            width,
            height,
            title: title.into(),
        }
    }
}

impl RendererFactory for VideoFactory {
    fn id(&self) -> &str {
        RENDERER_ID
    }

    fn priority(&self) -> i32 {
        -100
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        Size::new(format.width, format.height).is_ok()
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        Size::new(format.width, format.height)?;
        if self.title.len() > 4096 || self.title.contains('\0') {
            return Err(Error::InvalidData(
                "invalid software video window title".into(),
            ));
        }
        let size = Size::new(self.width, self.height)?;
        Ok(Box::new(SoftwareRenderer {
            window: Window::new(size, &self.title)?,
            image: Image::default(),
        }))
    }
}

struct SoftwareRenderer {
    window: Window,
    image: Image,
}

impl Renderer for SoftwareRenderer {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        self.image.update(frame)?;
        self.window.draw(&self.image)
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.window.resize(Size::new(width, height)?)?;
        self.window.draw(&self.image)
    }

    fn flush(&mut self) -> Result<()> {
        self.image.clear();
        self.window.draw(&self.image)
    }

    fn pump(&mut self) -> Result<()> {
        if self.window.pump()? {
            self.window.draw(&self.image)?;
        }
        Ok(())
    }
}
