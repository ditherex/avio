//! A decoded video frame as a D3D11 texture handle (docs/19 §1c).
//!
//! [`D3dFrame`] owns an `ID3D11Texture2D` (an array-texture slice selected by
//! [`D3dFrame::subresource`]) plus the metadata the present path needs. It is
//! the D3D11 analog of the Vulkan frame: the texture is shared zero-copy with
//! the decoder, never staged or mapped (Tier-1 staging lives on a separate
//! branch per docs/19 §1d).

use crate::GpuD3dError;
use engine_decode::CpuFrame;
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
    /// The owned D3D12 committed resource (Windows + `d3d12` only), written
    /// by [`D3dFrame::upload_cpu_frame_d3d12`]. Dropping the frame releases
    /// it; the wrapped caller device is untouched (its lifetime belongs to
    /// the embedder — [`crate::D3d12Device`] no-teardown rule).
    #[cfg(all(target_os = "windows", feature = "d3d12"))]
    owned_resource: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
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
            #[cfg(all(target_os = "windows", feature = "d3d12"))]
            owned_resource: None,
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

    /// The owned D3D12 committed resource (the upload written at import), if
    /// this frame was built by [`D3dFrame::upload_cpu_frame_d3d12`].
    #[cfg(all(target_os = "windows", feature = "d3d12"))]
    pub fn resource_d3d12(
        &self,
    ) -> Option<&windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
        self.owned_resource.as_ref()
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
            D3D11_BIND_FLAG, D3D11_BIND_SHADER_RESOURCE, ID3D11Device, ID3D11Texture2D,
        };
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
        // exactly this frame's slice. Shared with the Tier-1 upload path
        // (`upload_cpu_frame`), so native and re-uploaded frames expose the
        // same sampling contract to the embedder.
        let plane_views =
            create_plane_views(&device_borrowed, &texture, plane_formats, subresource)?;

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
            #[cfg(all(target_os = "windows", feature = "d3d12"))]
            owned_resource: None,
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

    /// Tier-1 re-upload: `CpuFrame` bytes → owned `DEFAULT`-usage D3D11
    /// texture (Windows + `d3d11` only).
    ///
    /// The `render_d3d11va` Tier-1 branch (`ffi/src/playback.rs`) calls this
    /// after `readback_d3d11va_to_cpu`: the returned frame carries an owned
    /// texture + per-plane SRVs exactly like a native import, so it flows
    /// through the SAME `OutputFrame` / present tail (converter `blt` needs
    /// `texture()` to be `Some`). No second present tail exists.
    ///
    /// Texture shape mirrors a decode surface (`D3D11_BIND_DECODER |
    /// `D3D11_BIND_SHADER_RESOURCE`, single array slice) so the converter's
    /// `VideoProcessorInputView` and the embedder SRVs both accept it; the
    /// `UpdateSubresource` upload itself is legal on any `DEFAULT`-usage
    /// texture regardless of bind flags. The flag choice is
    /// construction-mirroring, to be confirmed by the T1-forced Pixel-2
    /// probe — never asserted from headers alone (docs/20 Part 7).
    ///
    /// Runs synchronously on the render thread under the device's own
    /// multithread lock (Track-B finding, docs/22 §1a); no fence, no new
    /// thread (docs/14 §8). Every failure is fail-closed via
    /// [`GpuD3dError`].
    ///
    /// No texture pool: one `DEFAULT` texture per re-uploaded frame
    /// (~3 MB at 1080p NV12 — acceptable for a fallback path, docs/14 §5),
    /// owned by the returned frame and released on drop. In-flight upload
    /// textures are bounded by the same evict-oldest output queue
    /// (`OUTPUT_QUEUE_DEPTH`) plus embedder-held frames that already bounds
    /// native frames; a general pool is explicitly out of scope (Step 2C
    /// stays hardware-gated).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    pub fn upload_cpu_frame(
        device: &crate::D3dDevice,
        cpu: &CpuFrame,
    ) -> Result<Self, GpuD3dError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Texture2D,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_UNKNOWN,
            DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface as _;

        // Gate first: a rejected pixfmt must never allocate (same
        // gate-before-copy ordering as the staging arm).
        let dxgi_u32 = upload_dxgi_format(cpu.pix_fmt).ok_or(GpuD3dError::UnsupportedFormat {
            format: DXGI_FORMAT_UNKNOWN,
            capability: format!(
                "cpu upload (v1: NV12/P010 only, got pix_fmt {})",
                cpu.pix_fmt
            ),
        })?;
        let dxgi_format: DXGI_FORMAT = if cpu.pix_fmt == CpuFrame::PIX_FMT_NV12 {
            DXGI_FORMAT_NV12
        } else {
            DXGI_FORMAT_P010
        };
        debug_assert_eq!(dxgi_format.0 as u32, dxgi_u32);
        if cpu.width == 0 || cpu.height == 0 || cpu.width % 2 != 0 || cpu.height % 2 != 0 {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "cpu upload given invalid dimensions {}x{} (must be nonzero even)",
                    cpu.width, cpu.height
                ),
            });
        }
        let (bytes, row_pitch) = compact_upload_buffer(cpu)?;
        let row_pitch_u32 = upload_row_pitch_u32(cpu.width, cpu.pix_fmt).ok_or_else(|| {
            GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!("cpu upload RowPitch {row_pitch} does not fit u32"),
            }
        })?;

        // Borrow the shared device (no refcount change — `device` stays owned
        // by the caller; `CreateTexture2D` only reads the vtable). Scoped
        // AddRef/Release pair nets zero (docs/20 §1.3).
        let raw = device.device_ptr();
        if raw.is_null() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "cpu upload given a null device pointer".into(),
            });
        }
        // SAFETY: `raw` is a live `ID3D11Device *` borrowed from `device`
        // (`device_ptr` contract), valid for the `&D3dDevice` borrow.
        let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&raw) }.ok_or(
            GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "cpu upload given a null device pointer".into(),
            },
        )?;
        let d3d: ID3D11Device = borrowed.clone();

        // Single-slice texture at container dims (the readback already
        // cropped padding: no 1088-row surplus rides along).
        let desc = D3D11_TEXTURE2D_DESC {
            Width: cpu.width,
            Height: cpu.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: `d3d` is live; `desc` is a fully initialised local;
        // `texture` receives the new reference.
        unsafe { d3d.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(|e| {
            GpuD3dError::DeviceCreate {
                hresult: e.code().0 as u32,
                msg: format!("cpu upload CreateTexture2D failed: {e}"),
            }
        })?;
        let texture = texture.ok_or_else(|| GpuD3dError::DeviceCreate {
            hresult: crate::E_FAIL,
            msg: "cpu upload CreateTexture2D succeeded with no texture".into(),
        })?;

        // Every immediate-context call runs inside the device lock (Track-B
        // finding). `UpdateSubresource` is queue-synchronous: it returns
        // after the copy is queued behind decoder writes on the single shared
        // device — no fence (docs/22 §1f).
        let _guard = device.enter_device_lock().ok_or_else(|| GpuD3dError::DeviceCreate {
            hresult: crate::E_FAIL,
            msg: "cpu upload refused: device exposes no ID3D11Multithread lock".into(),
        })?;
        let ctx = device.context();
        // SAFETY: `texture` is a live `DEFAULT`-usage texture; `bytes`
        // holds the validated contiguous upload range for its lifetime;
        // NULL box uploads the whole subresource 0.
        unsafe {
            ctx.UpdateSubresource(
                &texture,
                0,
                None,
                bytes.as_ptr() as *const c_void,
                row_pitch_u32,
                0,
            )
        };

        // Same sampling contract as a native import (shared helper, so the
        // two paths cannot drift): subresource 0 is the only slice.
        let plane_formats: [DXGI_FORMAT; 2] = if dxgi_format == DXGI_FORMAT_NV12 {
            [
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8_UNORM,
            ]
        } else {
            [
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UNORM,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16_UNORM,
            ]
        };
        let plane_views = create_plane_views(&d3d, &texture, plane_formats, 0)?;

        // Borrowed view only: the texture stays owned by `owned_texture`.
        let resource_ptr = texture.as_raw();

        Ok(Self {
            resource_ptr,
            subresource: 0,
            width: cpu.width,
            height: cpu.height,
            dxgi_format: dxgi_u32,
            is_d3d12: false,
            pts_us: cpu.pts_us,
            source_guard: None,
            owned_texture: Some(texture),
            #[cfg(all(target_os = "windows", feature = "d3d12"))]
            owned_resource: None,
            plane_views,
        })
    }

    /// Stub `upload_cpu_frame` for non-Windows / non-`d3d11` builds.
    ///
    /// Same name and signature so the (Windows-only) Tier-1 wiring calls one
    /// API on every config; always reports "not built".
    #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
    pub fn upload_cpu_frame(
        _device: &crate::D3dDevice,
        _cpu: &CpuFrame,
    ) -> Result<Self, GpuD3dError> {
        Err(GpuD3dError::NotBuilt)
    }

    /// Tier-1 re-upload for D3D12: `CpuFrame` bytes → owned committed
    /// resource in an `UPLOAD` heap (Windows + `d3d12` only).
    ///
    /// This is the D3D12 tail of the v1 path (2026-10-12 decision): the
    /// already-landed D3D11 staging readback (`readback_d3d11va_to_cpu`)
    /// produces the `CpuFrame`, and this entry uploads it into the caller's
    /// wrapped D3D12 device via `CreateCommittedResource` + two
    /// `WriteToSubresource` calls (luma plane = subresource 0, chroma plane
    /// = subresource 1). No D3D12 readback heap exists in v1 (docs/14 §4b);
    /// no native D3D12 decode interop either.
    ///
    /// The pure head (`upload_dxgi_format` gate, even-dimension rule,
    /// `compact_upload_buffer` stride-independent compaction) is shared with
    /// the D3D11 [`D3dFrame::upload_cpu_frame`], so the two tails cannot
    /// drift on format or layout math — only this device-specific tail
    /// differs.
    ///
    /// Runs synchronously on the calling (render) thread: `WriteToSubresource`
    /// is a CPU-side write that completes before it returns, so no command
    /// queue, no fence, and no new thread appear here (docs/14 §8). The CPU
    /// round-trip is adapter-agnostic, so no same-adapter check against the
    /// D3D11 decode device runs. Every failure is fail-closed via
    /// [`GpuD3dError`] with the driver's real HRESULT — never a black
    /// screen.
    ///
    /// No resource pool: one committed resource per re-uploaded frame,
    /// owned by the returned frame and released on drop (the wrapped caller
    /// device itself is never torn down — [`crate::D3d12Device`]
    /// no-teardown rule). In-flight uploads are bounded by the same
    /// evict-oldest output queue plus embedder-held frames that already
    /// bounds native frames.
    ///
    /// # Box-gated construction choices (all must be confirmed by the HW run)
    ///
    /// The windows-rs 0.62.2 crate carries no `///` contracts on any of
    /// these methods (generated bindings: signatures only), and this VM has
    /// no D3D12 runtime to probe (docs/20 Part 7, Tier 3). The following are
    /// construction-mirroring, never asserted from headers alone — the
    /// `#[ignore]`d `hw_upload_d3d12_writes_both_planes` test names the
    /// proof (synthetic NV12 `CpuFrame` → read back both planes → clean
    /// D3D11on12/debug-layer log):
    ///
    /// * `UPLOAD` heap + `GENERIC_READ` initial state (upload heaps admit no
    ///   other initial state).
    /// * Single-node masks (`CreationNodeMask = VisibleNodeMask = 1`).
    /// * `Layout = UNKNOWN` (driver-chosen), `Flags = NONE`,
    ///   `Alignment = 0` (default), single array slice, one mip.
    /// * Planar NV12/P010 addressed as two subresources (luma 0, chroma 1)
    ///   with the compact pitch as `SrcRowPitch` and the plane byte counts
    ///   as `SrcDepthPitch`.
    /// * Whether a later present stage may sample an `UPLOAD`-heap texture
    ///   directly (vs requiring a copy into a `DEFAULT`-heap resource) is
    ///   explicitly NOT claimed here — that needs the Pixel-stage HW run.
    #[cfg(all(target_os = "windows", feature = "d3d12"))]
    pub fn upload_cpu_frame_d3d12(
        device: &crate::D3d12Device,
        cpu: &CpuFrame,
    ) -> Result<Self, GpuD3dError> {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_FLAG_NONE,
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ID3D12Device, ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
        };
        use windows::core::Interface as _;

        // Gate first: a rejected pixfmt must never allocate (same
        // gate-before-copy ordering as the D3D11 upload and the staging arm).
        let dxgi_u32 = upload_dxgi_format(cpu.pix_fmt).ok_or(GpuD3dError::DeviceCreate {
            hresult: crate::E_INVALIDARG,
            msg: format!(
                "d3d12 cpu upload (v1: NV12/P010 only, got pix_fmt {})",
                cpu.pix_fmt
            ),
        })?;
        let dxgi_format: DXGI_FORMAT = if cpu.pix_fmt == CpuFrame::PIX_FMT_NV12 {
            DXGI_FORMAT_NV12
        } else {
            DXGI_FORMAT_P010
        };
        debug_assert_eq!(dxgi_format.0 as u32, dxgi_u32);
        if cpu.width == 0 || cpu.height == 0 || cpu.width % 2 != 0 || cpu.height % 2 != 0 {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "d3d12 cpu upload given invalid dimensions {}x{} (must be nonzero even)",
                    cpu.width, cpu.height
                ),
            });
        }
        let (bytes, row_pitch) = compact_upload_buffer(cpu)?;
        let row_pitch_u32 = upload_row_pitch_u32(cpu.width, cpu.pix_fmt).ok_or_else(|| {
            GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!("d3d12 cpu upload RowPitch {row_pitch} does not fit u32"),
            }
        })?;

        // The compact buffer holds luma rows then chroma rows at the compact
        // pitch (`compact_upload_buffer`: chroma base = pitch * height).
        let luma_len = row_pitch * cpu.height as usize;
        let chroma_len = row_pitch * cpu.height as usize / 2;
        let (luma, chroma) = bytes.split_at(luma_len);
        debug_assert_eq!(luma.len(), luma_len);
        debug_assert_eq!(chroma.len(), chroma_len);
        // `WriteToSubresource` takes both pitches as `u32`: a plane whose
        // byte count does not fit fails closed here, before the driver is
        // touched (same cast-is-the-gate rule as the `u32` row-pitch gate).
        let luma_depth_u32: u32 = luma_len.try_into().map_err(|_| GpuD3dError::DeviceCreate {
            hresult: crate::E_INVALIDARG,
            msg: format!("d3d12 cpu upload luma plane {luma_len} bytes does not fit u32 depth pitch"),
        })?;
        let chroma_depth_u32: u32 =
            chroma_len.try_into().map_err(|_| GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "d3d12 cpu upload chroma plane {chroma_len} bytes does not fit u32 depth pitch"
                ),
            })?;

        // Borrow the shared device (no refcount change — `device` stays owned
        // by the caller; `CreateCommittedResource` only reads the vtable).
        // Scoped AddRef/Release pair nets zero (docs/20 §1.3).
        let raw = device.device_ptr();
        if raw.is_null() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "d3d12 cpu upload given a null device pointer".into(),
            });
        }
        // SAFETY: `raw` is a live `ID3D12Device *` borrowed from `device`
        // (`device_ptr` contract), valid for the `&D3d12Device` borrow.
        let borrowed = unsafe { ID3D12Device::from_raw_borrowed(&raw) }.ok_or(
            GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "d3d12 cpu upload given a null device pointer".into(),
            },
        )?;
        let d3d: ID3D12Device = borrowed.clone();

        // Single-slice texture at container dims (the readback already
        // cropped padding: no 1088-row surplus rides along). See the
        // box-gated note above for every choice in these two structs.
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: cpu.width as u64,
            Height: cpu.height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: dxgi_format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: `d3d` is live; `heap`/`desc` are fully initialised locals;
        // `resource` receives the new reference; no clear value (not a
        // render-target/depth texture).
        unsafe {
            d3d.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: e.code().0 as u32,
            msg: format!("d3d12 cpu upload CreateCommittedResource failed: {e}"),
        })?;
        let resource = resource.ok_or_else(|| GpuD3dError::DeviceCreate {
            hresult: crate::E_FAIL,
            msg: "d3d12 cpu upload CreateCommittedResource succeeded with no resource".into(),
        })?;

        // CPU-side writes, synchronous by contract: each returns after its
        // plane lands, so no queue and no fence (docs/14 §8). NULL box
        // writes the whole subresource.
        // SAFETY: `resource` is a live UPLOAD-heap texture; `luma`/`chroma`
        // hold the validated plane ranges for the call.
        unsafe {
            resource.WriteToSubresource(
                0,
                None,
                luma.as_ptr() as *const c_void,
                row_pitch_u32,
                luma_depth_u32,
            )
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: e.code().0 as u32,
            msg: format!("d3d12 cpu upload WriteToSubresource(luma) failed: {e}"),
        })?;
        // SAFETY: same contract for the chroma plane (subresource 1).
        unsafe {
            resource.WriteToSubresource(
                1,
                None,
                chroma.as_ptr() as *const c_void,
                row_pitch_u32,
                chroma_depth_u32,
            )
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: e.code().0 as u32,
            msg: format!("d3d12 cpu upload WriteToSubresource(chroma) failed: {e}"),
        })?;

        // Dims + format from GetDesc, never assumed from the request (the
        // D3D11 `wrap_d3d11va` precedent — the texture size is authoritative).
        // SAFETY: `resource` is live; `GetDesc` only reads it.
        let got = unsafe { resource.GetDesc() };
        if got.Format != dxgi_format
            || got.Width != cpu.width as u64
            || got.Height != cpu.height
        {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_FAIL,
                msg: format!(
                    "d3d12 cpu upload GetDesc mismatch: want {:?} {}x{}, got {:?} {}x{}",
                    dxgi_format, cpu.width, cpu.height,
                    got.Format, got.Width, got.Height,
                ),
            });
        }

        // Borrowed view only: the resource stays owned by `owned_resource`.
        let resource_ptr = resource.as_raw();

        Ok(Self {
            resource_ptr,
            subresource: 0,
            width: cpu.width,
            height: cpu.height,
            dxgi_format: dxgi_u32,
            is_d3d12: true,
            pts_us: cpu.pts_us,
            source_guard: None,
            #[cfg(all(target_os = "windows", feature = "d3d11"))]
            owned_texture: None,
            #[cfg(all(target_os = "windows", feature = "d3d12"))]
            owned_resource: Some(resource),
            #[cfg(all(target_os = "windows", feature = "d3d11"))]
            plane_views: [None, None],
        })
    }

    /// Stub `upload_cpu_frame_d3d12` for non-Windows / non-`d3d12` builds.
    ///
    /// Same name and signature so the (Windows-only) Tier-1 wiring calls one
    /// API on every config; always reports "not built".
    #[cfg(not(all(target_os = "windows", feature = "d3d12")))]
    pub fn upload_cpu_frame_d3d12(
        _device: &crate::D3d12Device,
        _cpu: &CpuFrame,
    ) -> Result<Self, GpuD3dError> {
        Err(GpuD3dError::NotBuilt)
    }
}

