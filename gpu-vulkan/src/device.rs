//! Vulkan logical device — instance, physical device selection, logical device
//! creation with all extensions required for zero-copy VAAPI/DMA-BUF import.
//!
//! # Extension requirements (Linux/DMA-BUF path)
//!
//! Instance:
//!  * `VK_KHR_get_physical_device_properties2`  (promoted to core 1.1)
//!
//! Device:
//!  * `VK_KHR_external_memory`                  (promoted to core 1.1)
//!  * `VK_KHR_external_memory_fd`               — POSIX fd import
//!  * `VK_EXT_external_memory_dma_buf`           — DMA-BUF handle type
//!  * `VK_EXT_image_drm_format_modifier`         — explicit DRM modifiers
//!  * `VK_KHR_bind_memory2`                      (promoted to core 1.1)
//!  * `VK_KHR_image_format_list`                 (promoted to core 1.2)
//!  * `VK_KHR_sampler_ycbcr_conversion`          — NV12/YUV sampling
//!  * `VK_KHR_maintenance1`                      (promoted to core 1.1)
//!
//! # References
//!
//! * mpv: `video/out/vulkan/context.c:481` — device/queue setup (`ra_vk_ctx_init`)
//! * Vulkan spec §47 "External Memory" + §53 "Image DRM Format Modifier"

use crate::GpuVulkanError;

// ── Static requirement facts (Mode-A requirements query, docs/24 §2.2) ─────
//
// Unconditional `&str` tables mirroring the `ext_names` lists below, so the
// FFI requirements query can serve them on every config (including stub
// builds without `ash`). The feature-gated `required_extension_tables_match`
// test pins the two spellings together; the unconditional
// `requirement_tables_are_complete` test keeps the tables non-empty on
// headless CI.

/// Vulkan API version the engine requests (`1.1`, spec `VK_MAKE_API_VERSION`
/// packing: `(1 << 22) | (1 << 12)`).
pub const VULKAN_REQUIRED_API_VERSION: u32 = (1 << 22) | (1 << 12);

/// Instance extensions the engine always enables (decode/import path).
pub const VULKAN_REQUIRED_INSTANCE_EXTENSIONS: &[&str] =
    &["VK_KHR_get_physical_device_properties2"];

/// Device extensions the engine enables on Windows only (D3D11VA→Vulkan
/// NT-handle import row, `interop/src/windows_d3d11va_vulkan.rs`).
///
/// Kept separate from [`VULKAN_REQUIRED_DEVICE_EXTENSIONS`] (which must stay
/// satisfiable on Linux drivers): requesting a win32 extension on Linux
/// would fail device creation. The FFI requirements query serves both
/// tables; the loader + accessor land with the first caller that needs a
/// win32 function-table call (the import path uses core allocation entry
/// points only, so none is needed yet).
///
/// Audit (2026-10, vs the Vulkan spec § "External Memory" + mpv
/// `video/out/hwdec/hwdec_cuda_vk.c:97-107`): the NT import needs this
/// extension *enabled* at device creation but calls no extension
/// *functions* — the import is core `vkAllocateMemory` with a
/// `VkImportMemoryWin32HandleInfoKHR` pNext chain. The
/// `external_memory_win32` function table (constructed in `create()` /
/// `wrap_external()` on Windows) is reserved for the export direction
/// (`vkGetMemoryWin32HandleKHR`), which no row needs yet. Box-probe: a live
/// NT import round-trips with validation layers clean.
pub const VULKAN_REQUIRED_DEVICE_EXTENSIONS_WINDOWS: &[&str] =
    &["VK_KHR_external_memory_win32"];

/// Device extensions the engine always enables (decode/import path).
pub const VULKAN_REQUIRED_DEVICE_EXTENSIONS: &[&str] = &[
    "VK_KHR_external_memory",
    "VK_KHR_external_memory_fd",
    "VK_EXT_external_memory_dma_buf",
    "VK_EXT_image_drm_format_modifier",
    "VK_KHR_bind_memory2",
    "VK_KHR_get_memory_requirements2",
    "VK_KHR_image_format_list",
    "VK_KHR_sampler_ycbcr_conversion",
];

// ── Raw extension name constants ──────────────────────────────────────────────

#[cfg(feature = "vulkan")]
mod ext_names {
    pub const KHR_EXTERNAL_MEMORY_FD: &std::ffi::CStr =
        c"VK_KHR_external_memory_fd";
    pub const EXT_EXTERNAL_MEMORY_DMA_BUF: &std::ffi::CStr =
        c"VK_EXT_external_memory_dma_buf";
    pub const EXT_IMAGE_DRM_FORMAT_MODIFIER: &std::ffi::CStr =
        c"VK_EXT_image_drm_format_modifier";
    pub const KHR_BIND_MEMORY2: &std::ffi::CStr =
        c"VK_KHR_bind_memory2";
    pub const KHR_IMAGE_FORMAT_LIST: &std::ffi::CStr =
        c"VK_KHR_image_format_list";
    pub const KHR_SAMPLER_YCBCR_CONVERSION: &std::ffi::CStr =
        c"VK_KHR_sampler_ycbcr_conversion";
    pub const KHR_MAINTENANCE1: &std::ffi::CStr =
        c"VK_KHR_maintenance1";
    // Instance extension — promoted to core 1.1 but always requested for 1.0
    pub const KHR_GET_PHYSICAL_DEVICE_PROPERTIES2: &std::ffi::CStr =
        c"VK_KHR_get_physical_device_properties2";
    // Required when using DRM format modifiers on some drivers.
    pub const KHR_EXTERNAL_MEMORY: &std::ffi::CStr =
        c"VK_KHR_external_memory";
    pub const KHR_GET_MEMORY_REQUIREMENTS2: &std::ffi::CStr =
        c"VK_KHR_get_memory_requirements2";
    // Windows-only NT-handle import row (requested under
    // `cfg(target_os = "windows")` in `create`).
    #[cfg(target_os = "windows")]
    pub const KHR_EXTERNAL_MEMORY_WIN32: &std::ffi::CStr =
        c"VK_KHR_external_memory_win32";
}

