//! Linux: VA-API decode surface → Vulkan via DMA-BUF zero-copy import.
//!
//! # Import path (the 5 steps)
//!
//! 1. **`vaExportSurfaceHandle`** — ask the VAAPI driver to export the
//!    underlying GEM BO as a set of DRM PRIME 2 file descriptors
//!    (`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`).  For NV12 this is two plane
//!    fds (or one fd with plane offsets, depending on the driver).
//!
//! 2. **`vkCreateImage`** with:
//!    * `VkExternalMemoryImageCreateInfo { handleTypes = DMA_BUF_BIT_EXT }`
//!    * `VkImageDrmFormatModifierExplicitCreateInfoEXT` with the modifier and
//!      per-plane offset/pitch reported by `VADRMPRIMESurfaceDescriptor`.
//!    * Format = `VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` (NV12).
//!
//! 3. **`vkGetImageMemoryRequirements2`** to find the allocation size for each
//!    plane/memory object.
//!
//! 4. **`vkAllocateMemory`** with `VkImportMemoryFdInfoKHR` for each DMA-BUF
//!    fd (one allocation per DRM object).
//!
//! 5. **`vkBindImageMemory2`** with `VkBindImagePlaneMemoryInfo` for multi-
//!    plane formats (NV12 = 2 planes bound to 2 memory objects).
//!
//! # References
//!
//! * mpv: `video/out/hwdec/hwdec_vaapi.c:310` (`vaExportSurfaceHandle`)
//!   + `video/out/hwdec/hwdec_drmprime.c` (DRM-PRIME mapper)
//! * FFmpeg: `libavutil/hwcontext_vulkan.c` — `vulkan_map_frame_to_mem`
//! * Vulkan spec §47.2 "File Descriptor External Memory"
//! * VA-API spec: `va/va_drmcommon.h` — `VADRMPRIMESurfaceDescriptor`

#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
use engine_decode::hw_frame::ColorMetadata;
use engine_decode::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle};
use engine_gpu_vulkan::VulkanDevice;

use crate::InteropError;

// ── VA-API FFI ────────────────────────────────────────────────────────────────
//
// We bind only the symbols we actually call; the full VA-API surface is not
// needed here.  The library is linked at build time via `build.rs`.

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
mod va_ffi {
    use std::os::raw::{c_int, c_uint, c_void};

    /// Opaque VA display handle (returned by `vaGetDisplayDRM`).
    pub type VADisplay = *mut c_void;
    /// A decoded surface identifier.
    pub type VASurfaceID = c_uint;

    pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x40000000;
    pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
    pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
    // Both flags combined — driver reports each layer (plane) separately.
    pub const VA_EXPORT_FLAGS: u32 =
        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS;

    pub const VA_STATUS_SUCCESS: i32 = 0;

    pub const VA_DRMPRIME_NUM_OBJECTS_MAX: usize = 4;
    pub const VA_DRMPRIME_NUM_LAYERS_MAX: usize = 4;

    /// One DRM GEM buffer object (file descriptor + size + modifier).
    #[repr(C)]
    pub struct VADRMPRIMEObjectDescriptor {
        /// DRM PRIME file descriptor.  We must close this when done.
        pub fd: c_int,
        /// Total size of the buffer in bytes.
        pub size: u32,
        /// DRM format modifier for this buffer.
        pub drm_format_modifier: u64,
    }

    /// One image layer — maps to one Vulkan plane.
    #[repr(C)]
    pub struct VADRMPRIMELayerDescriptor {
        /// DRM FourCC format for this layer.
        pub drm_format: u32,
        /// Number of planes in this layer (1 for luma, 1 for UV chroma).
        pub num_planes: u32,
        /// Index into the `objects` array for each plane.
        pub object_index: [u32; 4],
        /// Byte offset of each plane within its object.
        pub offset: [u32; 4],
        /// Row pitch (stride) in bytes for each plane.
        pub pitch: [u32; 4],
    }

