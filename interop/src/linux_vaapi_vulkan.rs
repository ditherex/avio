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

use engine_decode::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle};
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
use engine_decode::hw_frame::ColorMetadata;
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
        pub fn vaInitialize(
            dpy: VADisplay,
            major: *mut c_int,
            minor: *mut c_int,
        ) -> i32;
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
            "drm_device_fd is -1; Phase 1 requires a real fd from av_hwdevice_ctx_create"
                .into(),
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

        let mut plane_mem_req_info = vk::ImagePlaneMemoryRequirementsInfo::default()
            .plane_aspect(plane_aspect);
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
        .ok_or_else(|| {
            InteropError::Vulkan("no suitable memory type for DMA-BUF import".into())
        })?;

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
                        let ptr = bind_plane_infos.as_ptr().add(i) as *mut vk::BindImagePlaneMemoryInfo;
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
    let primary_fd = owned_fds.into_iter().next().ok_or_else(|| {
        InteropError::VaapiExport("no DMA-BUF fd in export descriptor".into())
    })?;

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

// ── Tier-1 VAAPI readback arm (docs/14 §4a) ──────────────────────────────────
//
// `readback_vaapi_to_cpu` downloads a VA-API surface to owned CPU bytes
// (`CpuFrame`) for the per-frame Tier-0→Tier-1 fallback in `render_frame`.
// Sequence (mpv oracle `video/out/vo_vaapi.c:258-335`, same shape as
// FFmpeg's `vaapi_transfer_data_from` in `libavutil/hwcontext_vaapi.c`):
//
// 1. `vaSyncSurface` (render thread blocks here — the row's sync story, §8).
// 2. `vaDeriveImage` (preferred); accept only when the derived fourcc is
//    NV12/P010 *and* dims match, else destroy and fall through (mpv `:265-280`).
// 3. Fallback: `vaQueryImageFormats` → `vaCreateImage` (NV12, else P010) →
//    `vaGetImage` (mpv `:281-289` + `va_image_format_from_imgfmt`).
// 4. Gate the final fourcc (NV12/P010 only → `UnsupportedFormat` otherwise).
// 5. `vaMapBuffer` → copy both planes with explicit pitches/offsets →
//    `vaUnmapBuffer` + `vaDestroyImage` *before* returning ("surface released
//    at copy end"). No pool: fresh `Vec`s per call (§5).
//
// Why libva-direct instead of the literal `av_hwframe_transfer_data`: that
// wrapper needs the live source `AVFrame *`, which stays behind decode's
// private `AvFrameGuard` (`decode/src/decoder.rs:155`) — decode/ is read-only
// for this arm, so the live frame is unreachable here. The driver entry
// points (and the derive-vs-get choice) are identical; only the wrapper is
// skipped. If decode/ later exposes the source frame, swapping the download
// body for `av_hwframe_transfer_data` keeps this arm's signature and gates.

// ── VA fourcc gate (pure; all builds, Linux) ───────────────────────────────
//
// `VA_FOURCC_*` values from libva `va/va.h:4397` (`NV12`) and `:4601`
// (`P010`) — stable ABI. Literals are pinned against two independent
// spellings in tests (docs/22 §5 drift-guard pattern).

/// VA image fourcc for 8-bit semi-planar 4:2:0 (`va.h:4397`).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
const VA_FOURCC_NV12: u32 = 0x3231564E;
/// VA image fourcc for 10-bit semi-planar 4:2:0 (`va.h:4601`).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
const VA_FOURCC_P010: u32 = 0x30313050;

/// NV12/P010-only gate over VA image fourccs (§4a "Source format gate").
///
/// Returns the `CpuFrame` pixel format for accepted fourccs; anything else
/// is `InteropError::UnsupportedFormat` so the caller falls through to the
/// next tier (Tier 2 software decode).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn va_fourcc_to_pix_fmt(fourcc: u32) -> Result<i32, InteropError> {
    match fourcc {
        VA_FOURCC_NV12 => Ok(CpuFrame::PIX_FMT_NV12),
        VA_FOURCC_P010 => Ok(CpuFrame::PIX_FMT_P010),
        other => Err(InteropError::UnsupportedFormat(format!(
            "VAAPI readback: unsupported VA image fourcc 0x{other:08x} (v1: NV12/P010 only)"
        ))),
    }
}

/// §5 even-dimension rule, checked before touching the driver (headless).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn validate_readback_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "VAAPI readback: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

// ── Driver handoff + pure assembly (Linux; no libva types) ─────────────────