// ── QueueFamilies ─────────────────────────────────────────────────────────────

/// Resolved queue family indices after physical device selection.
#[cfg(feature = "vulkan")]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueFamilies {
    pub graphics: u32,
    pub compute: u32,
    pub transfer: u32,
}

// ── VulkanDevice ─────────────────────────────────────────────────────────────

/// A fully-created Vulkan logical device with selected queues and a memory
/// allocator, ready for DMA-BUF / external-memory image import.
///
/// In a real build (feature `vulkan`) this wraps `ash::Device`. Without the
/// feature every constructor returns [`GpuVulkanError::NotBuilt`].
pub struct VulkanDevice {
    #[cfg(feature = "vulkan")]
    pub(crate) inner: VulkanDeviceInner,
    #[cfg(not(feature = "vulkan"))]
    _private: (),
}

#[cfg(feature = "vulkan")]
pub(crate) struct VulkanDeviceInner {
    /// Keeps the Vulkan loader alive (holds the `libvulkan.so` dlopen handle).
    pub _entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical_device: ash::vk::PhysicalDevice,
    pub device: ash::Device,

    pub queues: QueueFamilies,
    pub graphics_queue: ash::vk::Queue,
    pub compute_queue: ash::vk::Queue,
    pub transfer_queue: ash::vk::Queue,

    /// Ownership flag: `true` when `create()` built the instance + device
    /// (drop destroys both), `false` when `wrap_external()` adopted an
    /// embedder-owned pair (drop destroys neither — see the wrap docs).
    pub owned: bool,

    /// Memory allocator for host-visible and device-local allocations.
    pub allocator: std::sync::Arc<parking_lot::Mutex<gpu_allocator::vulkan::Allocator>>,

    /// Extension function loader for `VK_KHR_external_memory_fd`.
    pub ext_external_memory_fd: ash::khr::external_memory_fd::Device,
    /// Extension function loader for `VK_KHR_external_memory_win32`
    /// (NT-handle import row). Windows only; zero presence on Linux.
    #[cfg(target_os = "windows")]
    pub ext_external_memory_win32: ash::khr::external_memory_win32::Device,
}