    /// The full surface export descriptor.
    #[repr(C)]
    pub struct VADRMPRIMESurfaceDescriptor {
        /// FourCC format of the whole surface (e.g. `b'NV12'` = `0x3231564e`).
        pub fourcc: u32,
        pub width: u32,
        pub height: u32,
        /// Number of DRM buffer objects (1 for packed, 2 for semi-planar).
        pub num_objects: u32,
        pub objects: [VADRMPRIMEObjectDescriptor; VA_DRMPRIME_NUM_OBJECTS_MAX],
        /// Number of layers (usually 1 per plane for SEPARATE_LAYERS flag).
        pub num_layers: u32,
        pub layers: [VADRMPRIMELayerDescriptor; VA_DRMPRIME_NUM_LAYERS_MAX],
    }

    // VA-API symbols from libva / libva-drm.
    // Linked via `[link]` attributes; see interop/build.rs.
    #[link(name = "va-drm")]
    #[link(name = "va")]
    unsafe extern "C" {
        /// Open a VA display from a DRM file descriptor.
        pub fn vaGetDisplayDRM(fd: c_int) -> VADisplay;
        /// Initialise VA-API on a display; populates major/minor version.
        pub fn vaInitialize(dpy: VADisplay, major: *mut c_int, minor: *mut c_int) -> i32;
        /// Terminate (and free) a VA display obtained from `vaGetDisplayDRM`.
        pub fn vaTerminate(dpy: VADisplay) -> i32;
        /// Export a surface as DRM PRIME 2 file descriptors.
        pub fn vaExportSurfaceHandle(
            dpy: VADisplay,
            surface_id: VASurfaceID,
            mem_type: u32,
            flags: u32,
            descriptor: *mut c_void,
        ) -> i32;
        /// Block until all pending operations on a surface complete.
        ///
        /// The Tier-1 download calls this before derive/get (same as
        /// FFmpeg's `vaapi_transfer_data_from`); the render thread waits
        /// inside this call, so no new fence is introduced (docs/14 §8).
        pub fn vaSyncSurface(dpy: VADisplay, surface: VASurfaceID) -> i32;
        /// Derive a `VAImage` directly from a surface (zero-copy when the
        /// driver supports it). Preferred over create+get (mpv
        /// `video/out/vo_vaapi.c:265-280`).
        pub fn vaDeriveImage(dpy: VADisplay, surface: VASurfaceID, image: *mut VAImage) -> i32;
        /// Allocate a `VAImage` of an explicit format (create+get fallback
        /// when derive is unsupported or reports a foreign fourcc).
        pub fn vaCreateImage(
            dpy: VADisplay,
            format: *mut VAImageFormat,
            width: c_int,
            height: c_int,
            image: *mut VAImage,
        ) -> i32;
        /// Copy (converting if needed) a surface region into an image.
        pub fn vaGetImage(
            dpy: VADisplay,
            surface: VASurfaceID,
            x: c_int,
            y: c_int,
            width: c_uint,
            height: c_uint,
            image: VASurfaceID,
        ) -> i32;
        /// Map an image's data buffer into client address space.
        pub fn vaMapBuffer(dpy: VADisplay, buf_id: c_uint, pbuf: *mut *mut c_void) -> i32;
        /// Unmap an image's data buffer.
        pub fn vaUnmapBuffer(dpy: VADisplay, buf_id: c_uint) -> i32;
        /// Destroy an image (releases the driver-side copy/derivation).
        pub fn vaDestroyImage(dpy: VADisplay, image: c_uint) -> i32;
        /// Upper bound on the number of supported image formats.
        pub fn vaMaxNumImageFormats(dpy: VADisplay) -> c_int;
        /// Enumerate the supported image formats (for the create fallback).
        pub fn vaQueryImageFormats(
            dpy: VADisplay,
            format_list: *mut VAImageFormat,
            num_formats: *mut c_int,
        ) -> i32;
    }

