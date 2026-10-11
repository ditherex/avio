//! Windows: D3D11VA decode surface → D3D11 / D3D12 (native, no cross-API hop).
//!
//! # Import path
//!
//! D3D11VA decoded frames already live in `ID3D11Texture2D` texture arrays.
//! No cross-API hop is required — the decoder and the renderer share the same
//! DXGI device. The only work here is:
//!
//! 1. Take the `ID3D11Texture2D` pointer + subresource index the decode crate
//!    extracted from `AVFrame.data[0]` / `data[1]` into the `D3d11va` handle.
//! 2. `AddRef` the texture and wrap it in a [`D3dFrame`](engine_gpu_d3d::D3dFrame)
//!    (zero-copy, `AddRef`-only — no staging texture, no `Map`), with the
//!    per-plane SRVs built at import and dims/format read from `GetDesc`.
//! 3. Hold the source `AVFrame` clone until `engine_release_frame` (the
//!    `AddRef` pins the texture, not the pool slot).
//!
//! # References
//!
//! * mpv `video/out/d3d11/hwdec_d3d11va.c` (`mapper_map` :247-282 — texture +
//!   subresource read, `GetDesc` dims, zero-copy wrap; format table :34-52 —
//!   NV12 → `r8`/`rg8`, P010/P016 → `r16`/`rg16`)
//! * mpv `video/d3d.c` (`d3d11_wrap_device_ref` :160-174 — alloc + store +
//!   init; `d3d11_refine_hwframes` :144-156 — `BindFlags |= SHADER_RESOURCE`
//!   unless yuv420p; `d3d11_check_decoding` gate :74-82)
//! * mpv `video/decode/vd_lavc.c` (`get_format_hwdec` :1052-1088 — linear
//!   scan, `hwdec_failed` on NONE; `init_generic_hwaccel` pool :953-1004)
//! * FFmpeg `libavutil/hwcontext_d3d11va.h` (`data[0]`/`data[1]` contract,
//!   array-texture requirement, recursive-lock contract)

use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_d3d::{D3dDevice, D3dFrame};

/// Import a D3D11VA surface into a D3D11 frame handle (zero-copy, native path).
///
/// Anything else (wrong surface type, unsupported texture format, lost
/// device) is an [`InteropError`] variant, never a silent skip: the Tier-1
/// prober falls through on these (docs/14 §4a).
pub fn import_d3d11va_to_d3d(
    frame: &HwFrame,
    device: &D3dDevice,
) -> Result<D3dFrame, InteropError> {
    let (texture_ptr, subresource) = match &frame.handle {
        HwSurfaceHandle::D3d11va {
            texture_ptr,
            subresource,
        } => (*texture_ptr, *subresource),
        HwSurfaceHandle::Software { .. } => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "software".into(),
            });
        }
        _ => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "other".into(),
            });
        }
    };

    tracing::debug!(subresource, "importing D3D11VA surface into D3D11 (native)");

    // Without the `windows-d3d11va-d3d` feature there is no `d3d11` device to
    // import with — report "not compiled", not a sharing failure.
    #[cfg(not(feature = "windows-d3d11va-d3d"))]
    {
        let _ = (texture_ptr, subresource, device, frame);
        return Err(InteropError::NotBuilt(
            "windows_d3d11va_d3d compiled without the 'windows-d3d11va-d3d' feature".into(),
        ));
    }

    // Native handoff: AddRef + wrap. The `windows-d3d11va-d3d` feature
    // enables `engine-gpu-d3d/d3d11`, so `device_ptr` exists here.
    //
    // SAFETY: `texture_ptr` is the live decoder texture borrowed from the
    // pool slot the `HwFrame`'s drop guard keeps alive, and `device_ptr` is
    // the live shared device that decoded it (single-device rule, docs/19
    // §1f). `wrap_d3d11va` re-validates (null → clean error) and AddRefs
    // exactly once; the cloned drop guard below keeps the pool slot busy
    // until the returned frame drops.
    #[cfg(feature = "windows-d3d11va-d3d")]
    {
        let guard = frame.drop_guard();
        let pts_us = frame.pts_us;
        let frame = unsafe {
            D3dFrame::wrap_d3d11va(texture_ptr, subresource, pts_us, device.device_ptr(), guard)
        };
        return frame.map_err(|e| match e {
            engine_gpu_d3d::GpuD3dError::DeviceCreate { hresult, msg } => {
                InteropError::D3dShare { hresult, msg }
            }
            other => InteropError::Other(format!("d3d11va import failed: {other}")),
        });
    }
}
