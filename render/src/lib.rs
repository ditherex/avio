//! `engine-render` — shader pass pipeline.
//!
//! v1 strategy: FFI shim into **libplacebo** (`pl_renderer`, `pl_shader`) for
//! colour management, chroma reconstruction, debanding, and HDR tone-mapping.
//! This crate owns getting a texture *into* and *out of* libplacebo's `pl_tex`
//! — libplacebo owns the pixels while they're being processed.
//!
//! v2 (optional, later): selective replacement of specific passes with a native
//! shader IR once the C ABI is stable and the UI compositor wants to share a
//! single command buffer between video processing and compositing.
//!
//! # Feature flags
//!
//! | Flag         | Effect |
//! |--------------|--------|
//! | `libplacebo` | Link libplacebo via `pkg-config` and compile the C shim. Without it every render call returns [`RenderError::NotBuilt`]. |
//! | `libass`     | Link system libass via `pkg-config` and enable `ass::AssSubtitleRenderer`. Without it subtitle rasterization stays a [`NullSubtitleRenderer`] placeholder. |
//!
//! # Implementation notes
//!
//! The C shim (`src/engine_placebo_shim.c`, compiled by `build.rs`) isolates
//! all libplacebo struct construction from Rust.  The `ffi` module contains
//! the matching `extern "C"` declarations; `pipeline` contains the safe Rust
//! wrapper.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

/// Raw `extern "C"` bindings to the libplacebo C shim.
///
/// Only compiled when `build.rs` sets `has_libplacebo` via `rustc-cfg`.
/// Consumers should use [`RenderPipeline`] instead of this module directly.
pub mod ffi;

pub mod ass;
pub mod params;
pub mod pipeline;
pub mod subtitle;

#[cfg(feature = "libass")]
pub use ass::AssSubtitleRenderer;
pub use params::RenderParams;
pub use pipeline::{RenderOutput, RenderPipeline};
pub use subtitle::{
    blend_bgra_over_rgba, NullSubtitleRenderer, SubtitleBbox, SubtitleBitmap, SubtitleEvent,
    SubtitleEventKind, SubtitleOverlay, SubtitleRenderer,
};

use thiserror::Error;

/// Render-specific errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RenderError {
    /// The `libplacebo` feature was not enabled at compile time.
    #[error("engine-render compiled without the 'libplacebo' feature")]
    NotBuilt,

    /// libplacebo returned an error during renderer or shader creation.
    #[error("libplacebo error: {0}")]
    Placebo(String),

    /// The supplied texture format is not supported by the active render pipeline.
    #[error("unsupported texture format: {0}")]
    UnsupportedFormat(String),

    /// The libass subtitle backend failed (initialisation, track rebuild, …).
    #[error("subtitle error: {0}")]
    Subtitles(String),
}