// ── Shared per-plane SRV builder (Windows + `d3d11`) ─────────────────────────
//
// Extracted from `wrap_d3d11va` so the native import and the Tier-1 upload
// expose the identical sampling contract: explicit plane format plus
// `TEXTURE2DARRAY{FirstArraySlice, Size=1}` (mpv `ra_d3d11.c:300-342`).
#[cfg(all(target_os = "windows", feature = "d3d11"))]
fn create_plane_views(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    plane_formats: [windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT; 2],
    subresource: u32,
) -> Result<
    [Option<windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>; 2],
    GpuD3dError,
> {
    use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2DARRAY;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
        D3D11_TEX2D_ARRAY_SRV, ID3D11ShaderResourceView,
    };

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
        // SAFETY: `device` and `texture` are live; `srv_desc` is a fully
        // initialised local; `srv` receives the new reference.
        unsafe { device.CreateShaderResourceView(texture, Some(&srv_desc), Some(&mut srv)) }
            .map_err(|e| {
                GpuD3dError::SharedHandle(format!(
                    "CreateShaderResourceView failed for plane {i} ({e})"
                ))
            })?;
        let srv = srv.ok_or_else(|| {
            GpuD3dError::SharedHandle(format!(
                "CreateShaderResourceView returned success with no view for plane {i}"
            ))
        })?;
        plane_views[i] = Some(srv);
    }
    Ok(plane_views)
}

