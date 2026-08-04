//! Engine-wide error type.

use thiserror::Error;

/// The top-level error type returned by all fallible engine operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EngineError {
    /// The requested GPU backend is not supported on this platform or build.
    #[error("GPU backend not available: {0}")]
    BackendUnavailable(String),

    /// A decode-level failure (FFmpeg returned an error code).
    #[error("Decode error (code {code}): {msg}")]
    DecodeError { code: i32, msg: String },

    /// A GPU-level failure with a backend-specific description.
    #[error("GPU error ({backend}): {msg}")]
    GpuError { backend: String, msg: String },

    /// Platform interop failure (e.g. DMA-BUF import, IOSurface wrap).
    #[error("Interop error: {0}")]
    InteropError(String),

    /// The engine was asked to perform an operation in an invalid state
    /// (e.g. `play` before `load_file`).
    #[error("Invalid state: {0}")]
    InvalidState(String),

    /// A resource (file, device, surface) was not found.
    #[error("Not found: {0}")]
    NotFound(String),

    /// The operation timed out.
    #[error("Timeout")]
    Timeout,

    /// An unexpected error wrapping an arbitrary cause.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl EngineError {
    /// Return the stable integer error code used in the C ABI.
    ///
    /// The mapping here must never change once `ENGINE_API_VERSION` is frozen.
    pub fn c_code(&self) -> i32 {
        match self {
            EngineError::BackendUnavailable(_) => -1,
            EngineError::DecodeError { .. } => -2,
            EngineError::GpuError { .. } => -3,
            EngineError::InteropError(_) => -4,
            EngineError::InvalidState(_) => -5,
            EngineError::NotFound(_) => -6,
            EngineError::Timeout => -7,
            EngineError::Other(_) => -100,
        }
    }
}