    /// `VAImageFormat` — libva `va/va.h:4689-4702` (libva 2.22.0, stable ABI).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct VAImageFormat {
        pub fourcc: u32,
        pub byte_order: u32,
        pub bits_per_pixel: u32,
        /// For RGB formats: significant bits per pixel.
        pub depth: u32,
        pub red_mask: u32,
        pub green_mask: u32,
        pub blue_mask: u32,
        pub alpha_mask: u32,
        pub va_reserved: [u32; 4],
    }

    /// `VAImage` — libva `va/va.h:4706-4746` (notably `width`/`height` are
    /// `u16`, not `u32` — verified against the installed header, not memory).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct VAImage {
        pub image_id: c_uint,
        pub format: VAImageFormat,
        pub buf: c_uint,
        pub width: u16,
        pub height: u16,
        pub data_size: u32,
        /// Cannot exceed 3; NV12/P010 derived images report 2.
        pub num_planes: u32,
        /// Scanline pitch in bytes per plane (may over-allocate).
        pub pitches: [u32; 3],
        /// Byte offset of each plane within the mapped buffer.
        pub offsets: [u32; 3],
        pub num_palette_entries: i32,
        pub entry_bytes: i32,
        pub component_order: [i8; 4],
        pub va_reserved: [u32; 4],
    }
}

// ── Helper: DRM FourCC → VkFormat ────────────────────────────────────────────

