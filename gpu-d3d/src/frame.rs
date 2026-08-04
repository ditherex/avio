//! A processed frame as a D3D11/D3D12 resource handle.

/// A GPU-side frame backed by a D3D11 texture or D3D12 resource.
pub struct D3dFrame {
    /// Raw `ID3D11Texture2D *` or `ID3D12Resource *` pointer.
    pub resource_ptr: *mut std::ffi::c_void,
    /// Subresource index (relevant for D3D11 texture arrays).
    pub subresource: u32,
    /// Width / height of the frame.
    pub width: u32,
    pub height: u32,
    /// DXGI_FORMAT value.
    pub dxgi_format: u32,
    /// Whether this is a D3D12 resource (true) or D3D11 (false).
    pub is_d3d12: bool,
}

unsafe impl Send for D3dFrame {}
unsafe impl Sync for D3dFrame {}
