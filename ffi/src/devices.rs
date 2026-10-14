use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};

use engine_core::EngineError;

#[cfg(all(target_os = "windows", feature = "d3d12"))]
use engine_gpu_d3d::D3d12Device;

use crate::context::EngineCtx;
use crate::support::ffi_guard;
use crate::EngineBackend;

// ── Mode-A requirements queries + device wrap (docs/24 §2.2–2.3) ───────────
//
// The engine tells the embedder what it needs *before* device creation, so a
// caller-supplied device arrives correct instead of failing late in
// `engine_create`. D3D11 wraps at `engine_create` already; Vulkan, D3D12, and
// Metal wrap through the entries below. D3D12 and Metal publish no
// requirements yet (no format/flag tables exist in-tree; both device paths
// are stubs), so no query entry exists for them — deferred, never guessed.
// D3D11 needs no wrap entry (it wraps at create).

/// D3D11 device requirements for an embedder-created device.
///
/// All values are static facts, probed nowhere: the same device the engine
/// would create carries `VIDEO_SUPPORT|BGRA_SUPPORT`, the feature-level floor
/// is 11_0, and `CheckFormatSupport` must pass for every listed format.
#[repr(C)]
pub struct EngineD3d11Requirements {
    /// Creation flags (`D3D11_CREATE_DEVICE_VIDEO_SUPPORT |
    /// D3D11_CREATE_DEVICE_BGRA_SUPPORT`).
    pub create_flags: u32,
    /// Feature-level floor as the packed `D3D_FEATURE_LEVEL` integer
    /// (`0xB000` = 11_0).
    pub min_feature_level: u32,
    /// Entries used in `formats`.
    pub format_count: u32,
    /// `DXGI_FORMAT` values the engine gates (NV12, BGRA8). Extra slots stay
    /// 0; read only the first `format_count`.
    pub formats: [u32; 4],
}

/// Vulkan device requirements for an embedder-created device.
///
/// Extension pointers reference static storage. Keep them, never free them.
/// Counts tell how many entries of each array are valid.
#[repr(C)]
pub struct EngineVulkanRequirements {
    /// Vulkan API version the engine requests (spec packing; 1.1).
    pub api_version: u32,
    /// Entries used in `instance_exts`.
    pub instance_ext_count: u32,
    /// Instance extensions the engine always enables (decode/import path).
    pub instance_exts: [*const c_char; 1],
    /// Entries used in `wsi_instance_exts`.
    pub wsi_instance_ext_count: u32,
    /// Instance extensions for the present path only (`VK_KHR_surface` plus
    /// one per Linux display protocol). Unused for pure decode/import.
    pub wsi_instance_exts: [*const c_char; 4],
    /// Entries used in `device_exts`.
    pub device_ext_count: u32,
    /// Device extensions the engine always enables (decode/import path).
    pub device_exts: [*const c_char; 8],
    /// Entries used in `swapchain_device_exts`.
    pub swapchain_device_ext_count: u32,
    /// Device extensions for the present path only. Unused for pure
    /// decode/import.
    pub swapchain_device_exts: [*const c_char; 1],
}

/// Static extension-name storage for [`engine_vulkan_requirements`].
///
/// NUL-terminated literals (plain `&str` tables cannot serve as `const char*`).
/// The `vulkan_requirements_names_match_tables` test pins every entry against
/// the canonical `engine-gpu-vulkan` tables.
pub(crate) static VULKAN_REQ_INSTANCE_EXTS: &[&CStr] = &[c"VK_KHR_get_physical_device_properties2"];
pub(crate) static VULKAN_REQ_WSI_INSTANCE_EXTS: &[&CStr] = &[
    c"VK_KHR_surface",
    c"VK_KHR_xcb_surface",
    c"VK_KHR_xlib_surface",
    c"VK_KHR_wayland_surface",
];
pub(crate) static VULKAN_REQ_DEVICE_EXTS: &[&CStr] = &[
    c"VK_KHR_external_memory",
    c"VK_KHR_external_memory_fd",
    c"VK_EXT_external_memory_dma_buf",
    c"VK_EXT_image_drm_format_modifier",
    c"VK_KHR_bind_memory2",
    c"VK_KHR_get_memory_requirements2",
    c"VK_KHR_image_format_list",
    c"VK_KHR_sampler_ycbcr_conversion",
];
pub(crate) static VULKAN_REQ_SWAPCHAIN_DEVICE_EXTS: &[&CStr] = &[c"VK_KHR_swapchain"];