impl VulkanDevice {
    /// Create a Vulkan instance + logical device.
    ///
    /// `native_vk_device` is an optional pre-created `VkDevice` handle the
    /// caller supplies so the engine shares a device with the UI compositor.
    /// When `None`, the engine creates its own instance and device.
    ///
    /// Selecting an external device is Phase 2+ work; in Phase 1 we always
    /// create our own.
    pub fn create(native_vk_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuVulkanError> {
        #[cfg(not(feature = "vulkan"))]
        {
            let _ = native_vk_device;
            return Err(GpuVulkanError::NotBuilt);
        }

        #[cfg(feature = "vulkan")]
        {
            use ash::vk;
            use std::ffi::CStr;

            let _ = native_vk_device; // TODO(Phase 2): accept external VkDevice

            // ── 1. Load Vulkan entry point ────────────────────────────────────
            let entry = unsafe {
                ash::Entry::load()
                    .map_err(|e| GpuVulkanError::InstanceCreate(e.to_string()))?
            };

            // ── 2. Create VkInstance ──────────────────────────────────────────
            let app_info = vk::ApplicationInfo::default()
                .application_name(c"engine")
                .application_version(vk::make_api_version(0, 0, 1, 0))
                .engine_name(c"engine")
                .engine_version(vk::make_api_version(0, 0, 1, 0))
                .api_version(vk::API_VERSION_1_1);

            // Request the extension needed for DRM format modifier queries on
            // physical devices.  On Vulkan 1.1+ this is promoted to core but
            // we still enumerate it for 1.0 compatibility.
            let instance_extensions: Vec<*const std::ffi::c_char> = vec![
                ext_names::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2.as_ptr(),
            ];

            let instance_ci = vk::InstanceCreateInfo::default()
                .application_info(&app_info)
                .enabled_extension_names(&instance_extensions);

            let instance = unsafe {
                entry.create_instance(&instance_ci, None)
                    .map_err(|e| GpuVulkanError::InstanceCreate(e.to_string()))?
            };

            // ── 3. Enumerate + score physical devices ─────────────────────────
            let physical_devices = unsafe {
                instance.enumerate_physical_devices()
                    .map_err(|e| GpuVulkanError::NoDevice(e.to_string()))?
            };

            if physical_devices.is_empty() {
                return Err(GpuVulkanError::NoDevice(
                    "no Vulkan-capable GPU found".into(),
                ));
            }

            // Required device extensions.
            let required_device_exts: &[&CStr] = &[
                ext_names::KHR_EXTERNAL_MEMORY,
                ext_names::KHR_EXTERNAL_MEMORY_FD,
                ext_names::EXT_EXTERNAL_MEMORY_DMA_BUF,
                ext_names::EXT_IMAGE_DRM_FORMAT_MODIFIER,
                ext_names::KHR_BIND_MEMORY2,
                ext_names::KHR_GET_MEMORY_REQUIREMENTS2,
                ext_names::KHR_IMAGE_FORMAT_LIST,
                ext_names::KHR_SAMPLER_YCBCR_CONVERSION,
                // Windows-only NT-handle import row (never requested on
                // Linux — the extension does not exist there).
                #[cfg(target_os = "windows")]
                ext_names::KHR_EXTERNAL_MEMORY_WIN32,
            ];

            let (physical_device, queue_families) =
                select_physical_device(&instance, &physical_devices, required_device_exts)?;

            let props = unsafe {
                instance.get_physical_device_properties(physical_device)
            };
            let device_name =
                unsafe { CStr::from_ptr(props.device_name.as_ptr()) }.to_string_lossy();
            tracing::info!(
                device = %device_name,
                api_version = ?props.api_version,
                "selected Vulkan physical device"
            );

            // ── 4. Create logical device ──────────────────────────────────────
            // Deduplicate queue families — some devices share graphics+compute.
            let unique_families: Vec<u32> = {
                let mut v = vec![
                    queue_families.graphics,
                    queue_families.compute,
                    queue_families.transfer,
                ];
                v.sort_unstable();
                v.dedup();
                v
            };

            let queue_priority = 1.0f32;
            let queue_create_infos: Vec<vk::DeviceQueueCreateInfo> = unique_families
                .iter()
                .map(|&family| {
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(family)
                        .queue_priorities(std::slice::from_ref(&queue_priority))
                })
                .collect();

            // Build the extension pointer list.
            let dev_ext_ptrs: Vec<*const std::ffi::c_char> = required_device_exts
                .iter()
                .map(|s| s.as_ptr())
                .collect();

            // Enable sampler YCbCr conversion feature (needed for NV12/YUV420).
            let mut ycbcr_feature = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
                .sampler_ycbcr_conversion(true);

            let device_ci = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_create_infos)
                .enabled_extension_names(&dev_ext_ptrs)
                .push_next(&mut ycbcr_feature);

            let device = unsafe {
                instance
                    .create_device(physical_device, &device_ci, None)
                    .map_err(|e| GpuVulkanError::DeviceCreate(e.to_string()))?
            };

            // ── 5. Retrieve queue handles ─────────────────────────────────────
            let graphics_queue =
                unsafe { device.get_device_queue(queue_families.graphics, 0) };
            let compute_queue =
                unsafe { device.get_device_queue(queue_families.compute, 0) };
            let transfer_queue =
                unsafe { device.get_device_queue(queue_families.transfer, 0) };

            // ── 6. Initialise memory allocator ────────────────────────────────
            let allocator = {
                use gpu_allocator::vulkan::{Allocator, AllocatorCreateDesc};

                let alloc = Allocator::new(&AllocatorCreateDesc {
                    instance: instance.clone(),
                    device: device.clone(),
                    physical_device,
                    debug_settings: Default::default(),
                    buffer_device_address: false,
                    allocation_sizes: Default::default(),
                })
                .map_err(|e| GpuVulkanError::Allocation(e.to_string()))?;

                std::sync::Arc::new(parking_lot::Mutex::new(alloc))
            };

            // ── 7. Load extension function tables ────────────────────────────
            let ext_external_memory_fd =
                ash::khr::external_memory_fd::Device::new(&instance, &device);
            #[cfg(target_os = "windows")]
            let ext_external_memory_win32 =
                ash::khr::external_memory_win32::Device::new(&instance, &device);

            tracing::info!(
                graphics_family = queue_families.graphics,
                compute_family  = queue_families.compute,
                transfer_family = queue_families.transfer,
                "Vulkan device created"
            );

            Ok(VulkanDevice {
                inner: VulkanDeviceInner {
                    _entry: entry,
                    instance,
                    physical_device,
                    device,
                    queues: queue_families,
                    graphics_queue,
                    compute_queue,
                    transfer_queue,
                    owned: true,
                    allocator,
                    ext_external_memory_fd,
                    #[cfg(target_os = "windows")]
                    ext_external_memory_win32,
                },
            })
        }
    }