/// Owned VA image bytes: the HW-gated handoff between the libva download
/// (needs a VA driver) and the pure assembly below.
///
/// `pitches`/`offsets` are the driver's per-plane values (`VAImage`
/// `pitches[0..2]`/`offsets[0..2]`); `data` is a full copy of the mapped
/// buffer taken while mapped, so the image is already unmapped+destroyed
/// when this value exists ("surface released at copy end").
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
#[derive(Debug)]
struct VaImageBytes {
    fourcc: u32,
    width: u32,
    height: u32,
    pitches: [u32; 2],
    offsets: [u32; 2],
    data: Vec<u8>,
}

/// Copy `rows` content rows of `row_bytes` each from `data` at `offset` with
/// source stride `src_stride` into a compact owned buffer (padding dropped).
///
/// All arithmetic is checked and every read is bounds-validated: driver
/// pitches are untrusted input, so overruns report `VaapiExport` instead of
/// panicking or reading out of bounds.
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn extract_plane_rows(
    data: &[u8],
    offset: usize,
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, InteropError> {
    if src_stride < row_bytes {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: plane stride {src_stride} narrower than row content {row_bytes}"
        )));
    }
    let span = src_stride
        .checked_mul(rows)
        .ok_or_else(|| InteropError::VaapiExport("VAAPI readback: stride*rows overflow".into()))?;
    let end = offset
        .checked_add(span)
        .ok_or_else(|| InteropError::VaapiExport("VAAPI readback: plane offset+span overflow".into()))?;
    if end > data.len() {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: plane range [{offset}..{end}) overruns mapped buffer (len {})",
            data.len()
        )));
    }
    let mut out = vec![0u8; row_bytes.checked_mul(rows).ok_or_else(|| {
        InteropError::VaapiExport("VAAPI readback: row_bytes*rows overflow".into())
    })?];
    for y in 0..rows {
        let src = offset + y * src_stride;
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&data[src..src + row_bytes]);
    }
    Ok(out)
}

/// Pure assembly: gate → extract → `CpuFrame::new`.
///
/// Everything here is headless-testable; the only HW-gated input is `img`
/// itself. Strides are compacted to content width (the §5 contract allows any
/// explicit stride; compact minimises fallback-path memory).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn assemble_cpu_frame(
    width: u32,
    height: u32,
    pts_us: i64,
    color: &ColorMetadata,
    img: &VaImageBytes,
) -> Result<CpuFrame, InteropError> {
    // Gate first: a rejected fourcc must never trigger a copy (probed by the
    // `gate_precedes_copy` test with deliberately overrunning offsets).
    let pix_fmt = va_fourcc_to_pix_fmt(img.fourcc)?;
    validate_readback_dims(width, height)?;
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
        InteropError::UnsupportedFormat(format!(
            "VAAPI readback: no byte width for pixel format {pix_fmt}"
        ))
    })?;
    // Derived images must cover the frame (mpv `vo_vaapi.c:271-272` checks
    // equality; cover is the relaxed equivalent for cropped surfaces).
    if img.width < width || img.height < height {
        return Err(InteropError::VaapiExport(format!(
            "VAAPI readback: image {}x{} smaller than frame {width}x{height}",
            img.width, img.height
        )));
    }
    let row_bytes = width as usize * bpp;
    let chroma_rows = height as usize / 2;
    let y = extract_plane_rows(
        &img.data,
        img.offsets[0] as usize,
        img.pitches[0] as usize,
        row_bytes,
        height as usize,
    )?;
    let uv = extract_plane_rows(
        &img.data,
        img.offsets[1] as usize,
        img.pitches[1] as usize,
        row_bytes,
        chroma_rows,
    )?;
    let strides = [row_bytes, row_bytes];
    CpuFrame::new(
        width,
        height,
        pix_fmt,
        [y, uv],
        strides,
        color.clone(),
        pts_us,
    )
    .map_err(|e| InteropError::UnsupportedFormat(e.to_string()))
}

// ── Download source seam (Linux) ────────────────────────────────────────────

/// HW-gated source of `VaImageBytes`: one synchronous download.
///
/// The trait is the headless test seam — `readback_vaapi_with_source` runs
/// the full orchestration (handle check → dims → download → assemble)
/// against scripted mocks, while the real `LibvaDownload` needs a VA driver
/// (feature-gated below). No per-row prober lives here: tier selection stays
/// in `ffi/src/lib.rs` (this module's `AGENTS.md` boundary).
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
trait VaDownload {
    fn download(
        &self,
        surface_id: u32,
        drm_fd: std::os::raw::c_int,
        width: u32,
        height: u32,
    ) -> Result<VaImageBytes, InteropError>;
}

