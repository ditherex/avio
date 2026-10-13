//! A processed video frame as a `VkImage` — the zero-copy output handed to the
//! UI compositor via the C ABI.
//!
//! A `VulkanFrame` is produced by the interop layer (`engine-interop`) after
//! importing a decoder surface (e.g. VAAPI DMA-BUF) into Vulkan.  The
//! engine-ffi crate wraps it in an opaque `EngineFrame` and hands the
//! `VkImage` handle to the consumer.

use engine_decode::hw_frame::CpuFrame;

use crate::{GpuVulkanError, VulkanDevice};

/// `VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` — NV12 2-plane YUV.
///
/// Same value as `engine_render::VK_FORMAT_NV12_2PLANE_420` so staged frames
/// sample identically to Tier-0 imports and libplacebo uploads.
const VK_FORMAT_NV12_2PLANE_420: u32 = 1000156003;
/// `VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` — P010 2-plane YUV
/// (same Tier-0-sharing rationale as above).
const VK_FORMAT_P010_2PLANE_420: u32 = 1000156013;

#[cfg(feature = "vulkan")]
const _: () = {
    assert!(VK_FORMAT_NV12_2PLANE_420 == ash::vk::Format::G8_B8R8_2PLANE_420_UNORM.as_raw() as u32);
    assert!(
        VK_FORMAT_P010_2PLANE_420
            == ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16.as_raw() as u32
    );
};

/// Vulkan 2-plane format for a [`CpuFrame`] pixel format, or `None` when the
/// format is outside the v1 allowlist (NV12/P010 only — the D3D
/// `upload_dxgi_format` gate, same fall-through-to-Tier-2 contract).
fn upload_vk_format(pix_fmt: i32) -> Option<u32> {
    if pix_fmt == CpuFrame::PIX_FMT_NV12 {
        return Some(VK_FORMAT_NV12_2PLANE_420);
    }
    if pix_fmt == CpuFrame::PIX_FMT_P010 {
        return Some(VK_FORMAT_P010_2PLANE_420);
    }
    None
}