/// Map a DRM FourCC to the nearest Vulkan format for multi-plane YUV import.
///
/// Only formats likely to appear on VAAPI NV12/P010 decode are handled; the
/// rest fall through to an error.
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
fn drm_fourcc_to_vk_format(fourcc: u32) -> Result<ash::vk::Format, InteropError> {
    use ash::vk::Format;
    // DRM FourCC values (little-endian byte order of ASCII chars).
    const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12"); // 0x3231564e
    const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010"); // 0x30313050

    match fourcc {
        DRM_FORMAT_NV12 => Ok(Format::G8_B8R8_2PLANE_420_UNORM),
        DRM_FORMAT_P010 => Ok(Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16),
        other => Err(InteropError::UnsupportedFormat(format!(
            "unsupported DRM FourCC 0x{other:08x}"
        ))),
    }
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Import a VA-API surface into Vulkan as a `VkImage` via DMA-BUF.
///
/// This is a zero-copy operation: the GPU memory backing the decoder output
/// is directly wrapped as a Vulkan image without any CPU readback.
///
/// # Safety
///
/// * `frame.handle` must be `HwSurfaceHandle::Vaapi` with a valid `surface_id`
///   and a `drm_device_fd` that was used to open the VAAPI device.
/// * The returned `VulkanFrame` must be dropped before the underlying
///   `HwFrame` is released (the DMA-BUF fd chain must remain valid).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
pub fn import_vaapi_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    use ash::vk;
    use std::os::unix::io::{FromRawFd, OwnedFd};

    let HwSurfaceHandle::Vaapi {
        surface_id,
        drm_device_fd,
    } = &frame.handle
    else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "vaapi".into(),
            got: format!("{:?}", frame.handle),
        });
    };

    if *drm_device_fd < 0 {
        return Err(InteropError::Other(
            "drm_device_fd is -1; Phase 1 requires a real fd from av_hwdevice_ctx_create".into(),
        ));
    }

    tracing::debug!(
        surface_id,
        drm_device_fd,
        "importing VA-API surface into Vulkan via DMA-BUF"
    );

    // ── Step 1: open a VA display and export the surface ──────────────────
    let desc = unsafe {
        // Open a temporary VA display on the DRM fd.  We only need it for
        // the duration of the export call.
        let va_display = va_ffi::vaGetDisplayDRM(*drm_device_fd);
        if va_display.is_null() {
            return Err(InteropError::VaapiExport(
                "vaGetDisplayDRM returned NULL".into(),
            ));
        }

        let mut major = 0i32;
        let mut minor = 0i32;
        let st = va_ffi::vaInitialize(va_display, &mut major, &mut minor);
        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaInitialize failed (status={st})"
            )));
        }

        let mut desc = std::mem::MaybeUninit::<va_ffi::VADRMPRIMESurfaceDescriptor>::uninit();
        let st = va_ffi::vaExportSurfaceHandle(
            va_display,
            *surface_id,
            va_ffi::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
            va_ffi::VA_EXPORT_FLAGS,
            desc.as_mut_ptr() as *mut std::ffi::c_void,
        );
        let _ = va_ffi::vaTerminate(va_display);

        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaExportSurfaceHandle failed (status={st})"
            )));
        }
        desc.assume_init()
    };

    let num_objects = desc.num_objects as usize;
    let num_layers = desc.num_layers as usize;
    tracing::debug!(
        fourcc = format!("{:08x}", desc.fourcc),
        num_objects,
        num_layers,
        width = desc.width,
        height = desc.height,
        "DRM PRIME 2 export"
    );

    // ── Step 2: determine Vulkan format from the DRM FourCC ───────────────
    // For multi-plane formats (NV12) each layer == one plane; the layer's
    // `drm_format` tells us the per-plane FourCC.  The whole-surface FourCC
    // gives us the Vulkan format.
    let vk_format = drm_fourcc_to_vk_format(desc.fourcc)?;

    // ── Step 3: build per-plane modifier / offset / stride info ──────────
    // We assume SEPARATE_LAYERS, so layer i == plane i.
    // All planes of an NV12 frame often live in a single DRM object (object 0)
    // but at different offsets; P010 may also do this.

    let num_planes = num_layers.max(1);
    let mut plane_layouts = Vec::with_capacity(num_planes);
    for layer_idx in 0..num_layers {
        let layer = &desc.layers[layer_idx];
        let obj_idx = layer.object_index[0] as usize;
        let modifier = desc.objects[obj_idx].drm_format_modifier;
        plane_layouts.push(vk::SubresourceLayout {
            offset: layer.offset[0] as u64,
            row_pitch: layer.pitch[0] as u64,
            // size / depth / array_pitch are unused for drm-modifier images
            size: 0,
            depth_pitch: 0,
            array_pitch: 0,
        });
        let _ = modifier; // modifier is the same for all planes from one object
    }

    // All planes share the same DRM format modifier (they come from the same
    // driver allocation).
    let drm_modifier = desc.objects[0].drm_format_modifier;

    // ── Step 4: vkCreateImage with external memory + DRM modifier ─────────
    let raw_device = device.raw();
    let vk_width = desc.width;
    let vk_height = desc.height;

    let mut ext_mem_ci = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);

    let mut drm_mod_ci = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(drm_modifier)
        .plane_layouts(&plane_layouts);

    let image_ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D {
            width: vk_width,
            height: vk_height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        // TILING_DRM_FORMAT_MODIFIER_EXT is required when using explicit modifiers.
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem_ci)
        .push_next(&mut drm_mod_ci);

    let image = unsafe {
        raw_device
            .create_image(&image_ci, None)
            .map_err(|e| InteropError::Vulkan(format!("vkCreateImage failed: {e}")))?
    };

    // ── Step 5: allocate + import memory for each DRM object ─────────────
    // NV12 typically uses one object (both planes in one GEM BO), but we
    // handle the general case of multiple objects for robustness.

    let mut plane_memories: Vec<vk::DeviceMemory> = Vec::with_capacity(num_objects);
    let mut owned_fds: Vec<OwnedFd> = Vec::with_capacity(num_objects);

    // Find a memory type index that supports importing DMA-BUF fds.
    let mem_props = device.memory_properties();

    for obj_idx in 0..num_objects {
        let raw_fd = desc.objects[obj_idx].fd;

        // Get memory requirements for this plane (plane index == object index
        // for SEPARATE_LAYERS with one object per plane).
        let plane_aspect = match obj_idx {
            0 => vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
            1 => vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            2 => vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
            _ => vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
        };

        let mut plane_mem_req_info =
            vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(plane_aspect);
        let mut mem_req2 = vk::MemoryRequirements2::default();
        let mem_req_info = vk::ImageMemoryRequirementsInfo2::default()
            .image(image)
            .push_next(&mut plane_mem_req_info);

        unsafe {
            raw_device.get_image_memory_requirements2(&mem_req_info, &mut mem_req2);
        }
        let mem_req = &mem_req2.memory_requirements;

        // Find a suitable memory type that supports DMA-BUF import.
        let mem_type_idx = find_memory_type(
            &mem_props,
            mem_req.memory_type_bits,
            // DMA-BUF memory comes pre-populated from the decoder; we do not
            // need host-visible access.
            vk::MemoryPropertyFlags::empty(),
        )
        .ok_or_else(|| InteropError::Vulkan("no suitable memory type for DMA-BUF import".into()))?;

        // Import the fd (duplicated by the kernel when vkAllocateMemory is
        // called; we keep our copy to close on drop).
        let mut import_fd_info = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(raw_fd);

        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(mem_req.size)
            .memory_type_index(mem_type_idx)
            .push_next(&mut import_fd_info);

        let memory = unsafe {
            raw_device
                .allocate_memory(&alloc_info, None)
                .map_err(|e| InteropError::Vulkan(format!("vkAllocateMemory failed: {e}")))?
        };

        // Transfer fd ownership — close it when we drop the frame.
        // SAFETY: raw_fd is a valid open fd returned by vaExportSurfaceHandle.
        owned_fds.push(unsafe { OwnedFd::from_raw_fd(raw_fd) });
        plane_memories.push(memory);
    }

    // ── Step 6: vkBindImageMemory2 with per-plane binding ─────────────────
    let bind_plane_infos: Vec<vk::BindImagePlaneMemoryInfo> = (0..num_objects)
        .map(|i| {
            let aspect = match i {
                0 => vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                1 => vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
                2 => vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
                _ => vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
            };
            vk::BindImagePlaneMemoryInfo::default().plane_aspect(aspect)
        })
        .collect();

    let bind_infos: Vec<vk::BindImageMemoryInfo> = (0..num_objects)
        .map(|i| {
            vk::BindImageMemoryInfo::default()
                .image(image)
                .memory(plane_memories[i])
                .memory_offset(0)
                .push_next(
                    // SAFETY: bind_plane_infos[i] lives long enough; they
                    // are all allocated above and only consumed by
                    // vkBindImageMemory2 below.  The outer `&mut` is omitted
                    // because the unsafe block already returns `&mut T`.
                    unsafe {
                        let ptr =
                            bind_plane_infos.as_ptr().add(i) as *mut vk::BindImagePlaneMemoryInfo;
                        &mut *ptr
                    },
                )
        })
        .collect();

    unsafe {
        raw_device
            .bind_image_memory2(&bind_infos)
            .map_err(|e| InteropError::Vulkan(format!("vkBindImageMemory2 failed: {e}")))?;
    }

    // Keep only the first memory (single-allocation NV12 is the common case).
    // Phase 1 targets NV12; multi-object support is correctly generalised above
    // but we only expose the primary memory through VulkanFrame for now.
    let primary_memory = plane_memories.remove(0);
    // Any additional plane memories are freed immediately — they are covered by
    // the same GEM BO in the common NV12 single-object layout.
    for extra_mem in plane_memories {
        unsafe { raw_device.free_memory(extra_mem, None) };
    }

    // Keep the primary DMA-BUF fd alive for the frame lifetime.
    let primary_fd = owned_fds
        .into_iter()
        .next()
        .ok_or_else(|| InteropError::VaapiExport("no DMA-BUF fd in export descriptor".into()))?;

    tracing::debug!(
        vk_format = ?vk_format,
        modifier  = format!("0x{drm_modifier:016x}"),
        "DMA-BUF → VkImage import complete"
    );

    Ok(engine_gpu_vulkan::VulkanFrame::new_dma_buf_import(
        raw_device.clone(),
        image,
        primary_memory,
        primary_fd,
        frame.width,
        frame.height,
        vk_format,
    ))
}

