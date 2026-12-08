//! Win32 SDR presentation and shared-mode WASAPI playback.
//!
//! # Safety contract
//!
//! Device instances are thread-affine. A video window, its message queue, its
//! D3D11 context and its swap chain stay on their creating thread. WASAPI COM
//! interfaces are released before the creating thread's COM initialization is
//! balanced. Decoder buffers are validated before conversion. D3D11 readback
//! and WASAPI writes use only the mapped storage owned by their current API
//! transaction. GPU frames use a multithread-protected device and the processor
//! holds their decoder sample leases until device work retires. Public methods
//! take owned values or Rust references and manage their platform lifetimes.

#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

mod audio;
mod pixels;
mod processor;
mod video;
mod window;

pub use audio::{AudioFactory, AudioOutput, default_audio_endpoint_available};
pub use video::{Readback, VideoFactory, VideoOutput};

use playback_core::Error;

fn backend(operation: &str, source: windows::core::Error) -> Error {
    Error::Backend(format!("{operation}: {source}"))
}