/// Shared orchestration for the real arm and the mock tests.
#[cfg(all(target_os = "linux", any(test, feature = "linux-vaapi-vulkan")))]
fn readback_vaapi_with_source(
    frame: &HwFrame,
    src: &dyn VaDownload,
) -> Result<CpuFrame, InteropError> {
    let (surface_id, drm_fd) = match &frame.handle {
        HwSurfaceHandle::Vaapi {
            surface_id,
            drm_device_fd,
        } => (*surface_id, *drm_device_fd),
        other => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "vaapi".into(),
                got: format!("{other:?}"),
            });
        }
    };
    // Dims are validated before the driver is touched (headless-probed:
    // `seam_skips_driver_on_bad_input` asserts zero driver calls).
    validate_readback_dims(frame.width, frame.height)?;
    let img = src.download(surface_id, drm_fd, frame.width, frame.height)?;
    assemble_cpu_frame(
        frame.width,
        frame.height,
        frame.pts_us,
        &frame.color_metadata,
        &img,
    )
}

/// Tier-1 readback: VA-API surface → owned `CpuFrame` (Linux + feature).
///
/// Runs synchronously on the render thread; the decoder surface is released
/// back to the pool when `frame` drops (the copy above holds no reference).
/// Error contract for the Part-2 call site (`render_frame`):
/// * `SurfaceTypeMismatch` — wrong handle kind (programming error, no retry).
/// * `UnsupportedFormat` — NV12/P010 gate or dims gate (fall to Tier 2).
/// * `VaapiExport`/`Other` — driver/download failure (skip the frame; the
///   existing render-thread once-per-session warning covers observability).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
pub fn readback_vaapi_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    readback_vaapi_with_source(frame, &LibvaDownload)
}

/// Stub for non-Linux / non-feature builds (mirrors the `import_*` stub).
#[cfg(not(all(feature = "linux-vaapi-vulkan", target_os = "linux")))]
pub fn readback_vaapi_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    let _ = frame;
    Err(InteropError::NotBuilt(
        "readback_vaapi_to_cpu requires feature 'linux-vaapi-vulkan' on Linux".into(),
    ))
}

// ── Real libva download (Linux + feature; HW-gated) ─────────────────────────

/// RAII `vaTerminate` for the temporary per-call display (mirrors the Tier-0
/// open-temporary-display shape in `import_vaapi_to_vulkan`).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
struct DisplayGuard(va_ffi::VADisplay);

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
impl Drop for DisplayGuard {
    fn drop(&mut self) {
        unsafe {
            va_ffi::vaTerminate(self.0);
        }
    }
}

/// Real [`VaDownload`]: `vaSyncSurface` → derive (checked) → create+get
/// fallback → map → copy → unmap+destroy, all inside one unsafe scope per
/// FFI call (`#![deny(unsafe_op_in_unsafe_fn)]`).
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
struct LibvaDownload;

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
impl VaDownload for LibvaDownload {
    fn download(
        &self,
        surface_id: u32,
        drm_fd: std::os::raw::c_int,
        width: u32,
        height: u32,
    ) -> Result<VaImageBytes, InteropError> {
        use std::ffi::c_void;

        if drm_fd < 0 {
            return Err(InteropError::Other(
                "drm_device_fd is -1; readback needs a real fd from av_hwdevice_ctx_create".into(),
            ));
        }
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            return Err(InteropError::UnsupportedFormat(format!(
                "VAAPI readback: dimensions {width}x{height} exceed VAImage u16 range"
            )));
        }

        // ── Open a temporary VA display (Tier-0 shape) ──────────────────
        let display = unsafe { va_ffi::vaGetDisplayDRM(drm_fd) };
        if display.is_null() {
            return Err(InteropError::VaapiExport(
                "vaGetDisplayDRM returned NULL".into(),
            ));
        }
        let mut major = 0;
        let mut minor = 0;
        let st = unsafe { va_ffi::vaInitialize(display, &mut major, &mut minor) };
        if st != va_ffi::VA_STATUS_SUCCESS {
            unsafe {
                va_ffi::vaTerminate(display);
            }
            return Err(InteropError::VaapiExport(format!(
                "vaInitialize failed (status={st})"
            )));
        }
        let _display = DisplayGuard(display);

