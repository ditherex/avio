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
pub mod upload;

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

    /// A Mode-A query or wrap entry deferred to Phase 3 on the Mac box
    /// (docs/24 §2.2: "no source"). Fail-closed: never a silent success.
    /// The message names the entry and the seed it will pin against.
    #[error("Metal entry deferred to Phase 3: {0}")]
    Deferred(String),

    /// No `MTLDevice` was found on this system.
    #[error("no MTLDevice available")]
    NoDevice,

    /// A Metal API call failed, or a Metal entry rejected its input
    /// (e.g. a null `id<MTLDevice>` on the wrap path — the message says so).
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

// ── Availability (auhal precedent: pure, headless-testable) ─────────────────
//
// `is_available` is the build capability; the live-device proof stays a
// Mac-box job. The Mode-A owner gates `engine_metal_wrap_device` wiring on
// this the same way selection gates AUHAL on `auhal_is_available`.

/// Whether this build can drive a live `MTLDevice`: macOS plus the `metal`
/// feature. Elsewhere every device entry fails honestly (see
/// [`GpuMetalError`]).
pub fn is_available() -> bool {
    cfg!(all(target_os = "macos", feature = "metal"))
}

/// Human-readable reason a live open is unavailable. Surfaced in every
/// [`GpuMetalError`] the stub paths return.
pub fn unavailable_reason() -> &'static str {
    #[cfg(all(target_os = "macos", feature = "metal"))]
    {
        "Metal live device failed (see the error it returned)"
    }
    #[cfg(not(all(target_os = "macos", feature = "metal")))]
    {
        "Metal backend not wired in this build (needs macOS + --features metal)"
    }
}