// ── Stub for non-Linux / non-feature builds ───────────────────────────────────

#[cfg(not(all(feature = "linux-vaapi-vulkan", target_os = "linux")))]
pub fn import_vaapi_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    let _ = (frame, device);
    Err(InteropError::NotBuilt(
        "linux_vaapi_vulkan requires feature 'linux-vaapi-vulkan' on Linux".into(),
    ))
}

// ── Tier-1 readback arm ─────────────────────────────────────────────────────
// The Tier-1 VA-API→CPU readback (`readback_vaapi_to_cpu`, download seam,
// libva transfer, headless tests) lives in `readback.rs` (docs/14 §4a).
// Tier-0 DMA-BUF import stays here.
mod readback;

pub use readback::readback_vaapi_to_cpu;

// ── Memory type selection ─────────────────────────────────────────────────────

/// Find the first memory type index that satisfies `type_filter` bitmask and
/// includes all of `required_props`.
#[cfg(feature = "linux-vaapi-vulkan")]
fn find_memory_type(
    mem_props: &ash::vk::PhysicalDeviceMemoryProperties,
    type_filter: u32,
    required_props: ash::vk::MemoryPropertyFlags,
) -> Option<u32> {
    for i in 0..mem_props.memory_type_count {
        if (type_filter & (1 << i)) != 0
            && mem_props.memory_types[i as usize]
                .property_flags
                .contains(required_props)
        {
            return Some(i);
        }
    }
    None
}

