//! Windows 10 Media Foundation reader probing local containers and audio/video streams.
//!
//! The factory can cross threads. Each opened reader stays on its creating thread,
//! owns a COM and Media Foundation lifetime, and returns owned CPU buffers or
//! decoder surface leases paired with a D3D11 renderer. The platform bridge releases COM
//! objects before shutting down Media Foundation and its owned COM initialization.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

#[cfg(windows)]
mod foundation;
#[cfg(windows)]
mod hardware;

#[cfg(windows)]
pub use foundation::MediaFoundationReaderFactory;

/// Registers the synchronous Windows Media Foundation reader.
#[cfg(windows)]
pub fn register(registry: &playback_core::Registry) {
    registry.register_reader(std::sync::Arc::new(MediaFoundationReaderFactory));
}
