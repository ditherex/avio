//! Native macOS SDR video presentation on an AppKit window.
//!
//! The AppKit window, layer and Metal commands remain on the main thread. The
//! host must create and poll the player there. Rust owns each retained object,
//! and a command finishes before the renderer reuses any of its input textures.

#![cfg(target_os = "macos")]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

mod output;
mod window;

use playback_core::{Renderer, RendererFactory, Result, VideoFormat};

use output::MetalOutput;

const MAX_TEXTURE_DIMENSION: u32 = 16_384;

/// Creates main-thread AppKit windows that present CPU video frames using Metal.
pub struct VideoFactory {
    width: u32,
    height: u32,
    title: String,
}

impl VideoFactory {
    /// Configures the initial content size in pixels and the window title.
    ///
    /// The factory itself may be registered from any thread. Opening a player
    /// that selects it must take place on the main thread of a macOS GUI session.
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
        "metal"
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        valid_dimensions(format.width, format.height)
    }

    fn create(&self, _format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        Ok(Box::new(MetalOutput::new(
            self.width,
            self.height,
            &self.title,
        )?))
    }
}

fn valid_dimensions(width: u32, height: u32) -> bool {
    (1..=MAX_TEXTURE_DIMENSION).contains(&width) && (1..=MAX_TEXTURE_DIMENSION).contains(&height)
}
