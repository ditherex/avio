//! Windows: D3D11VA decode surface → D3D11 / D3D12 (native, no cross-API hop).
//!
//! # Import path
//!
//! D3D11VA decoded frames already live in `ID3D11Texture2D` texture arrays.
//! No cross-API hop is required — the decoder and the renderer share the same
//! DXGI device. The only work here is:
//!
//! 1. Extract the `ID3D11Texture2D` pointer + subresource index from `AVFrame`.
//! 2. Optionally promote to a D3D12 resource via `ID3D12Device::OpenSharedHandle`
//!    when the consumer wants a D3D12 resource.
//!
//! # References (to be filled in from mpv source)
//!
//! * mpv: `video/decode/d3d11va.c`
//! * mpv: `video/out/d3d11/hwdec_d3d11va.c`

use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_d3d::D3dDevice;

/// Import a D3D11VA surface into a D3D11 frame handle (zero-copy, native path).
pub fn import_d3d11va_to_d3d(
    frame: &HwFrame,
    _device: &D3dDevice,
) -> Result<engine_gpu_d3d::D3dFrame, InteropError> {
    let HwSurfaceHandle::D3d11va {
        texture_ptr,
        subresource,
    } = &frame.handle
    else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "d3d11va".into(),
            got: "other".into(),
        });
    };

    tracing::debug!(subresource, "importing D3D11VA surface into D3D11 (native)");

    // ── Native handoff ─────────────────────────────────────────────────────
    // TODO(Phase 4): AddRef the texture pointer, wrap it in D3dFrame.
    // No copy needed — decoder and renderer share the same D3D11 device.

    let _ = (texture_ptr, subresource);

    Err(InteropError::NotBuilt(
        "windows_d3d11va_d3d not yet implemented".into(),
    ))
}