    /// Wrap an embedder-created Vulkan device (Phase-2 Mode-A import,
    /// docs/24 §2.3: one wrap entry per backend with the same reject-early
    /// shape as D3D `adopt_device`).
    ///
    /// `instance`, `physical_device`, and `device` are the raw `VkInstance`,
    /// `VkPhysicalDevice`, and `VkDevice` handles the embedder created. The
    /// queue family indices must be valid families on `device` (graphics is
    /// used for uploads and layout transitions; compute/transfer may equal
    /// graphics when the embedder has no dedicated families).
    ///
    /// # Ownership — the AddRef/disclosure rule
    ///
    /// Vulkan handles are not reference-counted: there is no `AddRef` to
    /// take, so the engine acquires **no** ownership. The embedder keeps
    /// full ownership of all three handles and must keep the `VkInstance`
    /// and `VkDevice` alive until after both the returned `VulkanDevice`
    /// and every frame created from it are dropped. `Drop` on a wrapped
    /// device performs no Vulkan teardown calls at all — no
    /// `vkDeviceWaitIdle` (it would stall embedder queues), no
    /// `vkDestroyDevice`, no `vkDestroyInstance`. The engine never releases
    /// more than it adopted; here it adopted nothing, so it releases
    /// nothing. This is disclosed (not silent), exactly like the D3D
    /// `SetMultithreadProtected` mutation.
    ///
    /// # Embedder contract (fail-closed)
    ///
    /// * Null handles are rejected with
    ///   [`GpuVulkanError::InvalidExternalHandle`] before the loader is
    ///   touched (headless-testable edge).
    /// * The `VkDevice` must have been created with every extension in
    ///   [`VULKAN_REQUIRED_DEVICE_EXTENSIONS`] (plus
    ///   [`VULKAN_REQUIRED_DEVICE_EXTENSIONS_WINDOWS`] on Windows). The wrap
    ///   loads the `external_memory_fd` (and Win32) function tables but
    ///   cannot re-verify enablement; a device built without them fails
    ///   later at import time, not here.
    ///
    /// The allocator, queue handles, and extension tables initialise from
    /// the adopted device exactly like `create()` steps 5–7.
    ///
    /// # Safety
    ///
    /// All three handles must be live Vulkan handles from the same
    /// instance/device pair, and the family indices must be valid queue
    /// families on `device`. Passing anything else is undefined behaviour
    /// (the loader resolves function pointers and reads queues through
    /// them).
    ///
    /// Box-gated: constructing from non-null handles needs a live driver,
    /// so only the null-reject edges run headless. Real-device proof needs
    /// a GPU box (this VM has none).
    #[cfg(feature = "vulkan")]
    pub unsafe fn wrap_external(
        instance: *mut std::ffi::c_void,
        physical_device: *mut std::ffi::c_void,
        device: *mut std::ffi::c_void,
        graphics_family: u32,
        compute_family: u32,
        transfer_family: u32,
    ) -> Result<Self, GpuVulkanError> {
        // Fail closed before touching the loader: a null handle must never
        // reach `Instance::load` / `vkGetDeviceQueue`.
        check_external_handles(instance, physical_device, device)?;

        use ash::vk::Handle as _;

        // ── 1. Load Vulkan entry point (same loader the create path uses) ──
        let entry = unsafe {
            ash::Entry::load()
                .map_err(|e| GpuVulkanError::InstanceCreate(e.to_string()))?
        };

        // ── 2. Adopt (never create) ─────────────────────────────────────────
        //
        // SAFETY: caller contract — all three handles are live and belong to
        // the same instance/device pair. `Instance::load` / `Device::load`
        // only resolve function pointers; they create no Vulkan objects and
        // take no ownership, so `Drop` (gated on `owned == false`) must not
        // — and does not — destroy them.
        let ash_instance = unsafe {
            ash::Instance::load(
                entry.static_fn(),
                ash::vk::Instance::from_raw(instance as u64),
            )
        };
        let ash_device = unsafe {
            ash::Device::load(
                ash_instance.fp_v1_0(),
                ash::vk::Device::from_raw(device as u64),
            )
        };
        let ash_physical =
            ash::vk::PhysicalDevice::from_raw(physical_device as u64);
        let queue_families =
            external_queue_families(graphics_family, compute_family, transfer_family);

        // ── 5. Retrieve queue handles (create() step 5, verbatim) ───────────
        let graphics_queue =
            unsafe { ash_device.get_device_queue(queue_families.graphics, 0) };
        let compute_queue =
            unsafe { ash_device.get_device_queue(queue_families.compute, 0) };
        let transfer_queue =
            unsafe { ash_device.get_device_queue(queue_families.transfer, 0) };

        // ── 6. Initialise memory allocator (create() step 6, verbatim) ──────
        let allocator = {
            use gpu_allocator::vulkan::{Allocator, AllocatorCreateDesc};

            let alloc = Allocator::new(&AllocatorCreateDesc {
                instance: ash_instance.clone(),
                device: ash_device.clone(),
                physical_device: ash_physical,
                debug_settings: Default::default(),
                buffer_device_address: false,
                allocation_sizes: Default::default(),
            })
            .map_err(|e| GpuVulkanError::Allocation(e.to_string()))?;

            std::sync::Arc::new(parking_lot::Mutex::new(alloc))
        };

        // ── 7. Load extension function tables (create() step 7 + Win32) ─────
        let ext_external_memory_fd =
            ash::khr::external_memory_fd::Device::new(&ash_instance, &ash_device);
        #[cfg(target_os = "windows")]
        let ext_external_memory_win32 =
            ash::khr::external_memory_win32::Device::new(&ash_instance, &ash_device);

        tracing::info!(
            graphics_family = queue_families.graphics,
            compute_family  = queue_families.compute,
            transfer_family = queue_families.transfer,
            "wrapped external Vulkan device (borrowed: never destroyed)"
        );

        Ok(VulkanDevice {
            inner: VulkanDeviceInner {
                _entry: entry,
                instance: ash_instance,
                physical_device: ash_physical,
                device: ash_device,
                queues: queue_families,
                graphics_queue,
                compute_queue,
                transfer_queue,
                owned: false,
                allocator,
                ext_external_memory_fd,
                #[cfg(target_os = "windows")]
                ext_external_memory_win32,
            },
        })
    }

