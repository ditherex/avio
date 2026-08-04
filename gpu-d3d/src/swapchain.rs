//! DXGI swapchain wrapper.

use crate::GpuD3dError;

/// A DXGI swapchain for a single Win32 window.
pub struct DxgiSwapchain {
    _private: (),
}

impl DxgiSwapchain {
    /// Create or resize the DXGI swapchain.
    ///
    /// TODO(Phase 4): IDXGIFactory2::CreateSwapChainForHwnd / ResizeBuffers.
    pub fn create_or_resize(
        _device: &super::device::D3dDevice,
        _hwnd: *mut std::ffi::c_void,
        _width: u32,
        _height: u32,
    ) -> Result<Self, GpuD3dError> {
        #[cfg(not(any(feature = "d3d11", feature = "d3d12")))]
        return Err(GpuD3dError::NotBuilt);
        #[cfg(any(feature = "d3d11", feature = "d3d12"))]
        Err(GpuD3dError::Swapchain {
            hresult: 0x80004001,
            msg: "not yet implemented".into(),
        })
    }
}
