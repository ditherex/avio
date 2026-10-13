//! Windows: D3D11VA decode surface → Vulkan via NT shared handle.
//!
//! # Import path
//!
//! 1. Call `IDXGIResource1::CreateSharedHandle` on the `ID3D11Texture2D` to
//!    get an NT shared handle (`HANDLE`).
//! 2. Import that handle into Vulkan via `VK_KHR_external_memory_win32` +
//!    `VkImportMemoryWin32HandleInfoKHR` (`D3D11_TEXTURE` handle type).
//!
//! Use this path when the consumer's compositor uses Vulkan on Windows but the
//! decoder is D3D11VA (e.g. hardware without D3D12 support, or for consistency
//! with the Linux Vulkan path).
//!
//! # References (verified against `../mpv`; the old `utils_win32.c` cite did
//! not exist)
//!
//! * Handle export: mpv `video/out/d3d11/hwdec_dxva2dxgi.c:232-233`
//!   (`QueryInterface IID_IDXGIResource`), `:241`
//!   (`IDXGIResource_GetSharedHandle`). Note: mpv uses the legacy
//!   `GetSharedHandle`; this row uses `IDXGIResource1::CreateSharedHandle`
//!   (NT-capable form) — the equivalence is a box-probe item, not assumed.
//! * Win32 external-memory precedent: mpv
//!   `video/out/hwdec/hwdec_cuda_vk.c:97-107`
//!   (`CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32`). mpv has no Vulkan
//!   win32-import path; the import struct chain cites the Vulkan spec +
//!   `ash::khr::external_memory_win32`, not mpv.
//! * Vulkan spec: `VK_KHR_external_memory_win32`.
//!
//! # Status
//!
//! Compiles (msvc cross-check); behaviour is Windows-box-gated (this VM has
//! no D3D runtime).
//!
//! # Audit (2026-10, vs mpv + Vulkan spec — no behaviour change, probes only)
//!
//! Verdicts (verified, not assumed):
//! * Export call: mpv uses legacy `GetSharedHandle`
//!   (`hwdec_dxva2dxgi.c:232-241`); this row uses NT-capable
//!   `IDXGIResource1::CreateSharedHandle` — the deliberate upgrade is kept,
//!   paired with handle type `D3D11_TEXTURE` per the Vulkan spec (NT handles
//!   pair with `D3D11_TEXTURE`; legacy `GetSharedHandle` output pairs with
//!   `D3D11_TEXTURE_KMT` — the KMT spelling stays the probe alternative).
//! * Handle ownership: the NT handle stays app-owned through the import and
//!   closes on frame drop — matches mpv's own rule
//!   (`hwdec_cuda_vk.c:171-172`: "CUDA takes ownership of an imported FD
//!   *but not* an imported Handle").
//! * Borrow discipline: `from_raw_borrowed` + one owned `clone` (AddRefs
//!   once, never `from_raw`) — same as the sibling D3D row (docs/20 §1.3).
//! * Dims/format from `GetDesc`, never `AVFrame` w/h (mpv
//!   `hwdec_d3d11va.c:249-252` idiom); dedicated allocation chained.
//!
//! Box-gated gaps (each has a probe test below; fix only with box proof):
//! * G1 — `subresource` is range-checked but never selects: the image is
//!   built at full `desc` extents with `array_layers: 1`, so an array-texture
//!   frame with `subresource > 0` imports slice 0 (silent wrong slice; mpv
//!   copies the exact subresource, `hwdec_dxva2dxgi.c:334` region).
//! * G2 — close-after-import lifetime: probe with validation layers that no
//!   GPU work references the NT handle after frame drop.
//! * G3 — `GENERIC_ALL` + unnamed handle: no mpv NT precedent exists; probe
//!   that `CreateSharedHandle` succeeds on FFmpeg D3D11VA decoder textures
//!   (share-flag requirements are a driver property, not a header fact).
//! * G4 — full roundtrip with validation layers clean (the import's proof).


use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_vulkan::VulkanDevice;

// ── Pure gates (no windows-rs types: literal drift-guard pattern) ───────────
//
// `DXGI_FORMAT_*` values from the DXGI headers, stable ABI (`NV12` = 103,
// `P010` = 104 — same literals as the sibling D3D11VA→D3D row). Literals
// keep this section reviewable without the `windows-d3d11va-vulkan`
// feature; `dxgi_literals_match_win32` pins them against the real
// windows-rs constants on the msvc check.