/// Even, nonzero dimensions (4:2:0 chroma is half width *and* height).
fn upload_dims_gate(width: u32, height: u32) -> Result<(), GpuVulkanError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(GpuVulkanError::UnsupportedFormat(format!(
            "cpu upload given invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

/// Compact a [`CpuFrame`] (which may carry driver/readback stride padding)
/// into one contiguous buffer at compact pitch `width * bpp`: luma rows then
/// chroma rows. Mirrors `gpu-d3d` `compact_upload_buffer`.
///
/// Returns the bytes plus the compact row pitch. Rejects short strides /
/// short buffers the same way `render`'s `software_upload_plan` does, so a
/// malformed frame never allocates.
fn compact_upload_buffer(cpu: &CpuFrame) -> Result<(Vec<u8>, usize), GpuVulkanError> {
    let bpp = CpuFrame::bytes_per_pixel(cpu.pix_fmt).ok_or_else(|| {
        GpuVulkanError::UnsupportedFormat(format!(
            "cpu upload (v1: NV12/P010 only, got pix_fmt {})",
            cpu.pix_fmt
        ))
    })?;
    upload_dims_gate(cpu.width, cpu.height)?;
    let row_bytes = cpu.width as usize * bpp;
    let mut out =
        Vec::with_capacity(row_bytes * cpu.height as usize + row_bytes * cpu.height as usize / 2);
    for plane in 0..2 {
        if cpu.strides[plane] < row_bytes {
            return Err(GpuVulkanError::UnsupportedFormat(format!(
                "cpu upload: plane {plane} stride {} < row width {row_bytes}",
                cpu.strides[plane]
            )));
        }
        let rows = CpuFrame::plane_height(cpu.height, plane).ok_or_else(|| {
            GpuVulkanError::UnsupportedFormat(format!("cpu upload: bad plane index {plane}"))
        })? as usize;
        if cpu.planes[plane].len() < cpu.strides[plane] * rows {
            return Err(GpuVulkanError::UnsupportedFormat(format!(
                "cpu upload: plane {plane} buffer shorter than stride {0} x height {rows}",
                cpu.strides[plane]
            )));
        }
        for y in 0..rows {
            // `row` is exactly `width * bpp` content bytes (padding excluded).
            let row = cpu.row(plane, y as u32).ok_or_else(|| {
                GpuVulkanError::UnsupportedFormat(format!(
                    "cpu upload: plane {plane} row {y} out of range"
                ))
            })?;
            debug_assert_eq!(row.len(), row_bytes);
            out.extend_from_slice(row);
        }
    }
    Ok((out, row_bytes))
}

/// Validated upload inputs: Vulkan format + compact bytes + compact pitch.
///
/// Shared by the real upload and the stub (which validates first so
/// malformed frames report [`GpuVulkanError::UnsupportedFormat`] on every
/// config — the render `stub_upload_validates_before_notbuilt` pattern).
fn upload_plan(cpu: &CpuFrame) -> Result<(u32, Vec<u8>, usize), GpuVulkanError> {
    let vk_format = upload_vk_format(cpu.pix_fmt).ok_or_else(|| {
        GpuVulkanError::UnsupportedFormat(format!(
            "cpu upload (v1: NV12/P010 only, got pix_fmt {})",
            cpu.pix_fmt
        ))
    })?;
    upload_dims_gate(cpu.width, cpu.height)?;
    let (bytes, row_pitch) = compact_upload_buffer(cpu)?;
    Ok((vk_format, bytes, row_pitch))
}

/// A GPU-side frame backed by a `VkImage`.
///
/// In a Vulkan build the fields hold live `ash` handles.  In a non-Vulkan
/// build the struct is a zero-sized placeholder.
pub struct VulkanFrame {
    #[cfg(feature = "vulkan")]
    pub(crate) inner: VulkanFrameInner,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `VkFormat` value.
    pub format: u32,
}

#[cfg(feature = "vulkan")]
pub(crate) struct VulkanFrameInner {
    /// Borrowed reference to the logical device (needed for cleanup).
    pub device: ash::Device,
    /// The imported image handle. Consumers receive this through `engine_frame_native_handle`.
    pub image: ash::vk::Image,
    /// Device memory bound to `image` via `VkImportMemoryFdInfoKHR`.
    /// None when the frame is backed by a swapchain image (not owned by us).
    pub memory: Option<ash::vk::DeviceMemory>,
    /// The DMA-BUF file descriptor that backs the memory (Linux).
    ///
    /// We **close** this fd when the frame is dropped: once the Vulkan memory
    /// object is created with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT`
    /// the kernel increments the reference count on the underlying GEM BO, so
    /// our fd is no longer needed.
    #[cfg(unix)]
    pub dma_buf_fd: Option<std::os::unix::io::OwnedFd>,
    /// The NT handle that backs the memory (Windows).
    ///
    /// Used with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT_KHR` /
    /// `VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_BIT_KHR`. Closed on drop once the
    /// Vulkan memory object owns the backing allocation.
    #[cfg(windows)]
    pub win32_handle: Option<std::os::windows::io::OwnedHandle>,
    /// Image layout at the time the frame is handed to the consumer.
    pub layout: ash::vk::ImageLayout,
    /// Semaphore the consumer must wait on before sampling.
    /// `None` = no synchronisation needed (frame is already in final layout).
    pub wait_semaphore: Option<ash::vk::Semaphore>,
    /// Semaphore the consumer must signal when compositing is done.
    /// `None` = engine does not need notification.
    pub signal_semaphore: Option<ash::vk::Semaphore>,
}

impl VulkanFrame {
    /// Construct a `VulkanFrame` from an external-memory import.
    ///
    /// Called by the `engine-interop` crate after a successful
    /// `vkBindImageMemory2` import sequence. On Linux the handle is a DMA-BUF
    /// file descriptor; on Windows it is an NT handle (the D3D11VA/Vulkan
    /// interop path).
    #[cfg(feature = "vulkan")]
    pub fn new_dma_buf_import(
        device: ash::Device,
        image: ash::vk::Image,
        memory: ash::vk::DeviceMemory,
        #[cfg(unix)] handle: std::os::unix::io::OwnedFd,
        #[cfg(windows)] handle: std::os::windows::io::OwnedHandle,
        width: u32,
        height: u32,
        format: ash::vk::Format,
    ) -> Self {
        Self {
            inner: VulkanFrameInner {
                device,
                image,
                memory: Some(memory),
                #[cfg(unix)]
                dma_buf_fd: Some(handle),
                #[cfg(windows)]
                win32_handle: Some(handle),
                layout: ash::vk::ImageLayout::UNDEFINED,
                wait_semaphore: None,
                signal_semaphore: None,
            },
            width,
            height,
            format: format.as_raw() as u32,
        }
    }

    /// Raw `VkImage` handle (as a `u64` non-dispatchable handle).
    ///
    /// This is the value the consumer receives through `engine_frame_native_handle`.
    #[cfg(feature = "vulkan")]
    pub fn vk_image_handle(&self) -> u64 {
        use ash::vk::Handle;
        self.inner.image.as_raw()
    }

    /// Typed `ash::vk::Image` handle — used internally by the presenter's blit path.
    #[cfg(feature = "vulkan")]
    pub fn vk_image(&self) -> ash::vk::Image {
        self.inner.image
    }

    /// `VkImageLayout` for the image when handed to the consumer.
    #[cfg(feature = "vulkan")]
    pub fn layout(&self) -> ash::vk::ImageLayout {
        self.inner.layout
    }

    /// The semaphore the consumer must wait on, if any.
    #[cfg(feature = "vulkan")]
    pub fn wait_semaphore(&self) -> Option<ash::vk::Semaphore> {
        self.inner.wait_semaphore
    }

    /// Placeholder constructor used when the `vulkan` feature is not enabled.
    #[cfg(not(feature = "vulkan"))]
    pub fn new_stub() -> Self {
        Self {
            width: 0,
            height: 0,
            format: 0,
        }
    }

    /// Tier-2/SW re-upload: [`CpuFrame`] bytes → owned `OPTIMAL`-tiling
    /// `VkImage` via a host-visible staging buffer (feature `vulkan` only).
    ///
    /// Mirrors `gpu-d3d` `D3dFrame::upload_cpu_frame` (gate → compact →
    /// device texture → upload → same sampling contract): the image is
    /// `SAMPLED | TRANSFER_DST | TRANSFER_SRC`, 2-plane NV12/P010, and ends
    /// in `TRANSFER_SRC_OPTIMAL` — the exact usage + layout of a Tier-0
    /// DMA-BUF import (`interop/src/linux_vaapi_vulkan.rs`), so the present
    /// tail samples staged and imported frames identically. No pool: one
    /// image + one transient staging buffer per call (docs/14 §5: ~3 MB at
    /// 1080p NV12 is acceptable for a fallback path), bounded by the same
    /// evict-oldest output queue that bounds native frames.
    ///
    /// Runs synchronously under a fence wait on the graphics queue (the
    /// `UpdateSubresource` analogue — queue-synchronous, no fence object
    /// escapes, no new thread). Every failure is fail-closed; partial
    /// allocations are torn down before returning.
    ///
    /// Box-gated: needs a live Vulkan device. Multi-planar
    /// `vkCmdCopyBufferToImage` plane-aspect regions and the
    /// `TRANSFER_SRC_OPTIMAL` end state want a validation-layer run
    /// (Steps 3–4 gate), not header inference.
    #[cfg(feature = "vulkan")]
    pub fn upload_cpu_frame(device: &VulkanDevice, cpu: &CpuFrame) -> Result<Self, GpuVulkanError> {
        use ash::vk;

        let (vk_format_raw, bytes, row_pitch) = upload_plan(cpu)?;

        let d = device.raw();

        // ── Image (no external memory — plain device-local allocation) ──
        let image_ci = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::from_raw(vk_format_raw as i32))
            .extent(vk::Extent3D {
                width: cpu.width,
                height: cpu.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::TRANSFER_SRC,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: fully initialised create-info; no pNext chain.
        let image = unsafe {
            d.create_image(&image_ci, None).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkCreateImage: {e}"))
            })?
        };
        // Guard tears down partial allocations on every error path below.
        let mut guard = UploadGuard {
            device: d,
            image: Some(image),
            memory: None,
            staging_buffer: None,
            staging_memory: None,
            pool: None,
            fence: None,
        };

        let mem_req = unsafe { d.get_image_memory_requirements(image) };
        let mem_type = find_memory_type(
            &device.memory_properties(),
            mem_req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .ok_or_else(|| {
            GpuVulkanError::Allocation("cpu upload: no DEVICE_LOCAL memory type".into())
        })?;
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(mem_req.size)
            .memory_type_index(mem_type);
        // SAFETY: size/type from live requirements query.
        let memory = unsafe {
            d.allocate_memory(&alloc_info, None).map_err(|e| {
                GpuVulkanError::Allocation(format!("cpu upload vkAllocateMemory: {e}"))
            })?
        };
        guard.memory = Some(memory);
        // SAFETY: fresh image + fresh allocation, offset 0.
        unsafe {
            d.bind_image_memory(image, memory, 0).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkBindImageMemory: {e}"))
            })?;
        }

        // ── Staging buffer (host-visible, holds the compact bytes) ──────
        let buf_ci = vk::BufferCreateInfo::default()
            .size(bytes.len() as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: fully initialised create-info.
        let staging = unsafe {
            d.create_buffer(&buf_ci, None).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload staging vkCreateBuffer: {e}"))
            })?
        };
        guard.staging_buffer = Some(staging);
        let buf_req = unsafe { d.get_buffer_memory_requirements(staging) };
        let buf_type = find_memory_type(
            &device.memory_properties(),
            buf_req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or_else(|| {
            GpuVulkanError::Allocation("cpu upload: no HOST_VISIBLE memory type".into())
        })?;
        let buf_alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(buf_req.size)
            .memory_type_index(buf_type);
        // SAFETY: size/type from live requirements query.
        let staging_mem = unsafe {
            d.allocate_memory(&buf_alloc, None).map_err(|e| {
                GpuVulkanError::Allocation(format!("cpu upload staging vkAllocateMemory: {e}"))
            })?
        };
        guard.staging_memory = Some(staging_mem);
        // SAFETY: fresh buffer + fresh allocation, offset 0.
        unsafe {
            d.bind_buffer_memory(staging, staging_mem, 0).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload staging vkBindBufferMemory: {e}"))
            })?;
            let dst = d
                .map_memory(
                    staging_mem,
                    0,
                    bytes.len() as u64,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|e| GpuVulkanError::DeviceCreate(format!("cpu upload vkMapMemory: {e}")))?
                as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            d.unmap_memory(staging_mem);
        }

        // ── Transient one-shot copy (graphics queue, fence-waited) ──────
        // No cached pool (D3D no-pool choice): created and destroyed here so
        // no device state outlives the call except the returned frame.
        let pool_ci = vk::CommandPoolCreateInfo::default()
            .queue_family_index(device.graphics_queue_family())
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: queue family index comes from the live device.
        let pool = unsafe {
            d.create_command_pool(&pool_ci, None).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkCreateCommandPool: {e}"))
            })?
        };
        guard.pool = Some(pool);
        let cmd_alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: pool just created on the same device.
        let cmd = unsafe {
            d.allocate_command_buffers(&cmd_alloc).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkAllocateCommandBuffers: {e}"))
            })?
        }[0];
        let fence = unsafe {
            d.create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| {
                    GpuVulkanError::DeviceCreate(format!("cpu upload vkCreateFence: {e}"))
                })?
        };
        guard.fence = Some(fence);

        let chroma_offset = row_pitch as u64 * cpu.height as u64;
        let chroma_height = cpu.height / 2;
        let regions = [
            vk::BufferImageCopy::default()
                .buffer_offset(0)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::PLANE_0,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width: cpu.width,
                    height: cpu.height,
                    depth: 1,
                }),
            vk::BufferImageCopy::default()
                .buffer_offset(chroma_offset)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::PLANE_1,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width: cpu.width,
                    height: chroma_height,
                    depth: 1,
                }),
        ];
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        // SAFETY: one-shot cmd on a live pool; image/buffer just created.
        unsafe {
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkBeginCommandBuffer: {e}"))
            })?;
            // UNDEFINED → TRANSFER_DST_OPTIMAL.
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(range)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)],
            );
            d.cmd_copy_buffer_to_image(
                cmd,
                staging,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &regions,
            );
            // TRANSFER_DST_OPTIMAL → TRANSFER_SRC_OPTIMAL (Tier-0 end state).
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(range)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
            );
            d.end_command_buffer(cmd).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkEndCommandBuffer: {e}"))
            })?;
            let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
            d.queue_submit(device.graphics_queue(), &[submit], fence)
                .map_err(|e| {
                    GpuVulkanError::DeviceCreate(format!("cpu upload vkQueueSubmit: {e}"))
                })?;
            d.wait_for_fences(&[fence], true, u64::MAX).map_err(|e| {
                GpuVulkanError::DeviceCreate(format!("cpu upload vkWaitForFences: {e}"))
            })?;
        }

        // Success: disarm the image/memory guard (they move into the frame);
        // staging + pool + fence teardown is synchronous-safe post-fence.
        guard.image = None;
        guard.memory = None;
        std::mem::forget(guard);
        // SAFETY: fence-waited above; nothing references staging anymore.
        unsafe {
            d.destroy_fence(fence, None);
            d.destroy_buffer(staging, None);
            d.free_memory(staging_mem, None);
            d.destroy_command_pool(pool, None);
        }

        Ok(Self {
            inner: VulkanFrameInner {
                device: d.clone(),
                image,
                memory: Some(memory),
                #[cfg(unix)]
                dma_buf_fd: None,
                #[cfg(windows)]
                win32_handle: None,
                layout: ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                wait_semaphore: None,
                signal_semaphore: None,
            },
            width: cpu.width,
            height: cpu.height,
            format: vk_format_raw,
        })
    }

    /// Stub `upload_cpu_frame` for non-`vulkan` builds: same name and
    /// signature so callers target one API on every config. Validates first
    /// (malformed frames report `UnsupportedFormat`); well-formed frames
    /// report "not built" (the D3D stub + render `stub_upload_validates`
    /// pattern).
    #[cfg(not(feature = "vulkan"))]
    pub fn upload_cpu_frame(
        _device: &VulkanDevice,
        cpu: &CpuFrame,
    ) -> Result<Self, GpuVulkanError> {
        let _ = upload_plan(cpu)?;
        Err(GpuVulkanError::NotBuilt)
    }
}

