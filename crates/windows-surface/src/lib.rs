//! Win32 window ownership and CPU pixel conversion shared by Windows renderers.
//!
//! # Safety contract
//!
//! Each window, class and message pump stay on the creating thread. The window
//! retains its class until destruction. Native calls borrow initialized strings
//! and stack storage for their duration. Pixel conversion validates decoded
//! planes before reading them and uses safe Rust.

#![cfg(windows)]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

mod pixels;
mod window;

pub use pixels::{Image, blank, fit, supported_size};
pub use window::{Window, WindowEvent};

fn backend(operation: &str, source: windows::core::Error) -> playback_core::Error {
    playback_core::Error::Backend(format!("{operation}: {source}"))
}