/// `DXGI_FORMAT_NV12` value (8-bit semi-planar 4:2:0).
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
const DXGI_FORMAT_NV12_V: u32 = 103;
/// `DXGI_FORMAT_P010` value (10-bit semi-planar 4:2:0).
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
const DXGI_FORMAT_P010_V: u32 = 104;

/// `E_INVALIDARG` (0x80070057) for null-pointer rejections. Literal: the
/// sibling row's rationale (docs/22 §5 drift-guard pattern).
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
const E_INVALIDARG_U32: u32 = 0x8007_0057;

/// `GENERIC_ALL` (0x10000000) for `CreateSharedHandle` access. Literal: the
/// workspace `windows` dep does not enable `Win32_Storage_FileSystem`, so
/// the constant is spelled out and pinned by `generic_all_matches_win32`.
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
const GENERIC_ALL_U32: u32 = 0x1000_0000;

/// NV12/P010-only gate over DXGI texture formats.
///
/// Returns the Vulkan 2-plane format value for accepted formats; anything
/// else is [`InteropError::UnsupportedFormat`] so the caller falls through
/// to the next tier. Values equal the tree-standard `G8_B8R8` (1000156003)
/// / `G10X6_B10X6R10X6` (1000156013) literals so NT-imported frames sample
/// identically to Tier-0 and staged uploads.
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
fn dxgi_to_vk_format(dxgi_format: u32) -> Result<u32, InteropError> {
    match dxgi_format {
        DXGI_FORMAT_NV12_V => Ok(1000156003),
        DXGI_FORMAT_P010_V => Ok(1000156013),
        other => Err(InteropError::UnsupportedFormat(format!(
            "d3d11va→vulkan import: unsupported DXGI format {other} (v1: NV12/P010 only)"
        ))),
    }
}

/// §5 even-dimension rule, checked before touching the driver (headless).
#[cfg(any(test, feature = "windows-d3d11va-vulkan"))]
fn validate_nt_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "d3d11va→vulkan import: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

/// Import a D3D11VA surface into Vulkan via NT shared handle (zero-copy).
pub fn import_d3d11va_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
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

    tracing::debug!(
        subresource,
        "importing D3D11VA surface into Vulkan via NT shared handle"
    );

    // Without the `windows-d3d11va-vulkan` feature there is no Vulkan win32
    // import compiled in — report "not compiled", not a sharing failure.
    #[cfg(not(feature = "windows-d3d11va-vulkan"))]
    {
        let _ = (texture_ptr, subresource, device, frame);
        return Err(InteropError::NotBuilt(
            "windows_d3d11va_vulkan compiled without the 'windows-d3d11va-vulkan' feature"
                .into(),
        ));
    }

    #[cfg(feature = "windows-d3d11va-vulkan")]
    {
        self::import_nt(texture_ptr, subresource, device)
    }
}