/// Partial-allocation teardown for [`VulkanFrame::upload_cpu_frame`]:
/// every live handle is destroyed/freed on drop; disarm (set `None`) or
/// `mem::forget` the guard once ownership moves into the returned frame.
#[cfg(feature = "vulkan")]
struct UploadGuard<'a> {
    device: &'a ash::Device,
    image: Option<ash::vk::Image>,
    memory: Option<ash::vk::DeviceMemory>,
    staging_buffer: Option<ash::vk::Buffer>,
    staging_memory: Option<ash::vk::DeviceMemory>,
    pool: Option<ash::vk::CommandPool>,
    fence: Option<ash::vk::Fence>,
}

#[cfg(feature = "vulkan")]
impl Drop for UploadGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: every handle here was created on `device` by the upload
        // and is live exactly when its Option is `Some`.
        unsafe {
            if let Some(fence) = self.fence.take() {
                self.device.destroy_fence(fence, None);
            }
            if let Some(pool) = self.pool.take() {
                self.device.destroy_command_pool(pool, None);
            }
            if let Some(buf) = self.staging_buffer.take() {
                self.device.destroy_buffer(buf, None);
            }
            if let Some(mem) = self.staging_memory.take() {
                self.device.free_memory(mem, None);
            }
            if let Some(mem) = self.memory.take() {
                self.device.free_memory(mem, None);
            }
            if let Some(image) = self.image.take() {
                self.device.destroy_image(image, None);
            }
        }
    }
}