/// Report the D3D11 device requirements (docs/24 §2.2).
///
/// Runs before device creation on any config, including stub builds: the
/// facts are static, probed nowhere. Returns 0 on success, `-100` on null
/// `out`.
#[no_mangle]
pub unsafe extern "C" fn engine_d3d11_requirements(out: *mut EngineD3d11Requirements) -> c_int {
    ffi_guard(std::ptr::null(), -100, || {
        let Some(out) = (unsafe { out.as_mut() }) else {
            return -100;
        };
        out.create_flags = engine_gpu_d3d::device::D3D11_REQUIRED_CREATE_FLAGS;
        out.min_feature_level = engine_gpu_d3d::device::D3D11_MIN_FEATURE_LEVEL;
        let table = engine_gpu_d3d::device::D3D11_REQUIRED_FORMATS;
        out.format_count = table.len() as u32;
        out.formats = [0; 4];
        for (i, (fmt, _)) in table.iter().enumerate() {
            out.formats[i] = *fmt;
        }
        0
    })
}

/// Report the Vulkan device requirements (docs/24 §2.2).
///
/// Same pre-creation contract as [`engine_d3d11_requirements`]. Extension
/// pointers stay valid forever (static storage). Returns 0 on success,
/// `-100` on null `out`.
#[no_mangle]
pub unsafe extern "C" fn engine_vulkan_requirements(out: *mut EngineVulkanRequirements) -> c_int {
    ffi_guard(std::ptr::null(), -100, || {
        let Some(out) = (unsafe { out.as_mut() }) else {
            return -100;
        };
        out.api_version = engine_gpu_vulkan::device::VULKAN_REQUIRED_API_VERSION;
        out.instance_ext_count = VULKAN_REQ_INSTANCE_EXTS.len() as u32;
        for (i, s) in VULKAN_REQ_INSTANCE_EXTS.iter().enumerate() {
            out.instance_exts[i] = s.as_ptr();
        }
        out.wsi_instance_ext_count = VULKAN_REQ_WSI_INSTANCE_EXTS.len() as u32;
        for (i, s) in VULKAN_REQ_WSI_INSTANCE_EXTS.iter().enumerate() {
            out.wsi_instance_exts[i] = s.as_ptr();
        }
        out.device_ext_count = VULKAN_REQ_DEVICE_EXTS.len() as u32;
        for (i, s) in VULKAN_REQ_DEVICE_EXTS.iter().enumerate() {
            out.device_exts[i] = s.as_ptr();
        }
        out.swapchain_device_ext_count = VULKAN_REQ_SWAPCHAIN_DEVICE_EXTS.len() as u32;
        for (i, s) in VULKAN_REQ_SWAPCHAIN_DEVICE_EXTS.iter().enumerate() {
            out.swapchain_device_exts[i] = s.as_ptr();
        }
        0
    })
}

/// Adopt a caller-created `VkDevice` into this context (docs/24 §2.3).
///
/// Reject-early shape: null ctx or null device reports `-100`; a context
/// created for another backend reports `-1` with a diagnostic. Wrap itself
/// is Phase 2 work (`VulkanDevice::create` ignores a caller device today),
/// so a well-formed call still reports `-1` with a `NotBuilt`-style
/// diagnostic through `engine_last_error`. Never a silent success.
///
/// # Safety
///
/// `vk_device`, when non-null, must be a live `VkDevice` (forwarded to the
/// wrap contract when wrap lands).
#[no_mangle]
pub unsafe extern "C" fn engine_vulkan_wrap_device(
    ctx: *mut EngineCtx,
    vk_device: *mut c_void,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if vk_device.is_null() {
            ctx.set_error(&EngineError::InvalidState(
                "engine_vulkan_wrap_device: vk_device was null".into(),
            ));
            return -100;
        }
        if ctx.backend != EngineBackend::Vulkan {
            ctx.set_error(&EngineError::InvalidState(
                "engine_vulkan_wrap_device: context backend is not Vulkan".into(),
            ));
            return -1;
        }
        let _ = vk_device;
        ctx.set_error(&EngineError::GpuError {
            backend: "vulkan".into(),
            msg: "Vulkan device wrap is not built yet. The engine ignores a caller VkDevice."
                .into(),
        });
        -1
    })
}

