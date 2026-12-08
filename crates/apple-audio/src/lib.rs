//! CoreAudio PCM output for the macOS default output device.
#![deny(unsafe_op_in_unsafe_fn, missing_docs)]

#[cfg(target_os = "macos")]
mod audio;
#[cfg(target_os = "macos")]
mod queue;

#[cfg(target_os = "macos")]
pub use audio::AudioFactory;