/// First memory-type index satisfying `type_bits` with all of `props`, or
/// `None` (same bit-scan the VAAPI import uses for DMA-BUF types).
#[cfg(feature = "vulkan")]
fn find_memory_type(
    mem_props: &ash::vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    props: ash::vk::MemoryPropertyFlags,
) -> Option<u32> {
    for i in 0..mem_props.memory_type_count {
        if type_bits & (1 << i) != 0
            && mem_props.memory_types[i as usize]
                .property_flags
                .contains(props)
        {
            return Some(i);
        }
    }
    None
}

impl Drop for VulkanFrame {
    fn drop(&mut self) {
        #[cfg(feature = "vulkan")]
        // SAFETY: We own all of these handles (they were created specifically
        // for this frame).  `device_wait_idle` is not called here because the
        // frame must only be dropped after the consumer has finished GPU work
        // (signalled via `signal_semaphore`).
        unsafe {
            let d = &self.inner.device;

            if let Some(sem) = self.inner.wait_semaphore.take() {
                d.destroy_semaphore(sem, None);
            }
            if let Some(sem) = self.inner.signal_semaphore.take() {
                d.destroy_semaphore(sem, None);
            }
            if let Some(mem) = self.inner.memory.take() {
                d.free_memory(mem, None);
            }
            // Image is destroyed after its memory (spec §12.7).
            d.destroy_image(self.inner.image, None);

            // DMA-BUF fd is closed by OwnedFd's Drop, so we do not need to
            // close it explicitly here.
        }
    }
}

