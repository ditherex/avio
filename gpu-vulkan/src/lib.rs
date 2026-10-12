//! `engine-gpu-vulkan` — ash-based Vulkan backend.
//!
//! Responsibilities:
//! * Device + queue selection, logical device creation.
//! * Command buffer pools per render thread.
//! * Swapchain management (via `raw-window-handle`).
//! * Memory allocation façade over `gpu-allocator`.
//! * Exports `VkImage`/`VkDeviceMemory` handles that the C ABI hands to
//!   the consumer's UI compositor.
//!
//! # Feature flags
//!
//! | Flag     | Effect |
//! |----------|--------|
//! | `vulkan` | Links `ash` + `gpu-allocator`. Without it every call returns [`GpuError::NotBuilt`]. |

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod device;
pub mod frame;
pub mod swapchain;

pub use device::VulkanDevice;
pub use frame::VulkanFrame;

use engine_core::EngineError;
use thiserror::Error;

/// Vulkan-specific error type.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GpuVulkanError {
    /// The `vulkan` feature was not enabled at compile time.
    #[error("engine-gpu-vulkan compiled without the 'vulkan' feature")]
    NotBuilt,

    /// `vkCreateInstance` failed.
    #[error("vkCreateInstance failed: {0}")]
    InstanceCreate(String),

    /// No suitable physical device found.
    #[error("no suitable Vulkan physical device: {0}")]
    NoDevice(String),

    /// `vkCreateDevice` failed.
    #[error("vkCreateDevice failed: {0}")]
    DeviceCreate(String),

    /// An embedder-supplied Vulkan handle on the `wrap_external` path was
    /// null (fail-closed before the loader is touched). No ABI impact: the
    /// enum is `non_exhaustive` and this surfaces as a `GpuError` string.
    #[error("invalid external Vulkan handle: {0}")]
    InvalidExternalHandle(String),

    /// Swapchain creation or resize failed.
    #[error("swapchain error: {0}")]
    Swapchain(String),

    /// Memory allocation failed.
    #[error("memory allocation failed: {0}")]
    Allocation(String),

    /// The CPU frame pixel format or dimensions are outside the upload
    /// allowlist (v1: NV12/P010, nonzero even dimensions, strides covering
    /// the row). The caller falls through to the next tier.
    #[error("unsupported frame format for upload: {0}")]
    UnsupportedFormat(String),
}

impl From<GpuVulkanError> for EngineError {
    fn from(e: GpuVulkanError) -> Self {
        EngineError::GpuError {
            backend: "vulkan".into(),
            msg: e.to_string(),
        }
    }
}
