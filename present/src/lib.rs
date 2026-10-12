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

pub mod presenter;
pub mod surface;
pub mod window;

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

    /// Vulkan-specific presentation error.
    #[error("vulkan present error: {0}")]
    Vulkan(String),
}