unsafe impl Send for VulkanFrame {}
unsafe impl Sync for VulkanFrame {}

#[cfg(test)]
mod upload_tests {
    //! Headless upload-path tests: format/dims gates, stride-independent
    //! compaction, and plan validation. Everything from `vkCreateImage` on
    //! needs a live device (box-gated, honestly unproven here).

    use super::*;
    use engine_decode::hw_frame::ColorMetadata;

    /// Synthetic NV12 frame with `pad` extra bytes per row (padding 0xFF).
    fn nv12_frame(w: u32, h: u32, pad: usize) -> CpuFrame {
        let stride = w as usize + pad;
        let uh = h as usize;
        let mut y = vec![0xFFu8; stride * uh];
        for r in 0..uh {
            for c in 0..w as usize {
                y[r * stride + c] = r as u8;
            }
        }
        let mut uv = vec![0xFFu8; stride * uh / 2];
        for r in 0..uh / 2 {
            for c in 0..w as usize {
                uv[r * stride + c] = (0x80 + r) as u8;
            }
        }
        CpuFrame::new(
            w,
            h,
            CpuFrame::PIX_FMT_NV12,
            [y, uv],
            [stride, stride],
            ColorMetadata::default(),
            0,
        )
        .expect("synthetic NV12 must validate")
    }