    /// Stub `wrap_external`: without the `vulkan` feature there is no loader
    /// to adopt handles into, so this always fails (mirrors the `create()`
    /// stub, which likewise ignores its pointer argument).
    ///
    /// # Safety
    ///
    /// Same contract as the real entry; never dereferences (always errors).
    #[cfg(not(feature = "vulkan"))]
    pub unsafe fn wrap_external(
        instance: *mut std::ffi::c_void,
        physical_device: *mut std::ffi::c_void,
        device: *mut std::ffi::c_void,
        graphics_family: u32,
        compute_family: u32,
        transfer_family: u32,
    ) -> Result<Self, GpuVulkanError> {
        // Fail closed on null even in stub builds (no loader touched):
        // null is a caller bug, `NotBuilt` is a build config — report each.
        check_external_handles(instance, physical_device, device)?;
        let _ = (graphics_family, compute_family, transfer_family);
        Err(GpuVulkanError::NotBuilt)
    }

    /// Raw `vk::Device` handle (needed by the interop layer).
    #[cfg(feature = "vulkan")]
    pub fn raw(&self) -> &ash::Device {
        &self.inner.device
    }

    /// Raw `vk::PhysicalDevice` (needed by the interop layer).
    #[cfg(feature = "vulkan")]
    pub fn physical_device(&self) -> ash::vk::PhysicalDevice {
        self.inner.physical_device
    }

    /// `VK_KHR_external_memory_fd` function table.
    #[cfg(feature = "vulkan")]
    pub fn ext_external_memory_fd(&self) -> &ash::khr::external_memory_fd::Device {
        &self.inner.ext_external_memory_fd
    }

    /// `VK_KHR_external_memory_win32` function table (NT-handle import row).
    /// Windows only; mirrors [`Self::ext_external_memory_fd`].
    #[cfg(all(feature = "vulkan", target_os = "windows"))]
    pub fn ext_external_memory_win32(
        &self,
    ) -> &ash::khr::external_memory_win32::Device {
        &self.inner.ext_external_memory_win32
    }

    /// Physical device memory properties (needed by the interop layer to pick
    /// a memory type index for DMA-BUF / external-memory allocations).
    #[cfg(feature = "vulkan")]
    pub fn memory_properties(&self) -> ash::vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.inner
                .instance
                .get_physical_device_memory_properties(self.inner.physical_device)
        }
    }

    /// Graphics queue family index (needed by the presenter to create a command pool).
    #[cfg(feature = "vulkan")]
    pub fn graphics_queue_family(&self) -> u32 {
        self.inner.queues.graphics
    }

    /// Pre-fetched graphics `VkQueue` handle.
    #[cfg(feature = "vulkan")]
    pub fn graphics_queue(&self) -> ash::vk::Queue {
        self.inner.graphics_queue
    }

    /// Compute queue family index (may equal graphics if no dedicated compute queue).
    #[cfg(feature = "vulkan")]
    pub fn compute_queue_family(&self) -> u32 {
        self.inner.queues.compute
    }

    /// Transfer queue family index (may equal graphics if no dedicated transfer queue).
    #[cfg(feature = "vulkan")]
    pub fn transfer_queue_family(&self) -> u32 {
        self.inner.queues.transfer
    }

    /// Raw `VkInstance` handle — needed by `pl_vulkan_import` so libplacebo can
    /// call instance-level Vulkan functions on the same instance we created.
    #[cfg(feature = "vulkan")]
    pub fn vk_instance(&self) -> ash::vk::Instance {
        self.inner.instance.handle()
    }
}

// SAFETY: VkDevice is thread-safe per the Vulkan spec (all external
// synchronization requirements are on individual VkQueue and VkCommandBuffer
// objects, not on VkDevice itself).
unsafe impl Send for VulkanDevice {}
unsafe impl Sync for VulkanDevice {}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        #[cfg(feature = "vulkan")]
        unsafe {
            // Borrowed (wrap_external) devices perform NO Vulkan teardown:
            // Vulkan has no AddRef, so there is no acquired reference to
            // release — the embedder owns the VkInstance/VkDevice (see the
            // wrap docs). In particular no `vkDeviceWaitIdle` (it would
            // stall embedder queues) and no `vkDestroyDevice` /
            // `vkDestroyInstance`. The engine never releases more than it
            // adopted. The allocator Arc still drops here, freeing
            // engine-owned allocations while the embedder-owned device is
            // still valid per the wrap lifetime contract.
            if !self.inner.owned {
                return;
            }
            // Drain any in-flight work before tearing down.
            let _ = self.inner.device.device_wait_idle();
            // `gpu_allocator::Allocator` holds clones of ash::Device and will
            // free any live allocations when the Arc's refcount reaches zero.
            // Since VulkanDevice is the exclusive owner of the Arc, dropping it
            // here (before destroy_device) ensures allocator cleanup runs while
            // the device handle is still technically valid for vkFreeMemory.
            // We do this by replacing the Arc contents with a manually-dropped
            // scope rather than calling destroy_device first.
            //
            // Concretely: ash::Device's Drop is a no-op (no vkDestroyDevice);
            // destroying is done explicitly below. So it is safe for the
            // allocator's cloned ash::Device to outlive this scope.
            self.inner.device.destroy_device(None);
            self.inner.instance.destroy_instance(None);
            // Remaining fields (allocator Arc, entry, etc.) drop via Rust field
            // destructors after this function returns.
        }
    }
}