// ── Tier-0 import gate tests (feature + Linux; headless slice) ───────────────
//
// The Tier-0 import needs a VA driver past these gates, so headless coverage
// is the gate matrix (`drm_fourcc_to_vk_format`, docs/14 §10.3) plus the
// pre-driver rejections (wrong handle, dead fd — no libva call, no hang).
// Everything past the gates stays HW-gated (§10.8 placeholder above).

#[cfg(all(test, target_os = "linux", feature = "linux-vaapi-vulkan"))]
mod tier0_gate_tests {
    use super::*;

    #[test]
    fn fourcc_literals_match_drm() {
        // `drm_fourcc.h`: little-endian ASCII (`NV12` = 0x3231564E).
        assert_eq!(u32::from_le_bytes(*b"NV12"), 0x3231_564E);
        assert_eq!(u32::from_le_bytes(*b"P010"), 0x3031_3050);
    }

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(
            drm_fourcc_to_vk_format(u32::from_le_bytes(*b"NV12")).expect("NV12"),
            ash::vk::Format::G8_B8R8_2PLANE_420_UNORM
        );
        assert_eq!(
            drm_fourcc_to_vk_format(u32::from_le_bytes(*b"P010")).expect("P010"),
            ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        );
        // The two plane formats must differ (else chroma would mis-sample).
        assert_ne!(
            ash::vk::Format::G8_B8R8_2PLANE_420_UNORM,
            ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // Planar triples, packed YUV, swapped chroma, RGB, zero/garbage —
        // none fit the 2-plane import (prober falls through to Tier 1).
        for fourcc in [
            u32::from_le_bytes(*b"YV12"),
            u32::from_le_bytes(*b"I420"),
            u32::from_le_bytes(*b"YUY2"),
            u32::from_le_bytes(*b"NV21"),
            u32::from_le_bytes(*b"ARGB"),
            u32::from_le_bytes(*b"XR30"),
            0,
            0xDEAD_BEEF,
        ] {
            let err = drm_fourcc_to_vk_format(fourcc).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "fourcc 0x{fourcc:08x}: wrong variant: {err}"
            );
        }
    }

    fn sw_frame(w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Software {
                width: 8,
                height: 4,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
    }

    /// Wrong handle kind and dead fd fail before any libva call (no driver,
    /// no hang — the device dangle is safe: both paths return first).
    #[test]
    fn import_rejects_before_driver() {
        // SAFETY: pre-driver rejections return before touching `device`.
        let device: &VulkanDevice =
            unsafe { &*std::ptr::NonNull::<VulkanDevice>::dangling().as_ptr() };
        let err = import_vaapi_to_vulkan(&sw_frame(8, 4), device)
            .err()
            .expect("mismatch must err");
        assert!(
            matches!(err, InteropError::SurfaceTypeMismatch { .. }),
            "wrong variant: {err}"
        );
        let dead = HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 0,
                drm_device_fd: -1,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = import_vaapi_to_vulkan(&dead, device)
            .err()
            .expect("dead fd must err");
        assert!(
            err.to_string().contains("-1"),
            "unexpected error (must name the dead fd): {err}"
        );
    }
}

