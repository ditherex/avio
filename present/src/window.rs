//! Mode-B window helper: a borrowed OS window plus its inner size.
//!
//! The engine never creates OS windows and never depends on a toolkit.
//! The embedder (or a harness such as `ffi/examples/d3d11_window.rs`)
//! creates the window and lends the engine its raw handles. This module
//! holds the small validations every backend repeats: carry the size
//! beside the handle pair, and name the platform pointer for one backend
//! at a time.
//!
//! The FFI boundary still sees only `*mut c_void`. Only Rust names the
//! platform types (`docs/22` §3).

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

use crate::PresentError;

/// A borrowed OS window: raw handle pair plus inner size in pixels.
///
/// All handles are borrowed. The caller keeps the window alive while this
/// value (or anything built from it) is in use.
#[derive(Clone, Copy, Debug)]
pub struct BorrowedWindow {
    display_handle: RawDisplayHandle,
    window_handle: RawWindowHandle,
    width: u32,
    height: u32,
}

impl BorrowedWindow {
    /// Wrap a raw handle pair plus the window inner size.
    pub fn new(
        display_handle: RawDisplayHandle,
        window_handle: RawWindowHandle,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            display_handle,
            window_handle,
            width,
            height,
        }
    }

    /// Build from any toolkit window that exposes raw handles.
    ///
    /// Reads both handles now, so a later toolkit failure cannot surface
    /// halfway through swapchain creation. `winit` windows satisfy the
    /// bounds with no extra glue.
    pub fn from_toolkit<W>(window: &W, width: u32, height: u32) -> Result<Self, PresentError>
    where
        W: HasWindowHandle + HasDisplayHandle,
    {
        let window_handle = window
            .window_handle()
            .map(|h| h.as_raw())
            .map_err(|e| PresentError::Present(format!("window_handle: {e}")))?;
        let display_handle = window
            .display_handle()
            .map(|h| h.as_raw())
            .map_err(|e| PresentError::Present(format!("display_handle: {e}")))?;
        Ok(Self::new(display_handle, window_handle, width, height))
    }

    /// Raw display handle.
    pub fn display_handle(&self) -> RawDisplayHandle {
        self.display_handle
    }

    /// Raw window handle.
    pub fn window_handle(&self) -> RawWindowHandle {
        self.window_handle
    }

    /// Inner width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Inner height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Win32 `HWND` as an FFI pointer.
    ///
    /// Returns `None` for every non-Win32 variant. The D3D11 swapchain
    /// entry takes this pointer directly.
    pub fn hwnd_ptr(&self) -> Option<*mut std::ffi::c_void> {
        match self.window_handle {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void),
            _ => None,
        }
    }

    /// [`hwnd_ptr`][Self::hwnd_ptr] that fails closed on other platforms.
    pub fn expect_hwnd_ptr(&self) -> Result<*mut std::ffi::c_void, PresentError> {
        self.hwnd_ptr().ok_or_else(|| {
            PresentError::Present("window handle is not Win32 (Mode B D3D11 needs an HWND)".into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{Win32WindowHandle, WindowsDisplayHandle};
    use std::num::NonZeroIsize;

    fn win32_window() -> BorrowedWindow {
        BorrowedWindow::new(
            RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
            RawWindowHandle::Win32(
                Win32WindowHandle::new(NonZeroIsize::new(0x1234).expect("non-zero")),
            ),
            1280,
            720,
        )
    }

    #[test]
    fn hwnd_ptr_round_trips_win32() {
        let win = win32_window();
        assert_eq!(win.hwnd_ptr(), Some(0x1234 as *mut std::ffi::c_void));
        assert_eq!(win.width(), 1280);
        assert_eq!(win.height(), 720);
        assert!(win.expect_hwnd_ptr().is_ok());
    }

    #[test]
    fn hwnd_ptr_rejects_other_platforms() {
        use raw_window_handle::{XlibDisplayHandle, XlibWindowHandle};
        let win = BorrowedWindow::new(
            RawDisplayHandle::Xlib(XlibDisplayHandle::new(None, 0)),
            RawWindowHandle::Xlib(XlibWindowHandle::new(1)),
            800,
            600,
        );
        assert!(win.hwnd_ptr().is_none());
        assert!(win.expect_hwnd_ptr().is_err());
    }

    #[test]
    fn from_toolkit_reads_both_handles() {
        struct Fake {
            display: RawDisplayHandle,
            window: RawWindowHandle,
        }

        impl HasDisplayHandle for Fake {
            fn display_handle(
                &self,
            ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
            {
                // SAFETY: the raw handle is plain data borrowed from `self`.
                Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(self.display) })
            }
        }

        impl HasWindowHandle for Fake {
            fn window_handle(
                &self,
            ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
            {
                // SAFETY: same borrow as above.
                Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(self.window) })
            }
        }

        let fake = Fake {
            display: win32_window().display_handle(),
            window: win32_window().window_handle(),
        };
        let win = BorrowedWindow::from_toolkit(&fake, 640, 480).expect("fake handles read");
        assert_eq!(win.width(), 640);
        assert_eq!(win.height(), 480);
        assert!(win.expect_hwnd_ptr().is_ok());
    }
}