        // ── Sync: the render thread blocks here (§8) ────────────────────
        let st = unsafe { va_ffi::vaSyncSurface(display, surface_id) };
        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaSyncSurface failed (status={st})"
            )));
        }

        // ── Derive (preferred); create+get fallback (mpv `:265-289`) ────
        // SAFETY: `image` is a zeroed all-integer struct; every FFI call
        // below takes a valid pointer and its status is checked.
        let image: va_ffi::VAImage = unsafe {
            let mut image = std::mem::MaybeUninit::<va_ffi::VAImage>::zeroed().assume_init();
            let st = va_ffi::vaDeriveImage(display, surface_id, &mut image);
            let mut derived_ok = false;
            if st == va_ffi::VA_STATUS_SUCCESS {
                // Accept only gated fourccs at matching dims (mpv `:269-279`);
                // anything else is destroyed and falls through to create+get.
                if (image.format.fourcc == VA_FOURCC_NV12
                    || image.format.fourcc == VA_FOURCC_P010)
                    && image.width as u32 == width
                    && image.height as u32 == height
                    && image.num_planes >= 2
                {
                    derived_ok = true;
                } else {
                    va_ffi::vaDestroyImage(display, image.image_id);
                }
            }
            if !derived_ok {
                image = create_get_image(display, surface_id, width, height)?;
            }
            image
        };

        // Gate the final fourcc before mapping (defense in depth: the derive
        // path pre-checked, the create path asked for a gated format).
        if va_fourcc_to_pix_fmt(image.format.fourcc).is_err() {
            unsafe {
                va_ffi::vaDestroyImage(display, image.image_id);
            }
            return Err(InteropError::UnsupportedFormat(format!(
                "VAAPI readback: unsupported VA image fourcc 0x{:08x}",
                image.format.fourcc
            )));
        }
        if image.num_planes < 2 {
            unsafe {
                va_ffi::vaDestroyImage(display, image.image_id);
            }
            return Err(InteropError::VaapiExport(format!(
                "VAAPI readback: image has {} planes, need 2",
                image.num_planes
            )));
        }

        // ── Map → copy → unmap+destroy (surface released at copy end) ───
        // SAFETY: `buf` comes from a live image; `data_size` bounds the
        // mapped range (validated against plane extents before copying).
        let bytes: VaImageBytes = unsafe {
            let mut mapped: *mut c_void = std::ptr::null_mut();
            let st = va_ffi::vaMapBuffer(display, image.buf, &mut mapped);
            if st != va_ffi::VA_STATUS_SUCCESS || mapped.is_null() {
                va_ffi::vaDestroyImage(display, image.image_id);
                return Err(InteropError::VaapiExport(format!(
                    "vaMapBuffer failed (status={st})"
                )));
            }
            let data_size = image.data_size as usize;
            let mapped_bytes =
                std::slice::from_raw_parts(mapped as *const u8, data_size);
            // Validate plane extents against the mapped range *before* the
            // copy: a lying driver must not cause an out-of-bounds read.
            for plane in 0..2 {
                let end = (image.offsets[plane] as usize)
                    .checked_add(
                        (image.pitches[plane] as usize)
                            .checked_mul(if plane == 0 {
                                height as usize
                            } else {
                                height as usize / 2
                            })
                            .ok_or_else(|| {
                                InteropError::VaapiExport(
                                    "VAAPI readback: pitch*rows overflow".into(),
                                )
                            })?,
                    )
                    .ok_or_else(|| {
                        InteropError::VaapiExport(
                            "VAAPI readback: offset+span overflow".into(),
                        )
                    })?;
                if end > data_size {
                    va_ffi::vaUnmapBuffer(display, image.buf);
                    va_ffi::vaDestroyImage(display, image.image_id);
                    return Err(InteropError::VaapiExport(format!(
                        "VAAPI readback: plane {plane} range end {end} exceeds data_size {data_size}"
                    )));
                }
            }
            let owned = mapped_bytes.to_vec();
            va_ffi::vaUnmapBuffer(display, image.buf);
            va_ffi::vaDestroyImage(display, image.image_id);
            VaImageBytes {
                fourcc: image.format.fourcc,
                width: image.width as u32,
                height: image.height as u32,
                pitches: [image.pitches[0], image.pitches[1]],
                offsets: [image.offsets[0], image.offsets[1]],
                data: owned,
            }
        };

        tracing::debug!(
            fourcc = format!("{:08x}", bytes.fourcc),
            width = bytes.width,
            height = bytes.height,
            "VA-API → CPU readback complete"
        );
        Ok(bytes)
    }
}

