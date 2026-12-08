//! Opt-in Windows D3D12 presentation of CPU-visible SDR video.
//!
//! # Safety contract
//!
//! The window and swap chain stay on the creating thread. Owned D3D12 objects
//! share one device and direct queue. Each back buffer owns a command allocator
//! and upload resource and their lifetimes extend to the associated queue
//! fence. Upload copies are bounded by the validated pixel dimensions and the
//! resource's copy footprint. Back buffers are released only after the queue
//! retires their work or the device has been removed.

#![cfg(windows)]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

mod native;

use playback_core::{
    Error, PixelFormat, Renderer, RendererFactory, Result, VideoData, VideoFormat, VideoFrame,
};
use windows_surface::{Image, Window, blank, supported_size};

use crate::native::{Adapter, Graphics};

/// Creates a resizable D3D12 video renderer for CPU-visible SDR frames.
pub struct VideoFactory {
    width: u32,
    height: u32,
    title: String,
    adapter: Adapter,
}

impl VideoFactory {
    /// Use the default Windows hardware adapter at feature level 11_0.
    pub fn new(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            width,
            height,
            title: title.into(),
            adapter: Adapter::Hardware,
        }
    }

    /// Use the Windows WARP software adapter at feature level 11_0.
    pub fn warp(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            adapter: Adapter::Warp,
            ..Self::new(width, height, title)
        }
    }
}

impl RendererFactory for VideoFactory {
    fn id(&self) -> &str {
        "windows.d3d12"
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        supported_size(format.width, format.height)
            && matches!(
                format.pixel_format,
                PixelFormat::Yuv420p | PixelFormat::Nv12 | PixelFormat::Rgba8 | PixelFormat::Bgra8
            )
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        if !self.supports(format) {
            return Err(Error::Unsupported("D3D12 video format".into()));
        }
        Ok(Box::new(VideoOutput::new(self)?))
    }
}

struct VideoOutput {
    // Graphics retires work and releases DXGI before Window destroys the HWND.
    graphics: Graphics,
    window: Window,
    picture: Option<Image>,
    redraw: bool,
}

impl VideoOutput {
    fn new(factory: &VideoFactory) -> Result<Self> {
        let window = Window::new(factory.width, factory.height, &factory.title)?;
        let size = window
            .client_size()?
            .ok_or_else(|| Error::Backend("D3D12 window has an empty client area".into()))?;
        let graphics = Graphics::new(window.handle(), size, factory.adapter)?;
        let mut output = Self {
            graphics,
            window,
            picture: None,
            redraw: false,
        };
        output.window.show();
        output.render()?;
        Ok(output)
    }

    fn render(&mut self) -> Result<()> {
        let Some((width, height)) = self.window.client_size()? else {
            self.redraw = true;
            return Ok(());
        };
        self.graphics.resize((width, height))?;
        match &self.picture {
            Some(picture) => self.graphics.present(&picture.fit(width, height)?)?,
            None => self.graphics.present(&blank(width, height)?)?,
        }
        self.redraw = false;
        Ok(())
    }
}

impl Renderer for VideoOutput {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        if matches!(frame.data, VideoData::Gpu(_)) {
            return Err(Error::Unsupported(
                "D3D12 output requires CPU-visible video frames".into(),
            ));
        }
        self.picture = Some(Image::from_frame(frame)?);
        self.render()
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.window.resize(width, height)?;
        self.render()
    }

    fn flush(&mut self) -> Result<()> {
        self.graphics.drain()?;
        self.picture = None;
        self.render()
    }

    fn pump(&mut self) -> Result<()> {
        self.window.pump()?;
        if self
            .window
            .client_size()?
            .is_some_and(|size| size != self.graphics.size() || self.redraw)
        {
            self.render()?;
        }
        Ok(())
    }
}

fn backend(operation: &str, source: windows::core::Error) -> Error {
    Error::Backend(format!("{operation}: {source}"))
}
