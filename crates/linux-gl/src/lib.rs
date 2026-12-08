//! X11 playback using a thread-affine EGL context and OpenGL ES 3 shaders.
//!
//! The renderer owns the X11 window and native display until EGL has released
//! the window surface. Its GL calls use a current owned context, and system
//! libraries remain loaded until all calls and resource cleanup finish.

#![cfg(target_os = "linux")]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

mod egl;
mod output;
mod window;

use std::fmt::Display;

use playback_core::{Error, Renderer, RendererFactory, Result, VideoFormat};

/// Registry identifier of the Linux OpenGL ES renderer.
pub const RENDERER_ID: &str = "gles";

/// Creates an X11 window with an OpenGL ES 3 renderer for SDR CPU frames.
pub struct VideoFactory {
    width: u32,
    height: u32,
    title: String,
}

impl VideoFactory {
    /// Configures the initial content size in pixels and the window title.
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

    fn supports(&self, format: &VideoFormat) -> bool {
        (1..=i32::MAX as u32).contains(&format.width)
            && (1..=i32::MAX as u32).contains(&format.height)
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        if !self.supports(format) {
            return Err(Error::Unsupported("OpenGL ES video dimensions".into()));
        }
        Ok(Box::new(output::Output::new(
            self.width,
            self.height,
            &self.title,
            *format,
        )?))
    }
}

fn backend(operation: &str, error: impl Display) -> Error {
    Error::Backend(format!("{operation}: {error}"))
}