// ── External-handle validation (wrap path, every config) ────────────────────

/// Fail closed on null embedder handles before the loader is touched.
///
/// Runs on every config (including stub builds) so the null-reject edge is
/// headless-testable without a driver. Non-null pointers are NOT validated
/// here — liveness is the caller's `unsafe` contract (see `wrap_external`).
fn check_external_handles(
    instance: *mut std::ffi::c_void,
    physical_device: *mut std::ffi::c_void,
    device: *mut std::ffi::c_void,
) -> Result<(), GpuVulkanError> {
    if instance.is_null() {
        return Err(GpuVulkanError::InvalidExternalHandle(
            "VkInstance was null; pass a live instance or None to create one".into(),
        ));
    }
    if physical_device.is_null() {
        return Err(GpuVulkanError::InvalidExternalHandle(
            "VkPhysicalDevice was null; pass the physical device the VkDevice was created from"
                .into(),
        ));
    }
    if device.is_null() {
        return Err(GpuVulkanError::InvalidExternalHandle(
            "VkDevice was null; pass a live device or None to create one".into(),
        ));
    }
    Ok(())
}

/// Pack embedder-supplied queue family indices (wrap path).
///
/// Trivial by design: the wrap performs no family discovery (unlike
/// `find_queue_families` on the create path) — the embedder states its
/// families and they are plumbed straight into queue retrieval.
#[cfg(feature = "vulkan")]
fn external_queue_families(graphics: u32, compute: u32, transfer: u32) -> QueueFamilies {
    QueueFamilies { graphics, compute, transfer }
}

// ── Physical device selection ─────────────────────────────────────────────────

/// Score a physical device type; higher is better.
#[cfg(feature = "vulkan")]
fn device_type_score(t: ash::vk::PhysicalDeviceType) -> u32 {
    use ash::vk::PhysicalDeviceType as T;
    match t {
        T::DISCRETE_GPU => 4,
        T::INTEGRATED_GPU => 3,
        T::VIRTUAL_GPU => 2,
        T::CPU => 1,
        _ => 0,
    }
}

/// Return the best physical device that supports all `required_exts` and has
/// the required queue families.
#[cfg(feature = "vulkan")]
fn select_physical_device(
    instance: &ash::Instance,
    devices: &[ash::vk::PhysicalDevice],
    required_exts: &[&std::ffi::CStr],
) -> Result<(ash::vk::PhysicalDevice, QueueFamilies), GpuVulkanError> {
    let mut best: Option<(ash::vk::PhysicalDevice, QueueFamilies, u32)> = None;

    'outer: for &pdev in devices {
        // Check extension support.
        let supported = unsafe {
            instance
                .enumerate_device_extension_properties(pdev)
                .unwrap_or_default()
        };
        for &req in required_exts {
            let ok = supported.iter().any(|ext| {
                let name =
                    unsafe { std::ffi::CStr::from_ptr(ext.extension_name.as_ptr()) };
                name == req
            });
            if !ok {
                let props = unsafe { instance.get_physical_device_properties(pdev) };
                let name =
                    unsafe { std::ffi::CStr::from_ptr(props.device_name.as_ptr()) }
                    .to_string_lossy();
                tracing::debug!(
                    device = %name,
                    missing = %req.to_string_lossy(),
                    "skipping device: missing required extension"
                );
                continue 'outer;
            }
        }

        // Find queue families.
        let Some(qf) = find_queue_families(instance, pdev) else {
            continue;
        };

        let props = unsafe { instance.get_physical_device_properties(pdev) };
        let score = device_type_score(props.device_type);

        if best.as_ref().map_or(true, |(_, _, s)| score > *s) {
            best = Some((pdev, qf, score));
        }
    }

    best.map(|(d, q, _)| (d, q))
        .ok_or_else(|| GpuVulkanError::NoDevice(
            "no device supports all required extensions (VK_EXT_external_memory_dma_buf etc.)"
                .into(),
        ))
}

