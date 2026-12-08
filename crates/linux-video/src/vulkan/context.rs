use crate::{backend, window::Window};
use ash::{Entry, khr, vk};
use playback_core::{Error, Result};

use super::UPLOAD_FORMAT;

pub(super) struct Instance {
    pub raw: ash::Instance,
    entry: Entry,
}

impl Instance {
    pub fn new(window: &Window) -> Result<Self> {
        // SAFETY: Load the system Vulkan loader for use only through ash's
        // typed dispatch tables. The entry stays alive until after destruction.
        let entry = unsafe { Entry::load() }.map_err(|error| backend("load Vulkan", error))?;
        let application = vk::ApplicationInfo::default()
            .application_name(c"Playback")
            .api_version(vk::API_VERSION_1_0);
        let window_extension = match window {
            Window::X11(_) => khr::xcb_surface::NAME,
            Window::Wayland(_) => khr::wayland_surface::NAME,
        };
        let extensions = [khr::surface::NAME.as_ptr(), window_extension.as_ptr()];
        let create = vk::InstanceCreateInfo::default()
            .application_info(&application)
            .enabled_extension_names(&extensions);
        // SAFETY: Instance create info and its pointers live for the call.
        let raw = unsafe { entry.create_instance(&create, None) }
            .map_err(|error| backend("create Vulkan instance with native WSI", error))?;
        Ok(Self { raw, entry })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: Presenter field order destroys all children before the instance.
        unsafe { self.raw.destroy_instance(None) };
    }
}

pub(super) struct Surface {
    pub loader: khr::surface::Instance,
    pub handle: vk::SurfaceKHR,
}

impl Surface {
    pub fn new(instance: &Instance, window: &Window) -> Result<Self> {
        let loader = khr::surface::Instance::new(&instance.entry, &instance.raw);
        let handle = match window {
            Window::X11(window) => {
                let wsi = khr::xcb_surface::Instance::new(&instance.entry, &instance.raw);
                let info = vk::XcbSurfaceCreateInfoKHR::default()
                    .connection(window.connection().cast())
                    .window(window.id());
                // SAFETY: The live XCB connection and mapped window outlive the
                // Vulkan surface. The instance enabled the XCB surface extension.
                unsafe { wsi.create_xcb_surface(&info, None) }
                    .map_err(|error| backend("create Vulkan XCB surface", error))?
            }
            Window::Wayland(window) => {
                let wsi = khr::wayland_surface::Instance::new(&instance.entry, &instance.raw);
                let info = vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(window.display().cast())
                    .surface(window.surface().cast());
                // SAFETY: These native display and configured Wayland surface
                // pointers outlive the Vulkan surface. Its extension is enabled.
                unsafe { wsi.create_wayland_surface(&info, None) }
                    .map_err(|error| backend("create Vulkan Wayland surface", error))?
            }
        };
        Ok(Self { loader, handle })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: Its swapchain has been destroyed and its instance is live.
        unsafe { self.loader.destroy_surface(self.handle, None) };
    }
}

pub(super) struct Device {
    pub raw: ash::Device,
    pub swaps: khr::swapchain::Device,
    pub physical: vk::PhysicalDevice,
    pub family: u32,
    pub queue: vk::Queue,
    pub max_image_extent: u32,
    pub blit_filter: vk::Filter,
    memory: vk::PhysicalDeviceMemoryProperties,
}

impl Device {
    pub fn new(instance: &Instance, surface: &Surface) -> Result<Self> {
        // SAFETY: The instance is live. Physical device handles borrow it.
        let adapters = unsafe { instance.raw.enumerate_physical_devices() }
            .map_err(|error| backend("enumerate Vulkan devices", error))?;
        for physical in adapters {
            if let Some(device) = Self::try_device(instance, surface, physical)? {
                return Ok(device);
            }
        }
        Err(Error::Unsupported(
            "no Vulkan device can blit to the window surface".into(),
        ))
    }