// ── Tier-1 upload math (pure; all configs) ───────────────────────────────────
//
// Headless-testable slice of the re-upload: pixfmt gate, desc math, and
// stride-independent compaction on synthetic inputs. Only the texture
// creation + `UpdateSubresource` (`upload_cpu_frame` above) needs a live
// device (HW-gated, honestly `#[ignore]`d below).
//
// DXGI values are plain-`u32` literals so this section compiles without the
// `d3d11` feature (the staging arm's drift-guard pattern in
// `interop/src/windows_d3d11va_d3d.rs`); `upload_literals_match_windows`
// pins them against the real constants.

/// `DXGI_FORMAT_NV12` value (8-bit semi-planar 4:2:0).
pub const UPLOAD_DXGI_NV12_U32: u32 = 103;
/// `DXGI_FORMAT_P010` value (10-bit semi-planar 4:2:0).
pub const UPLOAD_DXGI_P010_U32: u32 = 104;

/// NV12/P010-only gate over `CpuFrame` pixel formats, as the DXGI upload
/// format. Anything else is `None` so the caller falls through to Tier 2.
///
/// P016 has no arm here even though the native wrap accepts it: the v1
/// `CpuFrame` carrier holds NV12/P010 only (docs/14 §5), same rule as the
/// staging gate.
pub fn upload_dxgi_format(pix_fmt: i32) -> Option<u32> {
    if pix_fmt == CpuFrame::PIX_FMT_NV12 {
        Some(UPLOAD_DXGI_NV12_U32)
    } else if pix_fmt == CpuFrame::PIX_FMT_P010 {
        Some(UPLOAD_DXGI_P010_U32)
    } else {
        None
    }
}

