mod wayland;
mod x11;

use playback_core::Result;
use std::ffi::OsString;

pub(crate) struct Events {
    pub changed: bool,
    pub redraw: bool,
}

pub(crate) enum Window {
    X11(Box<x11::Window>),
    Wayland(Box<wayland::Window>),
}

impl Window {
    pub fn x11(size: (u32, u32), title: &str) -> Result<Self> {
        x11::Window::new(size, title).map(Box::new).map(Self::X11)
    }

    pub fn wayland(size: (u32, u32), title: &str, display: OsString) -> Result<Self> {
        wayland::Window::new(size, title, display)
            .map(Box::new)
            .map(Self::Wayland)
    }

    pub fn size(&self) -> Result<(u32, u32)> {
        match self {
            Self::X11(window) => window.size(),
            Self::Wayland(window) => Ok(window.size()),
        }
    }

    pub fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        match self {
            Self::X11(window) => window.resize(size),
            Self::Wayland(window) => window.resize(size),
        }
    }

    pub fn poll(&mut self) -> Result<Events> {
        match self {
            Self::X11(window) => window.poll(),
            Self::Wayland(window) => window.poll(),
        }
    }
}
