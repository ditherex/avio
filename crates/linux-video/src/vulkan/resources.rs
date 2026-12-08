use super::{
    UPLOAD_FORMAT,
    context::{Device, Instance, Surface, surface_format},
};
use crate::{backend, window::Window};
use ash::{khr, vk};
use playback_core::{Error, Result};

pub(super) struct Swapchain {
    device: ash::Device,
    loader: khr::swapchain::Device,
    pub handle: vk::SwapchainKHR,
    pub images: Vec<vk::Image>,
    pub presented: Vec<vk::Semaphore>,
    pub extent: vk::Extent2D,
}

impl Swapchain {
    pub fn extent(
        device: &Device,
        surface: &Surface,
        window: &Window,
    ) -> Result<(vk::SurfaceCapabilitiesKHR, vk::Extent2D)> {
        // SAFETY: The physical device and surface share a live instance.
        let caps = unsafe {
            surface
                .loader
                .get_physical_device_surface_capabilities(device.physical, surface.handle)
        }
        .map_err(|error| backend("query Vulkan swapchain capabilities", error))?;
        let extent = if caps.current_extent.width == u32::MAX {
            let (width, height) = window.size()?;
            vk::Extent2D {
                width: width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        } else {
            caps.current_extent
        };
        Ok((caps, extent))
    }

    pub fn new(
        instance: &Instance,
        surface: &Surface,
        device: &Device,
        caps: vk::SurfaceCapabilitiesKHR,
        extent: vk::Extent2D,
        old_swapchain: vk::SwapchainKHR,
    ) -> Result<Self> {
        let format = surface_format(instance, surface, device.physical)?.ok_or_else(|| {
            Error::Unsupported("no compatible Vulkan swapchain pixel format".into())
        })?;
        if !caps
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::TRANSFER_DST)
        {
            return Err(Error::Unsupported(
                "Vulkan window surface cannot receive transfers".into(),
            ));
        }
        let composite = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        ]
        .into_iter()
        .find(|mode| caps.supported_composite_alpha.contains(*mode))
        .ok_or_else(|| {
            Error::Unsupported("Vulkan window surface has no compositor alpha mode".into())
        })?;
        let mut count = caps.min_image_count.saturating_add(1);
        if caps.max_image_count != 0 {
            count = count.min(caps.max_image_count);
        }
        let create = vk::SwapchainCreateInfoKHR::default()
            .surface(surface.handle)
            .min_image_count(count)
            .image_format(format.format)
            .image_color_space(format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(composite)
            .present_mode(vk::PresentModeKHR::FIFO)
            .clipped(true)
            .old_swapchain(old_swapchain);
        // SAFETY: Parameters are within the surface capabilities and any
        // predecessor belongs to the same device/surface and has been idled.
        let handle = unsafe { device.swaps.create_swapchain(&create, None) }
            .map_err(|error| backend("create Vulkan window swapchain", error))?;
        let mut chain = Self {
            device: device.raw.clone(),
            loader: device.swaps.clone(),
            handle,
            images: Vec::new(),
            presented: Vec::new(),
            extent,
        };
        // SAFETY: The new swapchain is live.
        chain.images = unsafe { chain.loader.get_swapchain_images(chain.handle) }
            .map_err(|error| backend("enumerate Vulkan swapchain images", error))?;
        for _ in &chain.images {
            // SAFETY: The device is live and the create info has no pointers.
            let semaphore = unsafe {
                device
                    .raw
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            }
            .map_err(|error| backend("create Vulkan presentation semaphore", error))?;
            chain.presented.push(semaphore);
        }
        Ok(chain)
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // SAFETY: Presenter waits for the device to idle before retirement.
        // Partial construction cannot have submitted any work.
        unsafe {
            for semaphore in self.presented.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            self.loader.destroy_swapchain(self.handle, None);
        }
    }
}

pub(super) struct Commands {
    device: ash::Device,
    pool: vk::CommandPool,
    pub buffer: vk::CommandBuffer,
    pub acquired: vk::Semaphore,
    pub finished: vk::Fence,
}

impl Commands {
    pub fn new(device: &Device) -> Result<Self> {
        let create = vk::CommandPoolCreateInfo::default()
            .queue_family_index(device.family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: The device has a queue from this family.
        let pool = unsafe { device.raw.create_command_pool(&create, None) }
            .map_err(|error| backend("create Vulkan command pool", error))?;
        let mut commands = Self {
            device: device.raw.clone(),
            pool,
            buffer: vk::CommandBuffer::null(),
            acquired: vk::Semaphore::null(),
            finished: vk::Fence::null(),
        };
        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: The new command pool is live and there is no concurrent pool access.
        commands.buffer = unsafe { device.raw.allocate_command_buffers(&alloc) }
            .map_err(|error| backend("allocate Vulkan command buffer", error))?[0];
        // SAFETY: The device is live and these create infos have no pointers.
        unsafe {
            commands.acquired = device
                .raw
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .map_err(|error| backend("create Vulkan acquire semaphore", error))?;
            commands.finished = device
                .raw
                .create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                )
                .map_err(|error| backend("create Vulkan rendering fence", error))?;
        }
        Ok(commands)
    }