/// Compact row pitch (`width * bytes_per-pixel`) for the upload buffer.
/// `None` for unsupported formats or arithmetic overflow.
pub fn upload_row_pitch(width: u32, pix_fmt: i32) -> Option<usize> {
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt)?;
    (width as usize).checked_mul(bpp)
}

/// `UpdateSubresource` pitch as `u32` (`SysMemPitch`). `None` when the
/// compact pitch does not fit — fail-closed before the driver is touched
/// (a `u32::MAX`-wide frame has a `usize`-valid but `u32`-invalid pitch on
/// 64-bit; the cast is the gate).
pub fn upload_row_pitch_u32(width: u32, pix_fmt: i32) -> Option<u32> {
    upload_row_pitch(width, pix_fmt)?.try_into().ok()
}

/// Total bytes of the compact upload buffer (luma rows + half-height chroma
/// rows at the compact pitch). `None` for rejected dims (zero/odd — the §5
/// even-dimension rule, checked before touching the driver), unsupported
/// formats, or arithmetic overflow.
pub fn upload_buffer_len(width: u32, height: u32, pix_fmt: i32) -> Option<usize> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    let pitch = upload_row_pitch(width, pix_fmt)?;
    let y_span = pitch.checked_mul(height as usize)?;
    let uv_span = pitch.checked_mul(height as usize / 2)?;
    y_span.checked_add(uv_span)
}

