//! `engine-interop` — per-(decode-surface × GPU-backend) zero-copy import shims.
//!
//! This is **the core original work** of the media engine. Each module
//! corresponds to exactly one row in the interop matrix:
//!
//! | Module                         | Decode surface | GPU backend | Path |
//! |-------------------------------|----------------|-------------|------|
//! | `linux_vaapi_vulkan`           | VA-API         | Vulkan      | DMA-BUF + `VK_EXT_external_memory_dma_buf` |
//! | `linux_nvdec_vulkan`           | NVDEC          | Vulkan      | CUDA↔Vulkan external memory |
//! | `windows_d3d11va_d3d`          | D3D11VA        | D3D11/12    | Native DXGI, no cross-API hop |
//! | `windows_d3d11va_vulkan`       | D3D11VA        | Vulkan      | NT shared handle → `VK_KHR_external_memory_win32` |
//! | `macos_videotoolbox_metal`     | VideoToolbox   | Metal       | `CVMetalTextureCache` (rewrite pending, docs/30) |
//!
//! Every module has the same shape:
//! 1. Accept a [`HwFrame`](engine_decode::HwFrame) from the decode pipeline.
//! 2. Import the native surface into the target GPU backend without a CPU copy.
//! 3. Return a backend-specific frame handle that owns the GPU resource.
//!
//! Each module is feature-gated (see `Cargo.toml`). Building for Linux only
//! pulls in the Linux modules; the Windows and macOS modules compile to nothing.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

// ── Linux interop modules ──────────────────────────────────────────────────

// linux_vaapi_vulkan is always declared; the file contains a stub for
// non-linux / non-feature builds.
pub mod linux_vaapi_vulkan;

// NVDEC references Linux-only HwSurfaceHandle variant; gate on Linux.
#[cfg(target_os = "linux")]
pub mod linux_nvdec_vulkan;

// ── Windows interop modules ────────────────────────────────────────────────

#[cfg(target_os = "windows")]
pub mod windows_d3d11va_d3d;

#[cfg(target_os = "windows")]
pub mod windows_d3d11va_vulkan;

// ── macOS interop modules ──────────────────────────────────────────────────

#[cfg(target_os = "macos")]
pub mod macos_videotoolbox_metal;

// ── Shared interop error type ──────────────────────────────────────────────

use thiserror::Error;

/// Interop-level errors reported by any of the five shims.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InteropError {
    /// The interop module was compiled out (feature flag not set).
    #[error("interop module not compiled: {0}")]
    NotBuilt(String),

    /// The incoming [`HwFrame`] surface type does not match this module.
    #[error("surface type mismatch: expected {expected}, got {got}")]
    SurfaceTypeMismatch { expected: String, got: String },

    /// The DMA-BUF export or import failed (Linux/VA-API/Vulkan path).
    #[error("DMA-BUF error: {0}")]
    DmaBuf(String),

    /// An IOSurface wrap or MTLTexture creation failed (macOS path).
    #[error("IOSurface/MTLTexture error: {0}")]
    IoSurface(String),

    /// NT shared handle creation or import failed (Windows/Vulkan path).
    #[error("NT shared handle error: {0}")]
    NtSharedHandle(String),

    /// Vulkan external memory import failed.
    #[error("Vulkan external memory import failed: {0}")]
    VkExternalMemory(String),

    /// A Vulkan API call failed during interop.
    #[error("Vulkan error during interop: {0}")]
    Vulkan(String),

    /// VA-API surface export failed.
    #[error("VA-API export failed: {0}")]
    VaapiExport(String),

    /// The decoded surface pixel format is not supported by this interop path.
    #[error("unsupported surface format: {0}")]
    UnsupportedFormat(String),

    /// D3D resource sharing failed.
    #[error("D3D resource sharing failed (HRESULT {hresult:#010x}): {msg}")]
    D3dShare { hresult: u32, msg: String },

    /// Catch-all for unexpected errors.
    #[error("interop error: {0}")]
    Other(String),
}

impl From<InteropError> for engine_core::EngineError {
    fn from(e: InteropError) -> Self {
        engine_core::EngineError::InteropError(e.to_string())
    }
}
