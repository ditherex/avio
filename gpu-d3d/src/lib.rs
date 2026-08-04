//! `engine-gpu-d3d` — Direct3D 11 / 12 backend (Windows only).
//!
//! Responsibilities:
//! * D3D11 and D3D12 device creation, wrapping a caller-supplied device or
//!   creating a new one.
//! * DXGI swapchain management.
//! * Memory allocation via `gpu-allocator` (D3D12 path).
//! * Exports `ID3D12Resource *` / `ID3D11Texture2D *` handles through the C ABI.
//!
//! # Feature flags
//!
//! | Flag    | Effect |
//! |---------|--------|
//! | `d3d11` | Links `windows-rs` D3D11 + DXGI interfaces. |
//! | `d3d12` | Links `windows-rs` D3D12 + DXGI interfaces. |

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]
#![cfg_attr(not(target_os = "windows"), allow(unused))]

pub mod device;
pub mod frame;
pub mod swapchain;

pub use device::D3dDevice;
pub use frame::D3dFrame;

use engine_core::EngineError;
use thiserror::Error;

/// D3D-specific error type.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GpuD3dError {
    /// No D3D feature was enabled at compile time.
    #[error("engine-gpu-d3d compiled without 'd3d11' or 'd3d12' feature")]
    NotBuilt,

    /// Device creation failed (HRESULT).
    #[error("D3D device creation failed (HRESULT {hresult:#010x}): {msg}")]
    DeviceCreate { hresult: u32, msg: String },

    /// DXGI swapchain error.
    #[error("DXGI swapchain error (HRESULT {hresult:#010x}): {msg}")]
    Swapchain { hresult: u32, msg: String },

    /// NT shared handle creation / open failed.
    #[error("shared handle error: {0}")]
    SharedHandle(String),
}

impl From<GpuD3dError> for EngineError {
    fn from(e: GpuD3dError) -> Self {
        EngineError::GpuError {
            backend: "d3d".into(),
            msg: e.to_string(),
        }
    }
}
