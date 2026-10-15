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

pub mod converter;
pub mod device;
pub mod frame;
pub mod swapchain;
pub mod sync;

#[cfg(all(test, target_os = "windows", any(feature = "d3d11", feature = "d3d12")))]
mod device_tests;
#[cfg(all(test, target_os = "windows", feature = "d3d11"))]
mod caps_probe_tests;
#[cfg(all(test, target_os = "windows", feature = "d3d11"))]
mod rgba_row_tests;

pub use converter::VideoConverter;
pub use device::{D3d12Device, D3dDevice};
pub use frame::D3dFrame;
pub use swapchain::DxgiSwapchain;
#[cfg(feature = "d3d11")]
pub use sync::wait_for_event;
pub use sync::WaitConfig;

use engine_core::EngineError;
use thiserror::Error;

/// `E_FAIL` (0x80004005).
pub(crate) const E_FAIL: u32 = 0x8000_4005;
/// `E_INVALIDARG` (0x80070057).
pub(crate) const E_INVALIDARG: u32 = 0x8007_0057;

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

    /// A format avio requires is not usable on this device.
    #[cfg(feature = "d3d11")]
    #[error("D3D11 device does not support {format:?} for {capability}")]
    UnsupportedFormat {
        /// The `DXGI_FORMAT` avio requires.
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        /// Which capability was missing, for the error text.
        capability: String,
    },

    /// The device was created below the feature level avio requires.
    #[cfg(feature = "d3d11")]
    #[error("D3D11 feature level {got} is below the required {need}")]
    UnsupportedFeatureLevel {
        /// What the device actually reported.
        got: String,
        /// What avio requires.
        need: String,
    },

    /// A D3D11 event-query wait timed out before the GPU drained.
    #[error("D3D11 event query timed out after {waited_ms} ms ({polls} polls without completion)")]
    QueryTimeout {
        /// Wall-clock milliseconds waited.
        waited_ms: u64,
        /// `GetData` polls issued.
        polls: u32,
    },

    /// A D3D11 event-query wait failed (HRESULT).
    #[error("D3D11 event query failed (HRESULT {hresult:#010x}): {msg}")]
    QueryFailed {
        /// The failing HRESULT.
        hresult: u32,
        /// What was being attempted, for the error text.
        msg: String,
    },
}

impl From<GpuD3dError> for EngineError {
    fn from(e: GpuD3dError) -> Self {
        EngineError::GpuError {
            backend: "d3d".into(),
            msg: e.to_string(),
        }
    }
}