    pub fn wait(&self) -> Result<()> {
        // SAFETY: The fence belongs to the live device. It is signaled at
        // creation and after each successful submission.
        unsafe {
            self.device
                .wait_for_fences(&[self.finished], true, u64::MAX)
        }
        .map_err(|error| backend("wait for Vulkan rendering fence", error))
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        // SAFETY: Pending submissions were idled by Presenter and a partial
        // constructor never submits. Vulkan permits null optional handles.
        unsafe {
            self.device.destroy_fence(self.finished, None);
            self.device.destroy_semaphore(self.acquired, None);
            self.device.destroy_command_pool(self.pool, None);
        }
    }
}

pub(super) struct Upload {
    device: ash::Device,
    pub extent: vk::Extent3D,
    pub buffer: vk::Buffer,
    pub image: vk::Image,
    buffer_memory: vk::DeviceMemory,
    image_memory: vk::DeviceMemory,
    len: usize,
}

impl Upload {
    pub fn new(device: &Device, width: u32, height: u32) -> Result<Self> {
        if width > device.max_image_extent || height > device.max_image_extent {
            return Err(Error::Unsupported(
                "video dimensions exceed Vulkan image limits".into(),
            ));
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| Error::InvalidData("Vulkan frame byte count overflow".into()))?;
        let mut upload = Self {
            device: device.raw.clone(),
            extent: vk::Extent3D {
                width,
                height,
                depth: 1,
            },
            len,
            buffer: vk::Buffer::null(),
            image: vk::Image::null(),
            buffer_memory: vk::DeviceMemory::null(),
            image_memory: vk::DeviceMemory::null(),
        };
        let buffer_create = vk::BufferCreateInfo::default()
            .size(len as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let image_create = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(UPLOAD_FORMAT)
            .extent(upload.extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: The create infos specify a nonempty buffer and a 2D
        // single-layer, single-sample color image on a live device.
        unsafe {
            upload.buffer = device
                .raw
                .create_buffer(&buffer_create, None)
                .map_err(|error| backend("create Vulkan staging buffer", error))?;
            upload.image = device
                .raw
                .create_image(&image_create, None)
                .map_err(|error| backend("create Vulkan video image", error))?;
        }
        // SAFETY: Both resources belong to this device and remain live.
        let (buffer_requirements, image_requirements) = unsafe {
            (
                device.raw.get_buffer_memory_requirements(upload.buffer),
                device.raw.get_image_memory_requirements(upload.image),
            )
        };
        upload.buffer_memory = allocate(
            device,
            buffer_requirements,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        upload.image_memory = allocate(
            device,
            image_requirements,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        // SAFETY: The allocations satisfy each resource's reported alignment,
        // size, and memory type requirements, with zero offset.
        unsafe {
            device
                .raw
                .bind_buffer_memory(upload.buffer, upload.buffer_memory, 0)
                .map_err(|error| backend("bind Vulkan staging memory", error))?;
            device
                .raw
                .bind_image_memory(upload.image, upload.image_memory, 0)
                .map_err(|error| backend("bind Vulkan image memory", error))?;
        }
        Ok(upload)
    }

    pub fn stage(&self, pixels: &[u8]) -> Result<()> {
        if pixels.len() != self.len {
            return Err(Error::InvalidData(
                "Vulkan staging pixel size mismatch".into(),
            ));
        }
        // SAFETY: This coherent host-visible allocation covers the full range.
        // Presenter has waited for the submission that last read this buffer.
        unsafe {
            let mapped = self
                .device
                .map_memory(
                    self.buffer_memory,
                    0,
                    self.len as u64,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|error| backend("map Vulkan staging memory", error))?;
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), mapped.cast(), self.len);
            self.device.unmap_memory(self.buffer_memory);
        }
        Ok(())
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        // SAFETY: Presenter has idled pending submissions, and no allocation
        // stays mapped. Free memory after destroying the bound resources.
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.destroy_buffer(self.buffer, None);
            self.device.free_memory(self.image_memory, None);
            self.device.free_memory(self.buffer_memory, None);
        }
    }
}

fn allocate(
    device: &Device,
    requirements: vk::MemoryRequirements,
    flags: vk::MemoryPropertyFlags,
) -> Result<vk::DeviceMemory> {
    let index = device.memory_index(requirements.memory_type_bits, flags)?;
    let create = vk::MemoryAllocateInfo::default()
        .allocation_size(requirements.size)
        .memory_type_index(index);
    // SAFETY: The memory type and size satisfy the queried requirements.
    unsafe { device.raw.allocate_memory(&create, None) }
        .map_err(|error| backend("allocate Vulkan video memory", error))
}
