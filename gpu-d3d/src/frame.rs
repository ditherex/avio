//! A decoded video frame as a D3D11 texture handle (docs/19 §1c).
//!
//! [`D3dFrame`] owns an `ID3D11Texture2D` (an array-texture slice selected by
//! [`D3dFrame::subresource`]) plus the metadata the present path needs. It is
//! the D3D11 analog of the Vulkan frame: the texture is shared zero-copy with
//! the decoder, never staged or mapped (Tier-1 staging lives on a separate
//! branch per docs/19 §1d).

use crate::GpuD3dError;
use std::ffi::c_void;
use std::sync::Arc;

/// A GPU-side frame backed by a D3D11 texture or D3D12 resource.
///
/// # Ownership
///
/// * On Windows with the `d3d11` feature, [`D3dFrame::wrap_d3d11va`] `AddRef`s
///   the decoder texture exactly once and holds that reference in
///   `owned_texture`; dropping the frame releases exactly that reference.
///   `resource_ptr` is a borrowed view of the same texture — `AddRef` it
///   before keeping it past the frame.
/// * `source_guard` holds the source `AVFrame` clone (the decode crate's drop
///   guard). `AddRef` pins the *texture*, not the *pool slot* — the slot only
///   returns when the frame's buffer reference drops — so the guard must live
///   until `engine_release_frame` (docs/19 §1d, extending the `_drop_guard`
///   lifetime rule from `docs/04-decisions.md`).
///
/// # Drop
///
/// D3D11 reference counting is thread-safe (releases are serialised inside the
/// runtime), so `Drop` may run on any thread. There is no
/// render-thread-teardown constraint here — that is why this type needs none
/// of the `recycle_drop` machinery the Vulkan frame needs. Stated explicitly
/// so a future edit does not "fix" this toward a teardown queue.
pub struct D3dFrame {
    /// Borrowed `ID3D11Texture2D *` (or `ID3D12Resource *`) view of the owned
    /// texture. Valid while `self` is alive; `AddRef` before keeping it.
    pub resource_ptr: *mut c_void,
    /// Array slice within the decoder's array texture (D3D11VA surfaces are
    /// texture *arrays*; mpv `video/out/d3d11/hwdec_d3d11va.c:247-282` reads
    /// the frame as texture + subresource index).
    pub subresource: u32,
    /// Width / height of the frame in pixels.
    pub width: u32,
    /// Width / height of the frame in pixels.
    pub height: u32,
    /// `DXGI_FORMAT` value, read from `GetDesc` at import — never from the
    /// `AVFrame` w/h (mpv `hwdec_d3d11va.c:249-252`).
    pub dxgi_format: u32,
    /// Whether this is a D3D12 resource (true) or D3D11 (false).
    pub is_d3d12: bool,
    /// Presentation timestamp in microseconds, copied from the source frame.
    pub pts_us: i64,
    /// Holds the source `AVFrame` clone alive until `engine_release_frame`.
    /// `None` only for frames built with [`D3dFrame::new`] (borrowed handles
    /// with no decoder pool slot behind them).
    source_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// The owned `AddRef` on the decoder texture (Windows + `d3d11` only).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    owned_texture: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    /// Per-plane shader-resource views built at import (NV12 → R8 + R8G8;
    /// P010/P016 → R16 + R16G16). The embedder samples these, never the raw
    /// video texture (docs/19 §1d; mpv format table
    /// `video/out/d3d11/hwdec_d3d11va.c:34-52`).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    plane_views: [Option<windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>; 2],
}

// SAFETY: `resource_ptr` is only ever shared as a borrowed view (callers must
// `AddRef` before keeping it); the owned COM handles are `NonNull` wrappers
// (unconditionally `Send + Sync`) over a free-threaded D3D11 runtime whose
// `AddRef`/`Release` are thread-safe; `source_guard` is `Send + Sync`.
unsafe impl Send for D3dFrame {}
unsafe impl Sync for D3dFrame {}

impl D3dFrame {
    /// Build a frame from already-known fields, with no owned texture and no
    /// source guard.
    ///
    /// For borrowed handles with no decoder pool slot behind them (tests, the
    /// Tier-2 upload path). Native decode frames must use
    /// [`D3dFrame::wrap_d3d11va`], which `AddRef`s and holds the pool slot.
    pub fn new(
        resource_ptr: *mut c_void,
        subresource: u32,
        width: u32,
        height: u32,
        dxgi_format: u32,
        is_d3d12: bool,
        pts_us: i64,
    ) -> Self {
        Self {
            resource_ptr,
            subresource,
            width,
            height,
            dxgi_format,
            is_d3d12,
            pts_us,
            source_guard: None,
            #[cfg(all(target_os = "windows", feature = "d3d11"))]
            owned_texture: None,
            #[cfg(all(target_os = "windows", feature = "d3d11"))]
            plane_views: [None, None],
        }
    }