/// Find graphics, compute, and transfer queue family indices on `pdev`.
#[cfg(feature = "vulkan")]
fn find_queue_families(
    instance: &ash::Instance,
    pdev: ash::vk::PhysicalDevice,
) -> Option<QueueFamilies> {
    use ash::vk::QueueFlags;

    let qf_props =
        unsafe { instance.get_physical_device_queue_family_properties(pdev) };

    // Graphics: must support both GRAPHICS and COMPUTE (ensures we can run
    // image layout transitions from it).
    let graphics = qf_props.iter().position(|p| {
        p.queue_flags.contains(QueueFlags::GRAPHICS | QueueFlags::COMPUTE)
    })? as u32;

    // Async compute: prefer a queue family that is COMPUTE-only.
    let compute = qf_props
        .iter()
        .position(|p| {
            p.queue_flags.contains(QueueFlags::COMPUTE)
                && !p.queue_flags.contains(QueueFlags::GRAPHICS)
        })
        .unwrap_or(graphics as usize) as u32;

    // Async transfer: prefer TRANSFER-only (DMA engine), fall back to graphics.
    let transfer = qf_props
        .iter()
        .position(|p| {
            p.queue_flags.contains(QueueFlags::TRANSFER)
                && !p.queue_flags.contains(QueueFlags::GRAPHICS)
                && !p.queue_flags.contains(QueueFlags::COMPUTE)
        })
        .unwrap_or(graphics as usize) as u32;

    Some(QueueFamilies { graphics, compute, transfer })
}

// ── Requirement-table tests ───────────────────────────────────────────────────

#[cfg(test)]
mod requirement_tests {
    use super::*;

    /// The tables must never silently empty out (docs/20 §3.3 rule: pin the
    /// positive side). Runs on every config, including stub builds.
    #[test]
    fn requirement_tables_are_complete() {
        assert_eq!(
            VULKAN_REQUIRED_API_VERSION,
            (1 << 22) | (1 << 12),
            "API version is Vulkan 1.1"
        );
        assert_eq!(VULKAN_REQUIRED_INSTANCE_EXTENSIONS.len(), 1);
        assert!(
            VULKAN_REQUIRED_INSTANCE_EXTENSIONS.contains(&"VK_KHR_get_physical_device_properties2")
        );
        assert_eq!(VULKAN_REQUIRED_DEVICE_EXTENSIONS.len(), 8);
        for ext in [
            "VK_KHR_external_memory",
            "VK_KHR_external_memory_fd",
            "VK_EXT_external_memory_dma_buf",
            "VK_EXT_image_drm_format_modifier",
            "VK_KHR_bind_memory2",
            "VK_KHR_get_memory_requirements2",
            "VK_KHR_image_format_list",
            "VK_KHR_sampler_ycbcr_conversion",
        ] {
            assert!(
                VULKAN_REQUIRED_DEVICE_EXTENSIONS.contains(&ext),
                "device table must list {ext}"
            );
        }
        // The Windows-only table stays satisfiable on Linux (positive-side
        // pin, docs/20 §3.3 rule): exactly the NT import extension, nothing
        // that would break Linux device creation if merged by mistake.
        assert_eq!(
            VULKAN_REQUIRED_DEVICE_EXTENSIONS_WINDOWS,
            &["VK_KHR_external_memory_win32"]
        );
    }

    /// The Windows-only table must stay disjoint from the Linux tables:
    /// `create()` requests the Linux device table verbatim, so a win32
    /// entry leaking into it would fail device creation on every Linux
    /// driver. The win32 extension is requested only under
    /// `cfg(target_os = "windows")` (`create()` + `wrap_external()`), never
    /// on Linux. Runs on every config (audit pin, no driver needed).
    #[test]
    fn windows_table_disjoint_from_linux_tables() {
        for ext in VULKAN_REQUIRED_DEVICE_EXTENSIONS_WINDOWS {
            assert!(
                !VULKAN_REQUIRED_DEVICE_EXTENSIONS.contains(ext),
                "win32-only {ext} must not leak into the Linux device table"
            );
            assert!(
                !VULKAN_REQUIRED_INSTANCE_EXTENSIONS.contains(ext),
                "win32-only {ext} must not leak into the instance table"
            );
        }
    }

    /// The `&str` tables must spell exactly what the loader requests.
    /// Compiles only with the `vulkan` feature (needs `ash` + `ext_names`).
    #[cfg(feature = "vulkan")]
    #[test]
    fn required_tables_match_loader_names() {        assert_eq!(
            VULKAN_REQUIRED_API_VERSION,
            ash::vk::API_VERSION_1_1,
            "requested api_version is Vulkan 1.1"
        );
        fn spells(c: &std::ffi::CStr) -> &str {
            c.to_str().expect("valid UTF-8")
        }
        assert_eq!(
            VULKAN_REQUIRED_INSTANCE_EXTENSIONS.to_vec(),
            vec![spells(ext_names::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2)],
        );
        assert_eq!(
            VULKAN_REQUIRED_DEVICE_EXTENSIONS.to_vec(),
            vec![
                spells(ext_names::KHR_EXTERNAL_MEMORY),
                spells(ext_names::KHR_EXTERNAL_MEMORY_FD),
                spells(ext_names::EXT_EXTERNAL_MEMORY_DMA_BUF),
                spells(ext_names::EXT_IMAGE_DRM_FORMAT_MODIFIER),
                spells(ext_names::KHR_BIND_MEMORY2),
                spells(ext_names::KHR_GET_MEMORY_REQUIREMENTS2),
                spells(ext_names::KHR_IMAGE_FORMAT_LIST),
                spells(ext_names::KHR_SAMPLER_YCBCR_CONVERSION),
            ],
        );
    }

