//! Windows 10 Media Foundation reader for local MP4 files with H.264 and/or AAC tracks.
//!
//! The factory can cross threads. Each opened reader stays on its creating thread,
//! owns a COM and Media Foundation lifetime, and copies decoded buffers into Rust
//! allocations before returning samples. The platform bridge releases all COM
//! objects before shutting down Media Foundation and its owned COM initialization.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

#[cfg(windows)]
mod foundation;

#[cfg(windows)]
pub use foundation::MediaFoundationReaderFactory;

/// Registers the synchronous Windows Media Foundation reader.
#[cfg(windows)]
pub fn register(registry: &playback_core::Registry) {
    registry.register_reader(std::sync::Arc::new(MediaFoundationReaderFactory));
}