    fn try_device(
        instance: &Instance,
        surface: &Surface,
        physical: vk::PhysicalDevice,
    ) -> Result<Option<Self>> {
        // SAFETY: This physical device belongs to the live instance.
        let (extensions, families, formats, limits, memory) = unsafe {
            (
                instance
                    .raw
                    .enumerate_device_extension_properties(physical)
                    .map_err(|error| backend("enumerate Vulkan device extensions", error))?,
                instance
                    .raw
                    .get_physical_device_queue_family_properties(physical),
                instance
                    .raw
                    .get_physical_device_format_properties(physical, UPLOAD_FORMAT),
                instance.raw.get_physical_device_properties(physical).limits,
                instance.raw.get_physical_device_memory_properties(physical),
            )
        };
        if !extensions
            .iter()
            .any(|extension| extension.extension_name_as_c_str() == Ok(khr::swapchain::NAME))
            || !formats
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::BLIT_SRC)
        {
            return Ok(None);
        }
        let blit_filter = if formats
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
        {
            vk::Filter::LINEAR
        } else {
            vk::Filter::NEAREST
        };
        let Some(family) = Self::present_queue(surface, physical, &families)? else {
            return Ok(None);
        };
        // SAFETY: The physical device was checked for support of this live surface.
        let capabilities = unsafe {
            surface
                .loader
                .get_physical_device_surface_capabilities(physical, surface.handle)
        }
        .map_err(|error| backend("query Vulkan window surface capabilities", error))?;
        if !capabilities
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::TRANSFER_DST)
            || surface_format(instance, surface, physical)?.is_none()
        {
            return Ok(None);
        }
        let priority = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priority)];
        let extensions = [khr::swapchain::NAME.as_ptr()];
        let create = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions);
        // SAFETY: The queue family and extension were checked and the
        // queue priorities and extension array live through this call.
        let raw = unsafe { instance.raw.create_device(physical, &create, None) }
            .map_err(|error| backend("create Vulkan device", error))?;
        let swaps = khr::swapchain::Device::new(&instance.raw, &raw);
        // SAFETY: Device creation reserved queue zero in this family.
        let queue = unsafe { raw.get_device_queue(family, 0) };
        Ok(Some(Self {
            raw,
            swaps,
            physical,
            family,
            queue,
            max_image_extent: limits.max_image_dimension2_d,
            blit_filter,
            memory,
        }))
    }

    fn present_queue(
        surface: &Surface,
        physical: vk::PhysicalDevice,
        families: &[vk::QueueFamilyProperties],
    ) -> Result<Option<u32>> {
        for (index, properties) in families.iter().enumerate() {
            if !properties.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                || properties.queue_count == 0
            {
                continue;
            }
            let family = index as u32;
            // SAFETY: Family indexes the properties of this physical device,
            // and the surface is owned by the same live instance.
            let presents = unsafe {
                surface
                    .loader
                    .get_physical_device_surface_support(physical, family, surface.handle)
            }
            .map_err(|error| backend("query Vulkan window queue support", error))?;
            if presents {
                return Ok(Some(family));
            }
        }
        Ok(None)
    }

    pub fn memory_index(&self, allowed: u32, flags: vk::MemoryPropertyFlags) -> Result<u32> {
        self.memory
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find(|(index, memory)| {
                allowed & (1 << index) != 0 && memory.property_flags.contains(flags)
            })
            .map(|(index, _)| index as u32)
            .ok_or_else(|| {
                Error::Unsupported(format!(
                    "no compatible Vulkan memory type for flags {:#x}",
                    flags.as_raw()
                ))
            })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: The parent destroys all device resources before this field.
        unsafe { self.raw.destroy_device(None) };
    }
}

pub(super) fn surface_format(
    instance: &Instance,
    surface: &Surface,
    physical: vk::PhysicalDevice,
) -> Result<Option<vk::SurfaceFormatKHR>> {
    // SAFETY: The physical device was checked for support of this live surface.
    let formats = unsafe {
        surface
            .loader
            .get_physical_device_surface_formats(physical, surface.handle)
    }
    .map_err(|error| backend("query Vulkan window surface formats", error))?;
    for format in [vk::Format::B8G8R8A8_UNORM, vk::Format::R8G8B8A8_UNORM] {
        let available = formats.iter().any(|candidate| {
            (candidate.format == format || candidate.format == vk::Format::UNDEFINED)
                && candidate.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        });
        // SAFETY: The format is a Vulkan core format and the device is live.
        let properties = unsafe {
            instance
                .raw
                .get_physical_device_format_properties(physical, format)
        };
        if available
            && properties
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::BLIT_DST)
        {
            return Ok(Some(vk::SurfaceFormatKHR {
                format,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            }));
        }
    }
    Ok(None)
}
