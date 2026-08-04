//! `engine-gpu-metal` — objc2-metal based Metal backend (macOS only).
//!
//! Responsibilities:
//! * `MTLDevice` selection and command queue creation.
//! * Drawable presentation via `CAMetalLayer`.
//! * Exports `MTLTexture` handles through the C ABI.
//!
//! # Feature flags
//!
//! | Flag    | Effect |
//! |---------|--------|
//! | `metal` | Links `objc2-metal` + `objc2-foundation`. Without it every call returns [`GpuMetalError::NotBuilt`]. |

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]
#![cfg_attr(not(target_os = "macos"), allow(unused))]

pub mod device;
pub mod frame;

pub use device::MetalDevice;
pub use frame::MetalFrame;

use engine_core::EngineError;
use thiserror::Error;

/// Metal-specific error type.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GpuMetalError {
    /// The `metal` feature was not enabled at compile time.
    #[error("engine-gpu-metal compiled without the 'metal' feature")]
    NotBuilt,

    /// No `MTLDevice` was found on this system.
    #[error("no MTLDevice available")]
    NoDevice,

    /// A Metal API call returned an `NSError`.
    #[error("Metal error: {0}")]
    Metal(String),
}

impl From<GpuMetalError> for EngineError {
    fn from(e: GpuMetalError) -> Self {
        EngineError::GpuError {
            backend: "metal".into(),
            msg: e.to_string(),
        }
    }
}