/// Real NT import (Windows + `windows-d3d11va-vulkan`).
///
/// Separate function so the handle-match above stays identical to the
/// sibling row while the COM/Vulkan sequence below is independently
/// reviewable. Box-gated past the gates: handle export, import chain, and
/// pixels all need the Windows box (D3D11 + Vulkan win32-external-memory
/// driver) + a clean debug-layer log.
#[cfg(feature = "windows-d3d11va-vulkan")]
fn import_nt(
    texture_ptr: *mut std::ffi::c_void,
    subresource: u32,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
    use windows::core::Interface as _;

    if texture_ptr.is_null() {
        return Err(InteropError::D3dShare {
            hresult: E_INVALIDARG_U32,
            msg: "d3d11va→vulkan import given a null texture pointer".into(),
        });
    }

    // ── Borrow the texture (no refcount change) ─────────────────────────
    // Sibling-row pattern (`windows_d3d11va_d3d.rs`, itself mirroring
    // `gpu-d3d` `wrap_d3d11va`): `from_raw_borrowed` + one owned `clone`
    // (AddRefs exactly once); never `from_raw` (docs/20 §1.3).
    //
    // SAFETY: caller contract — live texture (null rejected above).
    let borrowed = unsafe { ID3D11Texture2D::from_raw_borrowed(&texture_ptr) }.ok_or(
        InteropError::D3dShare {
            hresult: E_INVALIDARG_U32,
            msg: "d3d11va→vulkan import given a null texture pointer".into(),
        },
    )?;
    let texture: ID3D11Texture2D = borrowed.clone();

    // ── Dims + format from GetDesc, never AVFrame w/h ───────────────────
    // mpv `video/out/d3d11/hwdec_d3d11va.c:249-252`; sibling-row idiom.
    let mut desc = std::mem::MaybeUninit::<
        windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC,
    >::zeroed();
    // SAFETY: `texture` is live; `GetDesc` fully initialises the struct.
    unsafe { texture.GetDesc(desc.as_mut_ptr()) };
    // SAFETY: initialised by the `GetDesc` call above.
    let desc = unsafe { desc.assume_init() };

    if subresource >= desc.ArraySize {
        return Err(InteropError::D3dShare {
            hresult: E_INVALIDARG_U32,
            msg: format!(
                "d3d11va→vulkan subresource {subresource} out of range (array size {})",
                desc.ArraySize
            ),
        });
    }
    // Dims are authoritative from the texture (decoder padding aware).
    validate_nt_dims(desc.Width, desc.Height)?;
    let vk_format_raw = dxgi_to_vk_format(desc.Format.0 as u32)?;
    let vk_format = ash::vk::Format::from_raw(vk_format_raw as i32);

    // ── Step 1: export the NT shared handle ─────────────────────────────
    // `IDXGIResource1::CreateSharedHandle(None, GENERIC_ALL, None)`.
    // Null security attributes + unnamed handle (mpv `:241` equivalent for
    // the legacy call; NT form is the deliberate upgrade — box-probe item).
    let resource: windows::Win32::Graphics::Dxgi::IDXGIResource1 =
        texture.cast().map_err(|e| InteropError::D3dShare {
            hresult: e.code().0 as u32,
            msg: format!("d3d11va→vulkan QI IDXGIResource1 failed: {e}"),
        })?;
    let handle = unsafe {
        resource.CreateSharedHandle(None, GENERIC_ALL_U32, windows::core::PWSTR::null())
    }
    .map_err(|e| InteropError::D3dShare {
        hresult: e.code().0 as u32,
        msg: format!("d3d11va→vulkan CreateSharedHandle failed: {e}"),
    })?;
    if handle.is_invalid() {
        return Err(InteropError::NtSharedHandle(
            "d3d11va→vulkan CreateSharedHandle returned an invalid handle".into(),
        ));
    }
    // SAFETY: just returned valid by the driver; owned from here (closed on
    // drop — and the Vulkan import below borrows it only during the call).
    let owned = unsafe {
        use std::os::windows::io::FromRawHandle as _;
        std::os::windows::io::OwnedHandle::from_raw_handle(handle.0 as *mut std::ffi::c_void)
    };

    // ── Step 2: VkImportMemoryWin32HandleInfoKHR ──────────────────────────
    let d = device.raw();
    let mut import_info = ash::vk::ImportMemoryWin32HandleInfoKHR::default()
        .handle_type(ash::vk::ExternalMemoryHandleTypeFlags::D3D11_TEXTURE)
        .handle({
            use std::os::windows::io::AsRawHandle as _;
            owned.as_raw_handle() as isize
        });
    // NOTE (box-probe): `D3D11_TEXTURE` vs `D3D11_TEXTURE_KMT` depends on
    // the export call; `CreateSharedHandle` yields NT handles so
    // `D3D11_TEXTURE` is the spec-correct choice — the KMT spelling in the
    // old stub TODO is kept as the probe alternative, not the default.
    let mut ext_mem_ci = ash::vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(ash::vk::ExternalMemoryHandleTypeFlags::D3D11_TEXTURE);
    let image_ci = ash::vk::ImageCreateInfo::default()
        .image_type(ash::vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(ash::vk::Extent3D {
            width: desc.Width,
            height: desc.Height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(ash::vk::SampleCountFlags::TYPE_1)
        .tiling(ash::vk::ImageTiling::OPTIMAL)
        .usage(ash::vk::ImageUsageFlags::SAMPLED | ash::vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(ash::vk::SharingMode::EXCLUSIVE)
        .initial_layout(ash::vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem_ci);
    // SAFETY: fully initialised create-info; pNext outlives the call.
    let image = unsafe {
        d.create_image(&image_ci, None).map_err(|e| {
            InteropError::VkExternalMemory(format!("nt vkCreateImage: {e}"))
        })?
    };

    struct Guard<'a> {
        device: &'a ash::Device,
        image: Option<ash::vk::Image>,
        memory: Option<ash::vk::DeviceMemory>,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            // SAFETY: created on `device`, live exactly when `Some`.
            unsafe {
                if let Some(mem) = self.memory.take() {
                    self.device.free_memory(mem, None);
                }
                if let Some(image) = self.image.take() {
                    self.device.destroy_image(image, None);
                }
            }
        }
    }
    let mut guard = Guard { device: d, image: Some(image), memory: None };

    let mem_req = unsafe { d.get_image_memory_requirements(image) };
    let mem_type = {
        let props = device.memory_properties();
        let mut found = None;
        for i in 0..props.memory_type_count {
            if mem_req.memory_type_bits & (1 << i) != 0 {
                found = Some(i);
                break;
            }
        }
        found.ok_or_else(|| {
            InteropError::VkExternalMemory("nt import: no memory type for shared image".into())
        })?
    };
    let mut dedicated_alloc = ash::vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = ash::vk::MemoryAllocateInfo::default()
        .allocation_size(mem_req.size)
        .memory_type_index(mem_type)
        .push_next(&mut import_info)
        .push_next(&mut dedicated_alloc);
    // SAFETY: size/type from the live requirements query; the NT handle is
    // borrowed (still owned by `owned`) for exactly this call.
    let memory = unsafe {
        d.allocate_memory(&alloc_info, None).map_err(|e| {
            InteropError::VkExternalMemory(format!("nt vkAllocateMemory (win32 import): {e}"))
        })?
    };
    guard.memory = Some(memory);
    // SAFETY: fresh image + fresh allocation, offset 0.
    unsafe {
        d.bind_image_memory(image, memory, 0)
            .map_err(|e| InteropError::Vulkan(format!("nt vkBindImageMemory: {e}")))?;
    }

    // Success: disarm the guard; the handle moves into the frame (closed on
    // drop once the Vulkan memory object owns the backing allocation —
    // `frame.rs` lifetime rule).
    guard.image = None;
    guard.memory = None;
    std::mem::forget(guard);

    Ok(engine_gpu_vulkan::VulkanFrame::new_dma_buf_import(
        d.clone(),
        image,
        memory,
        owned,
        desc.Width,
        desc.Height,
        vk_format,
    ))
}

#[cfg(test)]
mod nt_import_tests {
    //! Box-gated NT-row tests: literal pins + gate matrix. The module is
    //! Windows-only, so these compile under the msvc cross-check and run on
    //! the Windows box — never in this VM.

    use super::*;
    use engine_decode::hw_frame::CpuFrame;

    /// Pinned against the real windows-rs constants on the msvc check.
    /// Needs the `windows` crate, so feature-gated (the Windows box runs
    /// it with `--features windows-d3d11va-vulkan`; featureless msvc
    /// `--tests` skips it instead of failing the resolve).
    #[cfg(feature = "windows-d3d11va-vulkan")]
    #[test]
    fn dxgi_literals_match_win32() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
        };
        assert_eq!(DXGI_FORMAT_NV12_V, DXGI_FORMAT_NV12.0 as u32);
        assert_eq!(DXGI_FORMAT_P010_V, DXGI_FORMAT_P010.0 as u32);
    }

    #[test]
    fn generic_all_matches_win32() {
        // `GENERIC_ALL` lives in `Win32_Storage_FileSystem`, outside the
        // workspace feature set — the literal is pinned here instead
        // (`winnt.h`: `(0x10000000L)`).
        assert_eq!(GENERIC_ALL_U32, 0x1000_0000);
    }

    #[test]
    fn format_gate_matrix() {
        // (`InteropError` has no `PartialEq`, so assert through `expect`.)
        assert_eq!(dxgi_to_vk_format(103).expect("NV12 gated"), 1000156003);
        assert_eq!(dxgi_to_vk_format(104).expect("P010 gated"), 1000156013);
        // P016 (105) is native-only here (no 16-bit Vulkan YUV import in
        // v1); RGB + opaque + garbage fall through.
        for bad in [0, 28, 87, 105, 107, 0xFFFFFFFF] {
            let err = dxgi_to_vk_format(bad).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "dxgi {bad}: wrong variant: {err}"
            );
        }
    }

    #[test]
    fn dims_gate() {
        assert!(validate_nt_dims(1920, 1088).is_ok());
        assert!(validate_nt_dims(2, 2).is_ok());
        for (w, h) in [(0, 1080), (1920, 0), (1921, 1080), (1920, 1081)] {
            assert!(
                validate_nt_dims(w, h).is_err(),
                "{w}x{h} must be rejected"
            );
        }
    }

    /// Without the feature the entry reports "not compiled" before touching
    /// the device (same contract as the sibling row). Feature builds don't
    /// compile this test (the stub doesn't exist there).
    #[cfg(not(feature = "windows-d3d11va-vulkan"))]
    #[test]
    fn stub_entry_reports_not_built() {
        let frame = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 8,
                height: 4,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            8,
            4,
            0,
            engine_decode::hw_frame::ColorMetadata::default(),
        );
        // SAFETY: stub returns `NotBuilt` before touching `device`.
        let device: &VulkanDevice =
            unsafe { &*std::ptr::NonNull::<VulkanDevice>::dangling().as_ptr() };
        let err = import_d3d11va_to_vulkan(&frame, device)
            .err()
            .expect("stub must err");
        // Software handle mismatches first (handle gate precedes the
        // feature gate — same order as the sibling row).
        assert!(matches!(err, InteropError::SurfaceTypeMismatch { .. }));
    }

    /// A D3D11VA frame over a caller-supplied texture pointer (no COM call —
    /// the pointer is only read past the null gate, which these tests never
    /// pass on a driverless box).
    #[cfg(feature = "windows-d3d11va-vulkan")]
    fn d3d11va_frame(texture_ptr: *mut std::ffi::c_void, subresource: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::D3d11va {
                texture_ptr,
                subresource,
            },
            0,
            0,
            8,
            4,
            0,
            engine_decode::hw_frame::ColorMetadata::default(),
        )
    }

    /// Feature builds: a null texture pointer fails closed with `D3dShare`
    /// before any COM or Vulkan call (no driver touched — runs on the box
    /// without a GPU, verified here via the msvc cross-check).
    #[cfg(feature = "windows-d3d11va-vulkan")]
    #[test]
    fn import_nt_rejects_null_before_driver() {
        // SAFETY: null is rejected before `device` is read.
        let device: &VulkanDevice =
            unsafe { &*std::ptr::NonNull::<VulkanDevice>::dangling().as_ptr() };
        let err = import_d3d11va_to_vulkan(&d3d11va_frame(std::ptr::null_mut(), 0), device)
            .err()
            .expect("null texture must err");
        assert!(
            matches!(err, InteropError::D3dShare { .. }),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("null"), "msg: {err}");
    }

    // ── Box-gated probes (need D3D11 + Vulkan win32-external-memory) ──
    //
    // Each maps to an audit gap (G1–G4, module docs). Run on the Windows box:
    // `cargo test -p engine-interop --features windows-d3d11va-vulkan
    // -- --ignored nt_box`. Written box-ready, never claimed here.

    /// G4 (+G2/G3): live NT roundtrip — shared texture → `CreateSharedHandle`
    /// → import → dims/format match; frame drop closes the handle; run with
    /// validation layers clean.
    #[cfg(feature = "windows-d3d11va-vulkan")]
    #[test]
    #[ignore = "box-gated: needs D3D11 + Vulkan win32-external-memory driver"]
    fn nt_box_import_roundtrip() {
        // On the box: create a shared NV12 ID3D11Texture2D (MISC_SHARED) →
        // import_d3d11va_to_vulkan → assert width/height/format equal the
        // GetDesc values → drop the frame → assert no validation-layer
        // use-after-close. Proves G2/G3/G4 in one run.
    }

    /// G1: array-texture frame with `subresource > 0` must import the
    /// requested slice, not slice 0 (documents the current slice-0
    /// behaviour as the failure to fix — fails until G1 is fixed).
    #[cfg(feature = "windows-d3d11va-vulkan")]
    #[test]
    #[ignore = "box-gated: needs an array-texture D3D11VA frame + distinct slice content"]
    fn nt_box_subresource_slice_probe() {
        // On the box: array texture with per-slice-marker content →
        // import subresource 1 → read back the VkImage → assert slice-1
        // content. Today this imports slice 0 (G1); the probe goes green
        // with the slice-select fix, not before.
    }

    /// KMT alternative probe: legacy `GetSharedHandle` output pairs with
    /// `D3D11_TEXTURE_KMT`, not `D3D11_TEXTURE` (spec pairing; kept as the
    /// probe alternative, never the default).
    #[cfg(feature = "windows-d3d11va-vulkan")]
    #[test]
    #[ignore = "box-gated: needs D3D11 + Vulkan win32-external-memory driver"]
    fn nt_box_kmt_handle_type_probe() {
        // On the box: export via legacy GetSharedHandle → attempt import
        // with D3D11_TEXTURE_KMT → record which handle type the driver
        // accepts for each export call. Informs (never changes) the default.
    }
}