    /// Clone the source-frame guard (keeps the decoder pool slot busy).
    pub fn source_guard(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        self.source_guard.clone()
    }

    /// The owned decoder texture (the `AddRef` taken at import), if this
    /// frame was built by [`D3dFrame::wrap_d3d11va`].
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    pub fn texture(
        &self,
    ) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.owned_texture.as_ref()
    }

    /// The per-plane shader-resource view for `plane` (0 = luma, 1 = chroma),
    /// built at import — what the embedder samples.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    pub fn plane_view(
        &self,
        plane: usize,
    ) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView> {
        self.plane_views.get(plane)?.as_ref()
    }

    /// Wrap a borrowed D3D11VA decode texture: `AddRef`, read dims/format from
    /// `GetDesc`, fail closed unless the texture is sampleable, and build the
    /// per-plane SRVs at import (Windows + `d3d11` only).
    ///
    /// Zero-copy, `AddRef`-only: no staging texture, no `Map` (docs/19 §1d —
    /// staging + `Map` is the Tier-1 fallback pattern per mpv
    /// `video/out/d3d11/hwdec_dxva2dxgi.c:205-225,324`, never this path).
    ///
    /// # Safety
    ///
    /// `texture_ptr` must be null or a live `ID3D11Texture2D *`; `device_ptr`
    /// must be null or a live `ID3D11Device *` on the same device that decoded
    /// the texture. A null texture is a clean error, not UB (`from_raw_borrowed`
    /// reports it as `None`); anything else non-live is UB per the usual COM
    /// contract (docs/20 §3.2: a bogus COM pointer aborts, it does not error).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    pub unsafe fn wrap_d3d11va(
        texture_ptr: *mut c_void,
        subresource: u32,
        pts_us: i64,
        device_ptr: *mut c_void,
        source_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
    ) -> Result<Self, GpuD3dError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_FLAG, D3D11_BIND_SHADER_RESOURCE, D3D11_SHADER_RESOURCE_VIEW_DESC,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_ARRAY_SRV, ID3D11Device,
            ID3D11ShaderResourceView, ID3D11Texture2D,
        };
        use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2DARRAY;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_P016,
            DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R16G16_UNORM,
            DXGI_FORMAT_R16_UNORM,
        };
        use windows::core::Interface as _;

        // ── Adopt (AddRef exactly once) ──────────────────────────────────
        // Same pattern as `adopt_device` in `device.rs`: `from_raw_borrowed`
        // borrows with no refcount change, `clone` AddRefs once. Never
        // `from_raw` (owned-without-AddRef: over-releases the caller by one —
        // docs/20 §1.3).
        //
        // SAFETY: caller contract — live texture or null.
        let borrowed =
            unsafe { ID3D11Texture2D::from_raw_borrowed(&texture_ptr) }.ok_or(
                GpuD3dError::DeviceCreate {
                    hresult: crate::E_INVALIDARG,
                    msg: "d3d11va import given a null texture pointer".into(),
                },
            )?;
        // `borrowed` is a live borrow, so cloning AddRefs a reference that
        // exists. This one clone is the only reference ever released.
        let texture: ID3D11Texture2D = borrowed.clone();

        // ── Dims + format from GetDesc, never AVFrame w/h ────────────────
        // mpv `video/out/d3d11/hwdec_d3d11va.c:249-252`. The decode texture
        // may include padding, so the texture size is authoritative.
        let mut desc = std::mem::MaybeUninit::<
            windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC,
        >::zeroed();
        // SAFETY: `texture` is live; `GetDesc` fully initialises the struct.
        unsafe { texture.GetDesc(desc.as_mut_ptr()) };
        // SAFETY: initialised by the `GetDesc` call above.
        let desc = unsafe { desc.assume_init() };

        let slice_ok = subresource < desc.ArraySize;
        if !slice_ok {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "d3d11va subresource {subresource} out of range (array size {})",
                    desc.ArraySize
                ),
            });
        }

        // ── SHADER_RESOURCE fail-closed ──────────────────────────────────
        // The frames context must carry `BIND_SHADER_RESOURCE` (set by the
        // decode crate's refine step, mirroring mpv `video/d3d.c:144-156`),
        // or the embedder cannot sample the texture at all. A missing flag
        // is a clear error here, never a black screen (docs/19 §1d). mpv's
        // own wrap fails the same way (`ra_d3d11.c:646-649`).
        //
        // `BindFlags` is a plain `u32`; the flag consts are
        // `D3D11_BIND_FLAG(i32)` (docs/20 §1.5) — hence the cast.
        if (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) == 0 {
            return Err(GpuD3dError::UnsupportedFormat {
                format: desc.Format,
                capability: "shader resource (frames context lacks BIND_SHADER_RESOURCE)".into(),
            });
        }
        // Keep the decoder-bind-flag name next to its value so a reader can
        // check the gate this texture passed at wrap time: decode targets
        // carry `D3D11_BIND_DECODER` (512).
        let _decoder_flag: D3D11_BIND_FLAG =
            windows::Win32::Graphics::Direct3D11::D3D11_BIND_DECODER;

        // ── Format gate (NV12 / P010 / P016 only) ────────────────────────
        // mpv format table `video/out/d3d11/hwdec_d3d11va.c:34-52`:
        // NV12 → {"r8","rg8"}, P010/P016 → {"r16","rg16"}. Anything else
        // (notably `420_OPAQUE` from a yuv420p frames context, which has no
        // shader support per `video/d3d.c:149-151`) is an `InteropError`
        // upstream, surfaced here as `UnsupportedFormat`.
        let plane_formats: [DXGI_FORMAT; 2] = if desc.Format == DXGI_FORMAT_NV12 {
            [DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM]
        } else if desc.Format == DXGI_FORMAT_P010 || desc.Format == DXGI_FORMAT_P016 {
            [DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM]
        } else {
            return Err(GpuD3dError::UnsupportedFormat {
                format: desc.Format,
                capability: "video sampling (v1: NV12/P010/P016 only)".into(),
            });
        };

        // ── Borrow the device (no refcount change) ───────────────────────
        // `device_ptr` stays owned by the caller's `D3dDevice`;
        // `CreateShaderResourceView` only reads the vtable.
        //
        // SAFETY: caller contract — live device or null.
        let device_borrowed =
            unsafe { ID3D11Device::from_raw_borrowed(&device_ptr) }.ok_or(
                GpuD3dError::DeviceCreate {
                    hresult: crate::E_INVALIDARG,
                    msg: "d3d11va import given a null device pointer".into(),
                },
            )?;

        // ── Per-plane SRVs at import ─────────────────────────────────────
        // mpv `ra_d3d11.c:300-342`: explicit plane format plus
        // `TEXTURE2DARRAY{FirstArraySlice=slice,Size=1}` so each view samples
        // exactly this frame's slice.
        let mut plane_views: [Option<ID3D11ShaderResourceView>; 2] = [None, None];
        for (i, plane_format) in plane_formats.iter().enumerate() {
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: *plane_format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: subresource,
                        ArraySize: 1,
                    },
                },
            };
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            // SAFETY: `device_borrowed` and `texture` are live; `srv_desc`
            // is a fully initialised local; `srv` receives the new reference.
            unsafe {
                device_borrowed.CreateShaderResourceView(
                    &texture,
                    Some(&srv_desc),
                    Some(&mut srv),
                )
            }
            .map_err(|e| GpuD3dError::SharedHandle(format!(
                "CreateShaderResourceView failed for plane {i} ({e})"
            )))?;
            let srv = srv.ok_or_else(|| {
                GpuD3dError::SharedHandle(format!(
                    "CreateShaderResourceView returned success with no view for plane {i}"
                ))
            })?;
            plane_views[i] = Some(srv);
        }

        // Borrowed view only: the texture stays owned by `owned_texture`, and
        // the caller must AddRef before keeping this pointer past the frame.
        let resource_ptr = texture.as_raw();

        Ok(Self {
            resource_ptr,
            subresource,
            width: desc.Width,
            height: desc.Height,
            dxgi_format: desc.Format.0 as u32,
            is_d3d12: false,
            pts_us,
            source_guard,
            owned_texture: Some(texture),
            plane_views,
        })
    }

    /// Stub `wrap_d3d11va` for non-Windows / non-`d3d11` builds.
    ///
    /// Same name and signature as the real one so the (Windows-only) import
    /// shim calls one API on every config; always reports "not built" so a
    /// caller can tell "not compiled" from "compiled but unavailable".
    #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
    pub unsafe fn wrap_d3d11va(
        texture_ptr: *mut c_void,
        subresource: u32,
        pts_us: i64,
        device_ptr: *mut c_void,
        source_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
    ) -> Result<Self, GpuD3dError> {
        let _ = (texture_ptr, subresource, pts_us, device_ptr, source_guard);
        Err(GpuD3dError::NotBuilt)
    }
}
