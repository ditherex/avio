//! `engine-present` — native swapchain/surface per OS, raw-window-handle based.
//!
//! This crate wraps the platform swapchain selected at build time and drives
//! the final "blit-to-screen" step: acquiring a backbuffer, submitting the
//! processed frame, and presenting.
//!
//! The consumer UI library uses a different path — it receives the processed
//! frame as a native texture handle via `engine_acquire_frame` and composites
//! it itself. This crate is for the *standalone* window mode where the engine
//! drives its own window.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod cpu;
#[cfg(feature = "cpu-present")]
pub mod cpu_present;
pub mod presenter;
pub mod surface;
pub mod window;

pub use cpu::{CpuPixFmt, DamageRect, full_frame_damage};
#[cfg(feature = "cpu-present")]
pub use cpu_present::CpuPresenter;
pub use presenter::Presenter;
pub use surface::Surface;
pub use window::BorrowedWindow;

use thiserror::Error;

/// Presentation errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PresentError {
    /// No presentation backend is enabled.
    #[error("no presentation backend compiled")]
    NotBuilt,

    /// Swapchain is out of date; caller should resize.
    #[error("swapchain out of date")]
    OutOfDate,

    /// Presentation failed.
    #[error("present failed: {0}")]
    Present(String),

    /// Tier-3 CPU frame failed validation (bad dimensions, strides, or
    /// plane sizes). Fail-closed: the frame is dropped, never presented
    /// partially.
    #[error("invalid CPU frame: {0}")]
    InvalidFrame(String),

    /// Vulkan-specific presentation error.
    #[error("vulkan present error: {0}")]
    Vulkan(String),
}
