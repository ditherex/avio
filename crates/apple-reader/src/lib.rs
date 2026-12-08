//! AVFoundation input for macOS. The reader decodes local H.264/AAC MP4 files
//! and returns owned CPU video and audio. AVFoundation objects stay on the
//! thread that opened the reader. Sample pointers never escape the bridge.

#![deny(missing_docs, unsafe_op_in_unsafe_fn)]
#![cfg_attr(not(target_os = "macos"), forbid(unsafe_code))]

#[cfg(target_os = "macos")]
mod asset;
#[cfg(target_os = "macos")]
mod sample;

#[cfg(target_os = "macos")]
pub use asset::AssetReaderFactory;

/// Registers the AVFoundation reader on macOS.
#[cfg(target_os = "macos")]
pub fn register(registry: &playback_core::Registry) {
    registry.register_reader(std::sync::Arc::new(AssetReaderFactory));
}