/// Create+get fallback: enumerate image formats, prefer NV12 then P010
/// (mpv `va_image_format_from_imgfmt`), create at frame dims, `vaGetImage`
/// the full surface. Returns a live image the caller must destroy.
#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
unsafe fn create_get_image(
    display: va_ffi::VADisplay,
    surface_id: u32,
    width: u32,
    height: u32,
) -> Result<va_ffi::VAImage, InteropError> {
    // SAFETY: caller guarantees a live initialised display; every FFI call
    // below takes valid pointers and its status is checked.
    unsafe {
        let max = va_ffi::vaMaxNumImageFormats(display);
        if max <= 0 || max > 1024 {
            return Err(InteropError::VaapiExport(format!(
                "vaMaxNumImageFormats returned {max}"
            )));
        }
        let mut formats = vec![
            std::mem::MaybeUninit::<va_ffi::VAImageFormat>::zeroed().assume_init();
            max as usize
        ];
        let mut count = 0;
        let st = va_ffi::vaQueryImageFormats(display, formats.as_mut_ptr(), &mut count);
        if st != va_ffi::VA_STATUS_SUCCESS || count <= 0 {
            return Err(InteropError::VaapiExport(format!(
                "vaQueryImageFormats failed (status={st}, count={count})"
            )));
        }
        let formats = &formats[..count as usize];
        let mut chosen: Option<va_ffi::VAImageFormat> = None;
        for want in [VA_FOURCC_NV12, VA_FOURCC_P010] {
            if let Some(f) = formats.iter().find(|f| f.fourcc == want) {
                chosen = Some(*f);
                break;
            }
        }
        let mut format = chosen.ok_or_else(|| {
            InteropError::UnsupportedFormat(
                "VAAPI readback: driver offers no NV12/P010 image format".into(),
            )
        })?;

        let mut image = std::mem::MaybeUninit::<va_ffi::VAImage>::zeroed().assume_init();
        let st = va_ffi::vaCreateImage(
            display,
            &mut format,
            width as std::os::raw::c_int,
            height as std::os::raw::c_int,
            &mut image,
        );
        if st != va_ffi::VA_STATUS_SUCCESS {
            return Err(InteropError::VaapiExport(format!(
                "vaCreateImage failed (status={st})"
            )));
        }
        let st = va_ffi::vaGetImage(
            display,
            surface_id,
            0,
            0,
            width as std::os::raw::c_uint,
            height as std::os::raw::c_uint,
            image.image_id,
        );
        if st != va_ffi::VA_STATUS_SUCCESS {
            va_ffi::vaDestroyImage(display, image.image_id);
            return Err(InteropError::VaapiExport(format!(
                "vaGetImage failed (status={st})"
            )));
        }
        Ok(image)
    }
}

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

// ── Tier-1 readback tests (docs/14 §10.1–10.5, headless slice) ─────────────────
//
// Everything here runs without a GPU/driver: param validation, the NV12/P010
// gate matrix, stride math, and scripted driver-outcome sequences through the
// `VaDownload` seam. Real transfer (`LibvaDownload`) needs a VAAPI device and
// is covered by the HW-gated test at the bottom (honestly `#[ignore]`d here).
//
// These tests are Linux-gated (the `Vaapi` handle variant exists only there)
// but feature-free, so they run in the stub suite
// (`cargo test --workspace --no-default-features`) as well as the feature build.

#[cfg(all(test, target_os = "linux"))]
mod readback_tests {
    use super::*;
    use std::cell::Cell;

    /// Fill `len` bytes with position-dependent content (`(i*7+1)%256`), the
    /// same readable pattern decode's `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    /// Synthetic downloaded image: 8x4 NV12 with padded pitches
    /// (stride 12 > content 8), chroma plane offset past luma + 4 pad bytes.
    fn mock_nv12_image() -> VaImageBytes {
        let stride = 12usize;
        let mut data = vec![0u8; stride * 4 + 4 + stride * 2];
        let luma = patterned(stride * 4);
        let chroma = patterned(stride * 2);
        data[0..stride * 4].copy_from_slice(&luma);
        let coff = stride * 4 + 4;
        data[coff..coff + stride * 2].copy_from_slice(&chroma);
        VaImageBytes {
            fourcc: VA_FOURCC_NV12,
            width: 8,
            height: 4,
            pitches: [stride as u32, stride as u32],
            offsets: [0, coff as u32],
            data,
        }
    }

    // ── Fourcc literals (docs/22 §5 drift-guard pattern: pin both spellings) ──

    #[test]
    fn fourcc_literals_match_ascii_and_header() {
        assert_eq!(VA_FOURCC_NV12, u32::from_le_bytes(*b"NV12"));
        assert_eq!(VA_FOURCC_P010, u32::from_le_bytes(*b"P010"));
        // libva va.h values (checked into the test so a header bump is loud).
        assert_eq!(VA_FOURCC_NV12, 0x3231564E);
        assert_eq!(VA_FOURCC_P010, 0x30313050);
    }

