//! OS surface creation from a `raw-window-handle` handle pair.
//!
//! The engine never creates OS windows. The embedder lends the raw
//! pair. This module wraps the pair beside its size.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::{BorrowedWindow, PresentError};

/// An OS-level rendering surface bound to a window.
///
/// The fields stay public. Struct literals keep working.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    /// Raw display handle lent by the embedder.
    pub display_handle: RawDisplayHandle,
    /// Raw window handle lent by the embedder.
    pub window_handle: RawWindowHandle,
    /// Surface width in pixels.
    pub width: u32,
    /// Surface height in pixels.
    pub height: u32,
}

impl Surface {
    /// Wrap a raw handle pair plus the surface size in pixels.
    ///
    /// Fails when either dimension is zero. A zero-size surface
    /// cannot back a swapchain.
    pub fn new(
        display_handle: RawDisplayHandle,
        window_handle: RawWindowHandle,
        width: u32,
        height: u32,
    ) -> Result<Self, PresentError> {
        if width == 0 || height == 0 {
            return Err(PresentError::Present(format!(
                "surface size must be non-zero, got {width}x{height}"
            )));
        }
        Ok(Self {
            display_handle,
            window_handle,
            width,
            height,
        })
    }

    /// Build a surface from a borrowed window.
    ///
    /// Copies the handle pair and the inner size. The caller keeps
    /// the window alive while the surface is in use.
    pub fn from_window(window: &BorrowedWindow) -> Result<Self, PresentError> {
        Self::new(
            window.display_handle(),
            window.window_handle(),
            window.width(),
            window.height(),
        )
    }

    /// Inner width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Inner height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }
}

// SAFETY: RawDisplayHandle/RawWindowHandle are plain integer/pointer bags;
// we treat them as read-only after construction.
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{
        Win32WindowHandle, WindowsDisplayHandle, XlibDisplayHandle, XlibWindowHandle,
    };
    use std::num::NonZeroIsize;

    fn win32_pair() -> (RawDisplayHandle, RawWindowHandle) {
        (
            RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
            RawWindowHandle::Win32(Win32WindowHandle::new(
                NonZeroIsize::new(0x1234).expect("non-zero"),
            )),
        )
    }

    #[test]
    fn new_accepts_valid_pair() {
        let (display, window) = win32_pair();
        let surface = Surface::new(display, window, 1280, 720).expect("valid pair builds");
        assert_eq!(surface.display_handle, display);
        assert_eq!(surface.window_handle, window);
        assert_eq!(surface.width(), 1280);
        assert_eq!(surface.height(), 720);
    }

    #[test]
    fn new_rejects_zero_size() {
        let (display, window) = win32_pair();
        assert!(Surface::new(display, window, 0, 720).is_err());
        assert!(Surface::new(display, window, 1280, 0).is_err());
        assert!(Surface::new(display, window, 0, 0).is_err());
    }

    #[test]
    fn struct_literal_still_works() {
        let (display, window) = win32_pair();
        let surface = Surface {
            display_handle: display,
            window_handle: window,
            width: 800,
            height: 600,
        };
        assert_eq!(surface.width(), 800);
        assert_eq!(surface.height(), 600);
    }

    #[test]
    fn from_window_copies_handles_and_size() {
        let (display, window) = win32_pair();
        let borrowed = BorrowedWindow::new(display, window, 1280, 720);
        let surface = Surface::from_window(&borrowed).expect("borrowed window builds");
        assert_eq!(surface.display_handle, borrowed.display_handle());
        assert_eq!(surface.window_handle, borrowed.window_handle());
        assert_eq!(surface.width(), borrowed.width());
        assert_eq!(surface.height(), borrowed.height());
    }

    #[test]
    fn from_window_rejects_zero_size_window() {
        let (display, window) = win32_pair();
        let borrowed = BorrowedWindow::new(display, window, 0, 0);
        assert!(Surface::from_window(&borrowed).is_err());
    }

    #[test]
    fn linux_pair_constructs() {
        let surface = Surface::new(
            RawDisplayHandle::Xlib(XlibDisplayHandle::new(None, 0)),
            RawWindowHandle::Xlib(XlibWindowHandle::new(1)),
            800,
            600,
        )
        .expect("xlib pair builds");
        assert_eq!(surface.width(), 800);
        assert_eq!(surface.height(), 600);
    }
}