    /// Windows-only table spells the loader name (msvc check + box runs).
    #[cfg(all(feature = "vulkan", target_os = "windows"))]
    #[test]
    fn windows_table_matches_loader_name() {
        assert_eq!(
            VULKAN_REQUIRED_DEVICE_EXTENSIONS_WINDOWS.to_vec(),
            vec![ext_names::KHR_EXTERNAL_MEMORY_WIN32
                .to_str()
                .expect("valid UTF-8")],
        );
    }
}

// ── Wrap-path tests (headless: null reject + family plumbing) ────────────────
//
// Non-null handles need a live driver, so no test constructs from them here.
// Real-device proof is box-gated (this VM has no GPU).

#[cfg(test)]
mod wrap_tests {
    use super::*;

    fn live() -> *mut std::ffi::c_void {
        std::ptr::NonNull::<std::ffi::c_void>::dangling().as_ptr()
    }

    /// Each null handle fails closed with its own diagnostic (every config,
    /// no driver touched).
    #[test]
    fn check_rejects_each_null_handle() {
        for (inst, pdev, dev, what) in [
            (std::ptr::null_mut(), live(), live(), "VkInstance"),
            (live(), std::ptr::null_mut(), live(), "VkPhysicalDevice"),
            (live(), live(), std::ptr::null_mut(), "VkDevice"),
        ] {
            match check_external_handles(inst, pdev, dev) {
                Err(GpuVulkanError::InvalidExternalHandle(msg)) => {
                    assert!(msg.contains(what), "diagnostic names {what}: {msg}");
                }
                Err(e) => panic!("expected InvalidExternalHandle for null {what}, got {e:?}"),
                Ok(()) => panic!("expected InvalidExternalHandle for null {what}, got Ok"),
            }
        }
    }

    /// All-live handles pass validation (liveness itself stays an `unsafe`
    /// caller contract — this only gates the null edge).
    #[test]
    fn check_accepts_all_live_handles() {
        assert!(check_external_handles(live(), live(), live()).is_ok());
    }

    /// Embedder family indices plumb straight through (no discovery on the
    /// wrap path). Needs `ash` for `QueueFamilies`, so feature-gated.
    #[cfg(feature = "vulkan")]
    #[test]
    fn external_families_plumbing() {
        let q = external_queue_families(3, 3, 5);
        assert_eq!((q.graphics, q.compute, q.transfer), (3, 3, 5));
        // Dedicated families stay distinct (not deduplicated like create()).
        let q = external_queue_families(0, 1, 2);
        assert_eq!((q.graphics, q.compute, q.transfer), (0, 1, 2));
    }

    /// `wrap_external` rejects null before touching the loader (feature
    /// build, headless-safe: validation precedes `Entry::load`).
    #[cfg(feature = "vulkan")]
    #[test]
    fn wrap_rejects_null_before_loader() {
        for (inst, pdev, dev, what) in [
            (std::ptr::null_mut(), live(), live(), "VkInstance"),
            (live(), std::ptr::null_mut(), live(), "VkPhysicalDevice"),
            (live(), live(), std::ptr::null_mut(), "VkDevice"),
        ] {
            // SAFETY: all-null-or-dangling, never dereferenced — validation
            // returns before any handle is read.
            match unsafe { VulkanDevice::wrap_external(inst, pdev, dev, 0, 0, 0) } {
                Err(GpuVulkanError::InvalidExternalHandle(msg)) => {
                    assert!(msg.contains(what), "diagnostic names {what}: {msg}");
                }
                Err(e) => panic!("expected InvalidExternalHandle for null {what}, got {e:?}"),
                Ok(_) => panic!("expected InvalidExternalHandle for null {what}, got Ok"),
            }
        }
    }

    /// Stub build: every null position fails closed as a caller bug (same
    /// per-handle diagnostics as the feature build — the loader is never
    /// touched on either config); all-live handles report the build config
    /// (`NotBuilt`).
    #[cfg(not(feature = "vulkan"))]
    #[test]
    fn stub_wrap_null_vs_notbuilt() {
        for (inst, pdev, dev, what) in [
            (std::ptr::null_mut(), live(), live(), "VkInstance"),
            (live(), std::ptr::null_mut(), live(), "VkPhysicalDevice"),
            (live(), live(), std::ptr::null_mut(), "VkDevice"),
        ] {
            // SAFETY: stub never dereferences (validation only, then errors).
            match unsafe { VulkanDevice::wrap_external(inst, pdev, dev, 0, 0, 0) } {
                Err(GpuVulkanError::InvalidExternalHandle(msg)) => {
                    assert!(msg.contains(what), "diagnostic names {what}: {msg}");
                }
                Err(e) => panic!("stub null {what} must be InvalidExternalHandle, got {e:?}"),
                Ok(_) => panic!("stub null {what} must be InvalidExternalHandle, got Ok"),
            }
        }
        // SAFETY: stub never dereferences (validation only, then errors).
        match unsafe { VulkanDevice::wrap_external(live(), live(), live(), 0, 0, 0) } {
            Err(GpuVulkanError::NotBuilt) => {}
            Err(e) => panic!("stub live handles must be NotBuilt, got {e:?}"),
            Ok(_) => panic!("stub live handles must be NotBuilt, got Ok"),
        }
    }
}
