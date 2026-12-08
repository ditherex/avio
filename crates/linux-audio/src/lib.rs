//! Linux PipeWire playback and device timing.
//!
//! The platform adapter loads the system PipeWire client ABI at runtime. It
//! owns and stops the PipeWire loop before releasing stream callback storage.
//! All access to callback storage while the stream is live occurs under the
//! threaded loop lock. The public API accepts and returns owned Rust values
//! and ordinary borrowed sample slices.
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]
#![cfg(target_os = "linux")]

mod clock;
mod ffi;
mod stream;

use std::sync::Arc;

use playback_core::{AudioFormat, AudioSink, AudioSinkFactory, Registry, Result};

/// Register the PipeWire output in a host's registry.
pub fn register(registry: &Registry) {
    registry.register_audio_sink(Arc::new(AudioFactory));
}

/// Creates a PipeWire output for mono or stereo interleaved f32 audio.
#[derive(Default)]
pub struct AudioFactory;

impl AudioSinkFactory for AudioFactory {
    fn id(&self) -> &str {
        "linux.pipewire"
    }

    fn supports(&self, format: &AudioFormat) -> bool {
        stream::supports(format)
    }

    fn create(&self, format: &AudioFormat) -> Result<Box<dyn AudioSink>> {
        Ok(Box::new(stream::Output::new(format)?))
    }
}