    // ── Gate matrix (§10.3) ──

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(
            va_fourcc_to_pix_fmt(VA_FOURCC_NV12).expect("NV12 gated"),
            CpuFrame::PIX_FMT_NV12
        );
        assert_eq!(
            va_fourcc_to_pix_fmt(VA_FOURCC_P010).expect("P010 gated"),
            CpuFrame::PIX_FMT_P010
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // YV12/I420 (planar triple), YUY2 (packed), NV21 (swapped chroma),
        // ARGB/xRGB (RGB), P016 (16-bit variant, not v1), zero/garbage.
        for fourcc in [
            u32::from_le_bytes(*b"YV12"),
            u32::from_le_bytes(*b"I420"),
            u32::from_le_bytes(*b"YUY2"),
            u32::from_le_bytes(*b"NV21"),
            u32::from_le_bytes(*b"ARGB"),
            u32::from_le_bytes(*b"XR30"),
            u32::from_le_bytes(*b"P016"),
            0,
            0xDEAD_BEEF,
        ] {
            let err = va_fourcc_to_pix_fmt(fourcc).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "fourcc 0x{fourcc:08x}: wrong variant: {err}"
            );
            assert!(err.to_string().contains("unsupported"), "msg: {err}");
        }
    }

    // ── Dimension validation (§10.1) ──

    #[test]
    fn dims_validation() {
        assert!(validate_readback_dims(1920, 1080).is_ok());
        assert!(validate_readback_dims(3840, 2160).is_ok());
        assert!(validate_readback_dims(2, 2).is_ok());
        for (w, h) in [(0, 1080), (1920, 0), (0, 0), (1920, 1081), (1921, 1080), (7, 5)] {
            let err = validate_readback_dims(w, h).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "{w}x{h}: wrong variant: {err}"
            );
        }
    }

    // ── Stride math (§10.1: stride-independent row extraction) ──

    #[test]
    fn extract_rows_padded_nv12() {
        // Mapped buffer: luma stride 12 (content 8), 4 pad bytes, chroma.
        let stride = 12usize;
        let mut data = vec![0u8; stride * 4 + 4 + stride * 2];
        data[0..stride * 4].copy_from_slice(&patterned(stride * 4));
        let coff = stride * 4 + 4;
        data[coff..coff + stride * 2].copy_from_slice(&patterned(stride * 2));
        let y = extract_plane_rows(&data, 0, stride, 8, 4).expect("luma extract");
        assert_eq!(y.len(), 32);
        assert_eq!(&y[0..8], &patterned(stride * 4)[0..8]);
        assert_eq!(&y[24..32], &patterned(stride * 4)[36..44]);
        let uv = extract_plane_rows(&data, coff, stride, 8, 2).expect("chroma extract");
        assert_eq!(uv.len(), 16);
        assert_eq!(&uv[8..16], &patterned(stride * 2)[12..20]);
    }

    #[test]
    fn extract_rows_p010_widths() {
        // 8-wide P010: content row = 16 bytes, driver stride 24.
        let data = patterned(24 * 6);
        let y = extract_plane_rows(&data, 0, 24, 16, 4).expect("luma");
        assert_eq!(y.len(), 64);
        assert_eq!(&y[16..32], &data[24..40]);
        let uv = extract_plane_rows(&data, 24 * 4, 24, 16, 2).expect("chroma");
        assert_eq!(uv.len(), 32);
    }

    #[test]
    fn extract_rows_rejects_overruns() {
        let data = patterned(64);
        // Stride narrower than content.
        assert!(extract_plane_rows(&data, 0, 4, 8, 4).is_err());
        // Offset outside the buffer.
        assert!(extract_plane_rows(&data, 100, 8, 8, 1).is_err());
        // Rows run past the end.
        assert!(extract_plane_rows(&data, 0, 8, 8, 100).is_err());
        // Offset+span overflow (must error, never panic/wrap).
        assert!(extract_plane_rows(&data, usize::MAX - 4, 8, 8, 1).is_err());
        // Stride*rows overflow.
        assert!(extract_plane_rows(&data, 0, usize::MAX / 2 + 1, 8, 3).is_err());
        // Zero rows is a well-defined empty copy.
        assert_eq!(
            extract_plane_rows(&data, 0, 8, 8, 0).expect("empty"),
            Vec::<u8>::new()
        );
    }

    // ── Pure assembly (§10.1: layout math end to end) ──

    #[test]
    fn assemble_nv12_mock() {
        let img = mock_nv12_image();
        let color = ColorMetadata {
            color_primaries: 1,
            ..ColorMetadata::default()
        };
        let cpu = assemble_cpu_frame(8, 4, 4321, &color, &img).expect("assemble");
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [8, 8]); // compacted to content width
        assert_eq!(cpu.pts_us, 4321);
        assert_eq!(cpu.color_metadata.color_primaries, 1);
        assert_eq!(cpu.planes[0].len(), 32);
        assert_eq!(cpu.planes[1].len(), 16);
        // Content survived the padded-stride copy exactly.
        assert_eq!(&cpu.planes[0][0..8], &patterned(12 * 4)[0..8]);
        assert_eq!(cpu.row(0, 3).expect("row").len(), 8);
        assert_eq!(cpu.row(1, 1).expect("crow").len(), 8);
    }

    #[test]
    fn assemble_p010_mock() {
        // 8x4 P010, stride 24, content 16.
        let stride = 24usize;
        let data = patterned(stride * 6);
        let img = VaImageBytes {
            fourcc: VA_FOURCC_P010,
            width: 8,
            height: 4,
            pitches: [stride as u32, stride as u32],
            offsets: [0, (stride * 4) as u32],
            data,
        };
        let cpu =
            assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img).expect("assemble");
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        assert_eq!(cpu.strides, [16, 16]);
        assert_eq!(cpu.planes[0].len(), 64);
        assert_eq!(cpu.planes[1].len(), 32);
        assert_eq!(cpu.row(0, 0).expect("row").len(), 16);
    }

    #[test]
    fn gate_precedes_copy() {
        // Overrunning offsets would fail the copy — but the fourcc gate must
        // fire first (proves gate-before-map ordering for the real arm).
        let img = VaImageBytes {
            fourcc: u32::from_le_bytes(*b"YV12"),
            width: 8,
            height: 4,
            pitches: [8, 8],
            offsets: [usize::MAX as u32, 0],
            data: vec![0u8; 64],
        };
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img)
            .expect_err("gate must fire");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn assemble_rejects_small_image() {
        let mut img = mock_nv12_image();
        img.width = 4; // driver image smaller than the frame
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img)
            .expect_err("must reject");
        assert!(matches!(err, InteropError::VaapiExport(_)), "msg: {err}");
    }

    // ── Seam sequences: scripted driver outcomes (§10.4 analog) ──

    /// Scripted [`VaDownload`]: records calls, replays one outcome.
    struct MockDownload {
        calls: Cell<usize>,
        last_fd: Cell<std::os::raw::c_int>,
        outcome: Result<VaImageBytes, String>,
    }

    impl MockDownload {
        fn ok() -> Self {
            Self {
                calls: Cell::new(0),
                last_fd: Cell::new(-999),
                outcome: Ok(mock_nv12_image()),
            }
        }

        fn failing(msg: &str) -> Self {
            Self {
                calls: Cell::new(0),
                last_fd: Cell::new(-999),
                outcome: Err(msg.into()),
            }
        }
    }

    impl VaDownload for MockDownload {
        fn download(
            &self,
            _surface: u32,
            drm_fd: std::os::raw::c_int,
            _w: u32,
            _h: u32,
        ) -> Result<VaImageBytes, InteropError> {
            self.calls.set(self.calls.get() + 1);
            self.last_fd.set(drm_fd);
            match &self.outcome {
                Ok(img) => Ok(VaImageBytes {
                    fourcc: img.fourcc,
                    width: img.width,
                    height: img.height,
                    pitches: img.pitches,
                    offsets: img.offsets,
                    data: img.data.clone(),
                }),
                Err(msg) => Err(InteropError::VaapiExport(msg.clone())),
            }
        }
    }

    fn vaapi_frame(w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 7,
                drm_device_fd: 11,
            },
            9000,
            0,
            w,
            h,
            3,
            ColorMetadata::default(),
        )
    }

    #[test]
    fn seam_success_passthrough() {
        let mock = MockDownload::ok();
        let cpu = readback_vaapi_with_source(&vaapi_frame(8, 4), &mock).expect("readback");
        assert_eq!(mock.calls.get(), 1);
        assert_eq!(mock.last_fd.get(), 11); // fd forwarded to the driver
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 9000);
    }

    #[test]
    fn seam_propagates_driver_failure() {
        let mock = MockDownload::failing("vaSyncSurface failed (status=-1)");
        let err = readback_vaapi_with_source(&vaapi_frame(8, 4), &mock)
            .expect_err("must propagate");
        assert_eq!(mock.calls.get(), 1);
        assert!(
            matches!(err, InteropError::VaapiExport(_)),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("vaSyncSurface"), "msg: {err}");
    }

    // ── Stub entry contracts (no feature: nothing linked) ──

    /// Without the feature both entries report `NotBuilt` before touching
    /// anything (mirrors the NVDEC stub test; the device dangle is safe —
    /// stubs return before dereferencing it).
    #[cfg(not(feature = "linux-vaapi-vulkan"))]
    #[test]
    fn stub_entries_report_not_built() {
        let frame = vaapi_frame(8, 4);
        // SAFETY: stubs return `NotBuilt` before touching `device`.
        let device: &VulkanDevice =
            unsafe { &*std::ptr::NonNull::<VulkanDevice>::dangling().as_ptr() };
        assert!(matches!(
            import_vaapi_to_vulkan(&frame, device)
                .err()
                .expect("stub must err"),
            InteropError::NotBuilt(_)
        ));
        assert!(matches!(
            readback_vaapi_to_cpu(&frame).expect_err("stub"),
            InteropError::NotBuilt(_)
        ));
    }

    #[test]
    fn seam_skips_driver_on_bad_input() {
        let mock = MockDownload::ok();
        // Wrong handle kind: mismatch before any driver call.
        let sw = HwFrame::new(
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
            ColorMetadata::default(),
        );
        let err = readback_vaapi_with_source(&sw, &mock).expect_err("mismatch");
        assert!(
            matches!(err, InteropError::SurfaceTypeMismatch { .. }),
            "wrong variant: {err}"
        );
        // Odd height: dims gate before any driver call.
        let odd = vaapi_frame(8, 5);
        let err = readback_vaapi_with_source(&odd, &mock).expect_err("odd height");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
        assert_eq!(mock.calls.get(), 0, "driver must not be touched");
    }

    // ── HW-gated squared-away items (need a real VAAPI device) ──

    /// Real transfer needs HW: a VA driver, a DRM render node, and a decoded
    /// VAAPI surface. This VM has none (`/dev/dri` absent, no GPU), so the
    /// honest coverage here is graceful failure, not pixels.
    ///
    /// Box/HW needs for the full §10.8 case: Intel/AMD iGPU or dGPU with a
    /// VAAPI driver, `/dev/dri/renderD128`, H.264 clip; run with
    /// `cargo test -p engine-interop --features linux-vaapi-vulkan
    /// -- --ignored` on that box.
    #[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
    #[test]
    fn real_download_rejects_dead_fd_without_hanging() {
        // fd -1 is rejected before any libva call (no driver, no hang).
        let frame = HwFrame::new(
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
        let err = readback_vaapi_to_cpu(&frame).expect_err("dead fd must fail");
        assert!(
            err.to_string().contains("-1"),
            "unexpected error (must name the dead fd): {err}"
        );
    }

    /// Full §10.8 pixel-compare (Tier-1 vs Tier-0 frame): HW-gated, ignored
    /// here. Kept as a named placeholder so the acceptance case is not lost.
    #[test]
    #[ignore = "needs VAAPI device + decoded surface (real HW, docs/14 §10.8)"]
    fn hw_pixel_compare_vs_zero_copy() {
        // On the HW box: decode H.264 via VAAPI → readback_vaapi_to_cpu →
        // upload → pixel-compare vs the DMA-BUF import frame (8-bit rounding
        // tolerance, not bit-exact); assert frame time < 2x Tier-0 median.
    }

    /// `VAImage` layout drift guard (docs/22 §5 pattern): the repr must match
    /// `va/va.h:4706-4746` exactly (u16 dims included).
    #[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
    #[test]
    fn va_image_layout_matches_header() {
        use super::va_ffi::{VAImage, VAImageFormat};
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<VAImageFormat>(), 48);
        assert_eq!(size_of::<VAImage>(), 120);
        assert_eq!(offset_of!(VAImage, image_id), 0);
        assert_eq!(offset_of!(VAImage, format), 4);
        assert_eq!(offset_of!(VAImage, buf), 52);
        assert_eq!(offset_of!(VAImage, width), 56);
        assert_eq!(offset_of!(VAImage, height), 58);
        assert_eq!(offset_of!(VAImage, data_size), 60);
        assert_eq!(offset_of!(VAImage, num_planes), 64);
        assert_eq!(offset_of!(VAImage, pitches), 68);
        assert_eq!(offset_of!(VAImage, offsets), 80);
    }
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
