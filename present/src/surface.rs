//! OS surface creation from a `raw-window-handle` handle pair.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

/// An OS-level rendering surface bound to a window.
pub struct Surface {
    pub display_handle: RawDisplayHandle,
    pub window_handle: RawWindowHandle,
    pub width: u32,
    pub height: u32,
}

// SAFETY: RawDisplayHandle/RawWindowHandle are plain integer/pointer bags;
// we treat them as read-only after construction.
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}