/// Compact a `CpuFrame`'s (possibly padded-stride) planes into one
/// contiguous NV12/P010 image at the compact pitch, returning the bytes plus
/// the pitch for `UpdateSubresource` (`SysMemPitch`).
///
/// Reads go through `CpuFrame::row`, so driver/readback padding never leaks
/// into the upload; every read is bounds-checked and reports `DeviceCreate`
/// instead of panicking.
pub fn compact_upload_buffer(cpu: &CpuFrame) -> Result<(Vec<u8>, usize), GpuD3dError> {
    let over = |msg: String| GpuD3dError::DeviceCreate {
        hresult: crate::E_FAIL,
        msg,
    };
    let pitch = upload_row_pitch(cpu.width, cpu.pix_fmt)
        .ok_or_else(|| over(format!("cpu upload: unsupported pix_fmt {}", cpu.pix_fmt)))?;
    let want = upload_buffer_len(cpu.width, cpu.height, cpu.pix_fmt).ok_or_else(|| {
        over(format!(
            "cpu upload: invalid dims {}x{} or pix_fmt {}",
            cpu.width, cpu.height, cpu.pix_fmt
        ))
    })?;
    let mut out = vec![0u8; want];
    let uv_base = pitch * cpu.height as usize;
    for (plane, rows) in [
        (0usize, cpu.height as usize),
        (1usize, cpu.height as usize / 2),
    ] {
        for y in 0..rows {
            let row = cpu.row(plane, y as u32).ok_or_else(|| {
                over(format!("cpu upload: row {y} of plane {plane} out of range"))
            })?;
            if row.len() != pitch {
                return Err(over(format!(
                    "cpu upload: row {y} of plane {plane} is {} bytes, want pitch {pitch}",
                    row.len()
                )));
            }
            let dst = (if plane == 0 { 0 } else { uv_base }) + y * pitch;
            out[dst..dst + pitch].copy_from_slice(row);
        }
    }
    Ok((out, pitch))
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use engine_decode::ColorMetadata;

    /// Position-dependent bytes (`(i*7+1)%256`), the same readable pattern
    /// the decode `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    /// 8x4 NV12 with padded strides (12 > 8): exercises the stride != width
    /// path the uploader must handle.
    fn nv12_padded() -> CpuFrame {
        CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            [patterned(12 * 4), patterned(12 * 2)],
            [12, 12],
            ColorMetadata::default(),
            4321,
        )
        .expect("valid NV12 fixture")
    }

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(
            upload_dxgi_format(CpuFrame::PIX_FMT_NV12),
            Some(UPLOAD_DXGI_NV12_U32)
        );
        assert_eq!(
            upload_dxgi_format(CpuFrame::PIX_FMT_P010),
            Some(UPLOAD_DXGI_P010_U32)
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // YUV420P / unknown / swapped-order / negative: none fits the 2-plane
        // NV12/P010 carrier, so none may reach `UpdateSubresource`.
        for pix_fmt in [0, 24, 25, -1, 0x7FFF_FFFF] {
            assert_eq!(
                upload_dxgi_format(pix_fmt),
                None,
                "pix_fmt {pix_fmt} must be rejected"
            );
        }
    }

    /// Pin the literals against the real windows-rs constants (needs only the
    /// `windows` dep, so it runs headless on every host — no device).
    #[cfg(feature = "d3d11")]
    #[test]
    fn upload_literals_match_windows() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
        assert_eq!(UPLOAD_DXGI_NV12_U32, DXGI_FORMAT_NV12.0 as u32);
        assert_eq!(UPLOAD_DXGI_P010_U32, DXGI_FORMAT_P010.0 as u32);
    }

    #[test]
    fn desc_math_nv12_p010() {
        assert_eq!(upload_row_pitch(1920, CpuFrame::PIX_FMT_NV12), Some(1920));
        assert_eq!(upload_row_pitch(1920, CpuFrame::PIX_FMT_P010), Some(3840));
        assert_eq!(upload_row_pitch(1920, 0), None);
        // 8x4 NV12: 32 luma + 16 chroma; P010 doubles both.
        assert_eq!(
            upload_buffer_len(8, 4, CpuFrame::PIX_FMT_NV12),
            Some(8 * 4 + 8 * 2)
        );
        assert_eq!(
            upload_buffer_len(8, 4, CpuFrame::PIX_FMT_P010),
            Some(16 * 4 + 16 * 2)
        );
        // 1080p NV12 compact size (no 1088-row padding rides along).
        assert_eq!(
            upload_buffer_len(1920, 1080, CpuFrame::PIX_FMT_NV12),
            Some(1920 * 1080 + 1920 * 540)
        );
    }

    #[test]
    fn desc_math_rejects_bad_inputs() {
        // Zero / odd dims (the §5 even-dimension rule).
        for (w, h) in [(0, 1080), (1920, 0), (0, 0), (1920, 1081), (1921, 1080)] {
            assert_eq!(
                upload_buffer_len(w, h, CpuFrame::PIX_FMT_NV12),
                None,
                "{w}x{h} must be rejected"
            );
        }
        // `u32` pitch gate (the `UpdateSubresource` cast): ordinary widths
        // fit; a `u32::MAX`-wide P010 frame has a `usize`-valid but
        // `u32`-invalid pitch on 64-bit and must fail closed here.
        assert_eq!(upload_row_pitch_u32(1920, CpuFrame::PIX_FMT_NV12), Some(1920));
        assert_eq!(upload_row_pitch_u32(1920, CpuFrame::PIX_FMT_P010), Some(3840));
        assert_eq!(
            upload_row_pitch_u32(u32::MAX, CpuFrame::PIX_FMT_P010),
            None,
            "u32 pitch overflow must be None, never wrap"
        );
        assert_eq!(upload_row_pitch_u32(8, 0), None);
        // Span overflow in the buffer length.
        assert_eq!(
            upload_buffer_len(u32::MAX, u32::MAX - 1, CpuFrame::PIX_FMT_NV12),
            None,
            "span overflow must be None, never wrap"
        );
        // Unsupported pixfmt poisons both.
        assert_eq!(upload_row_pitch(8, 0), None);
        assert_eq!(upload_buffer_len(8, 4, 0), None);
    }

    #[test]
    fn compact_strips_padding_nv12() {
        let cpu = nv12_padded();
        let (bytes, pitch) = compact_upload_buffer(&cpu).expect("compact");
        assert_eq!(pitch, 8);
        assert_eq!(bytes.len(), 8 * 4 + 8 * 2);
        // Content survived the padded-stride copy exactly.
        let src = [patterned(12 * 4), patterned(12 * 2)];
        assert_eq!(&bytes[0..8], &src[0][0..8]);
        assert_eq!(&bytes[24..32], &src[0][36..44]);
        assert_eq!(&bytes[32..40], &src[1][0..8]);
        assert_eq!(&bytes[40..48], &src[1][12..20]);
    }

    #[test]
    fn compact_p010_widths() {
        // 8x4 P010, stride 20 (content 16).
        let cpu = CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_P010,
            [patterned(20 * 4), patterned(20 * 2)],
            [20, 20],
            ColorMetadata::default(),
            0,
        )
        .expect("valid P010 fixture");
        let (bytes, pitch) = compact_upload_buffer(&cpu).expect("compact");
        assert_eq!(pitch, 16);
        assert_eq!(bytes.len(), 16 * 4 + 16 * 2);
        assert_eq!(&bytes[16..32], &patterned(20 * 4)[20..36]);
    }

    /// Full upload (`CreateTexture2D` + `UpdateSubresource` + SRVs):
    /// HW-gated, ignored here. Kept as a named placeholder so the
    /// acceptance case is not lost.
    ///
    /// Box/HW needs: any D3D11.0+ device on the Windows box (WARP proves
    /// nothing about converter acceptance — the bind-flag choice needs the
    /// Intel box), synthetic NV12 `CpuFrame`; assert the returned
    /// `D3dFrame` carries an owned texture, `subresource == 0`, container
    /// dims, and a clean D3D11 debug-layer log.
    #[test]
    #[ignore = "needs D3D11 device (real HW, T1-forced Pixel-2 run)"]
    fn hw_upload_creates_sampleable_texture() {
        // On the HW box: `upload_cpu_frame` on a synthetic NV12 CpuFrame →
        // assert owned texture + SRVs + debug-layer clean.
    }

    /// Full D3D12 upload (`CreateCommittedResource` + two
    /// `WriteToSubresource` + `GetDesc` round-trip): HW-gated, ignored here.
    /// Kept as a named placeholder so the acceptance case is not lost.
    ///
    /// Box/HW needs: any D3D12-capable device on the Windows box
    /// (newer-than-HD2500 hardware or D3D12 WARP — the baseline HD2500 box
    /// has no D3D12 at all, docs/20 §5.4), synthetic NV12 `CpuFrame`;
    /// assert the returned `D3dFrame` has `is_d3d12 == true` and
    /// `resource_d3d12().is_some()`, read back both planes (subresources 0
    /// and 1) and byte-compare against the source, and record a clean
    /// D3D12 debug-layer log. That run is what promotes the box-gated
    /// construction choices in `upload_cpu_frame_d3d12` (node masks,
    /// `UNKNOWN` layout, plane-as-subresource, compact pitch) from
    /// mirroring to measured.
    #[cfg(all(target_os = "windows", feature = "d3d12"))]
    #[test]
    #[ignore = "needs D3D12 device (newer-than-HD2500 HW or D3D12 WARP on the Windows box)"]
    fn hw_upload_d3d12_writes_both_planes() {
        // On the HW box: `D3d12Device::wrap` a live device →
        // `upload_cpu_frame_d3d12` on a synthetic NV12 CpuFrame → assert
        // owned resource + plane readback match + debug-layer clean.
    }
}