/// Adopt a caller-created `ID3D12Device` into this context (docs/24 §2.3).
///
/// Reject-early shape, matching [`engine_vulkan_wrap_device`]: null ctx or
/// null device reports `-100`; a context created for another backend reports
/// `-1` with a diagnostic.
///
/// D3D12 v1 is wrap-only (2026-10-12 decision): the pointer is adopted via
/// [`D3d12Device::wrap`](engine_gpu_d3d::D3d12Device::wrap) — exactly one
/// `AddRef`, released on context destroy — and there is no create path
/// (`D3D12CreateDevice`, adapter selection, and feature-level negotiation
/// are follow-ups, not this wave). Staging readback stays on the D3D11
/// path; no readback heap, no native decode interop (docs/14 §4b). A
/// well-formed call stores the device and reports 0; without the Windows +
/// `d3d12` stack it reports `-1` with a diagnostic. Never a silent success.
///
/// # Safety
///
/// `d3d12_device`, when non-null, must be a live `ID3D12Device *`.
#[no_mangle]
pub unsafe extern "C" fn engine_d3d12_wrap_device(
    ctx: *mut EngineCtx,
    d3d12_device: *mut c_void,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if d3d12_device.is_null() {
            ctx.set_error(&EngineError::InvalidState(
                "engine_d3d12_wrap_device: d3d12_device was null".into(),
            ));
            return -100;
        }
        if ctx.backend != EngineBackend::D3D12 {
            ctx.set_error(&EngineError::InvalidState(
                "engine_d3d12_wrap_device: context backend is not D3D12".into(),
            ));
            return -1;
        }
        #[cfg(all(target_os = "windows", feature = "d3d12"))]
        {
            // SAFETY: forwarded to the caller's own contract above
            // (`D3d12Device::wrap` borrows, then `AddRef`s exactly once —
            // never bare `from_raw`, docs/20 §1.3).
            match unsafe { D3d12Device::wrap(d3d12_device) } {
                Ok(dev) => {
                    *ctx.d3d12_device.lock() = Some(dev);
                    0
                }
                Err(e) => {
                    ctx.set_error(&e.into());
                    -1
                }
            }
        }
        #[cfg(not(all(target_os = "windows", feature = "d3d12")))]
        {
            ctx.set_error(&EngineError::GpuError {
                backend: "d3d".into(),
                msg: "D3D12 device wrap requires Windows + the 'd3d12' feature".into(),
            });
            -1
        }
    })
}

/// Adopt a caller-created `MTLDevice` into this context (docs/24 §2.3).
///
/// Same reject-early shape as [`engine_vulkan_wrap_device`]. The Metal
/// backend is a Phase 3 stub (`MetalDevice::create` reports `NotBuilt`), so
/// a well-formed call reports `-1` with a diagnostic. Never a silent
/// success.
///
/// # Safety
///
/// `mtl_device`, when non-null, must be a live `id<MTLDevice>`.
#[no_mangle]
pub unsafe extern "C" fn engine_metal_wrap_device(
    ctx: *mut EngineCtx,
    mtl_device: *mut c_void,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if mtl_device.is_null() {
            ctx.set_error(&EngineError::InvalidState(
                "engine_metal_wrap_device: mtl_device was null".into(),
            ));
            return -100;
        }
        if ctx.backend != EngineBackend::Metal {
            ctx.set_error(&EngineError::InvalidState(
                "engine_metal_wrap_device: context backend is not Metal".into(),
            ));
            return -1;
        }
        let _ = mtl_device;
        ctx.set_error(&EngineError::GpuError {
            backend: "metal".into(),
            msg: "Metal device wrap is not built yet. The Metal backend is a Phase 3 stub.".into(),
        });
        -1
    })
}