    #[test]
    fn format_gate_accepts_nv12_p010() {
        assert_eq!(
            upload_vk_format(CpuFrame::PIX_FMT_NV12),
            Some(VK_FORMAT_NV12_2PLANE_420)
        );
        assert_eq!(
            upload_vk_format(CpuFrame::PIX_FMT_P010),
            Some(VK_FORMAT_P010_2PLANE_420)
        );
        // The two planes formats must differ (else chroma would mis-sample).
        assert_ne!(VK_FORMAT_NV12_2PLANE_420, VK_FORMAT_P010_2PLANE_420);
    }

    #[test]
    fn format_gate_rejects_matrix() {
        for bad in [0, 1, 24, 25, 28, -1, 999] {
            assert_eq!(
                upload_vk_format(bad),
                None,
                "pix_fmt {bad} must be rejected"
            );
        }
    }

    #[test]
    fn dims_gate() {
        assert!(upload_dims_gate(64, 48).is_ok());
        assert!(upload_dims_gate(2, 2).is_ok());
        for (w, h) in [(0, 48), (64, 0), (0, 0), (63, 48), (64, 47), (7, 5)] {
            let err = upload_dims_gate(w, h).expect_err("must reject");
            assert!(
                matches!(err, GpuVulkanError::UnsupportedFormat(_)),
                "{w}x{h}: {err}"
            );
        }
    }

    #[test]
    fn compaction_drops_padding() {
        let f = nv12_frame(8, 4, 4);
        let (bytes, pitch) = compact_upload_buffer(&f).expect("compact");
        assert_eq!(pitch, 8);
        // Luma 8x4 then chroma 8x2, padding (0xFF) excluded.
        assert_eq!(bytes.len(), 8 * 4 + 8 * 2);
        assert!(!bytes.contains(&0xFF));
        assert_eq!(&bytes[0..8], &[0u8; 8]);
        assert_eq!(&bytes[24..32], &[3u8; 8]);
        assert_eq!(&bytes[32..40], &[0x80u8; 8]);
    }

    #[test]
    fn plan_rejects_bad_inputs() {
        // Bad format.
        let mut f = nv12_frame(8, 4, 0);
        f.pix_fmt = 0;
        assert!(matches!(
            upload_plan(&f).expect_err("fmt"),
            GpuVulkanError::UnsupportedFormat(_)
        ));
        // Short stride.
        let mut f = nv12_frame(8, 4, 0);
        f.strides = [7, 8];
        assert!(matches!(
            upload_plan(&f).expect_err("stride"),
            GpuVulkanError::UnsupportedFormat(_)
        ));
        // Short buffer.
        let mut f = nv12_frame(8, 4, 0);
        f.planes[1].truncate(15);
        assert!(matches!(
            upload_plan(&f).expect_err("buffer"),
            GpuVulkanError::UnsupportedFormat(_)
        ));
        // Valid plan carries the Tier-0 format value.
        let f = nv12_frame(8, 4, 0);
        let (fmt, bytes, pitch) = upload_plan(&f).expect("valid");
        assert_eq!((fmt, pitch), (VK_FORMAT_NV12_2PLANE_420, 8));
        assert_eq!(bytes.len(), 48);
    }
}
