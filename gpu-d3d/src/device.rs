//! D3D11 / D3D12 device wrapper.

use crate::GpuD3dError;

/// An active D3D11 or D3D12 device.
pub struct D3dDevice {
    _private: (),
}

impl D3dDevice {
    /// Create or wrap a D3D11 device.
    ///
    /// When `native_device` is `Some(ptr)`, `ptr` must point to an
    /// `ID3D11Device *` that this engine will `AddRef` and share.
    pub fn create_d3d11(native_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuD3dError> {
        let _ = native_device;
        #[cfg(not(any(feature = "d3d11", feature = "d3d12")))]
        return Err(GpuD3dError::NotBuilt);
        #[cfg(any(feature = "d3d11", feature = "d3d12"))]
        {
            // TODO(Phase 4): D3D11CreateDevice / wrap existing device
            Err(GpuD3dError::DeviceCreate {
                hresult: 0x80004001, // E_NOTIMPL
                msg: "not yet implemented".into(),
            })
        }
    }

    /// Create or wrap a D3D12 device.
    pub fn create_d3d12(native_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuD3dError> {
        let _ = native_device;
        #[cfg(not(feature = "d3d12"))]
        return Err(GpuD3dError::NotBuilt);
        #[cfg(feature = "d3d12")]
        {
            // TODO(Phase 4): D3D12CreateDevice / wrap existing device
            Err(GpuD3dError::DeviceCreate {
                hresult: 0x80004001,
                msg: "not yet implemented".into(),
            })
        }
    }
}

unsafe impl Send for D3dDevice {}
unsafe impl Sync for D3dDevice {}
