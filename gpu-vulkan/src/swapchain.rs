//! Vulkan swapchain management.
//!
//! Wraps `VkSwapchainKHR` and the associated `VkSurfaceKHR`, handling surface
//! creation from a `raw-window-handle` display + window handle pair on Linux
//! (Xcb, Xlib, Wayland).
//!
//! # Extension requirements (on top of [`VulkanDevice`][super::device::VulkanDevice])
//!
//! Instance:
//!  * `VK_KHR_surface`
//!  * `VK_KHR_xcb_surface` | `VK_KHR_xlib_surface` | `VK_KHR_wayland_surface`
//!    (whichever the display handle uses)
//!
//! Device:
//!  * `VK_KHR_swapchain`
//!
//! # Phase 1 scope
//!
//! * Create a `VkSurfaceKHR` from the OS window handle.
//! * Select the best supported surface format (prefer `B8G8R8A8_SRGB` +
//!   `SRGB_NONLINEAR`) and present mode (prefer `MAILBOX`, fall back to `FIFO`).
//! * Create a `VkSwapchainKHR` with `TRANSFER_DST` usage (so we can blit
//!   the processed `VulkanFrame` into the swapchain image).
//! * Expose `acquire_next_image` / `present` for the presenter's render loop.
//! * Recreate on `VK_ERROR_OUT_OF_DATE_KHR` / `VK_SUBOPTIMAL_KHR`.
//!
//! # References
//!
//! * mpv: `video/out/vulkan/context.c:526` — `ra_vk_ctx_resize`
//! * Vulkan spec §34 "Window System Integration (WSI)"

#[cfg(feature = "vulkan")]
use ash::vk;
#[cfg(feature = "vulkan")]
use std::ffi::CStr;

use crate::GpuVulkanError;

// ── Static requirement facts (Mode-A requirements query, docs/24 §2.2) ─────
//
// Unconditional tables mirroring the module docs above, so the FFI
// requirements query serves them on stub builds too. Needed only when the
// embedder presents through an engine `VkSurfaceKHR` (the `create_with_window`
// path); pure decode/import never touches WSI.

/// Instance extensions for the present path (`VK_KHR_surface` plus one per
/// supported Linux display protocol).
pub const VULKAN_WSI_INSTANCE_EXTENSIONS: &[&str] = &[
    "VK_KHR_surface",
    "VK_KHR_xcb_surface",
    "VK_KHR_xlib_surface",
    "VK_KHR_wayland_surface",
];

/// Device extension for the present path.
pub const VULKAN_SWAPCHAIN_DEVICE_EXTENSIONS: &[&str] = &["VK_KHR_swapchain"];

// ── VulkanSwapchain ───────────────────────────────────────────────────────────

/// A Vulkan swapchain bound to a native OS window.
///
/// Encapsulates `VkSurfaceKHR`, `VkSwapchainKHR`, and the set of swapchain
/// images used as blit targets for decoded frames.
pub struct VulkanSwapchain {
    #[cfg(feature = "vulkan")]
    inner: VulkanSwapchainInner,
    /// The width the swapchain was created at.
    pub width: u32,
    /// The height the swapchain was created at.
    pub height: u32,
}

#[cfg(feature = "vulkan")]
struct VulkanSwapchainInner {
    /// Extension loaders kept alive for surface/swapchain calls.
    surface_fn: ash::khr::surface::Instance,
    swapchain_fn: ash::khr::swapchain::Device,

    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    format: vk::Format,
    extent: vk::Extent2D,

    /// Back-references needed for cleanup / recreation.
    instance: ash::Instance,
    device: ash::Device,
    physical_device: vk::PhysicalDevice,
    graphics_queue_family: u32,
}

#[cfg(feature = "vulkan")]
impl Drop for VulkanSwapchainInner {
    fn drop(&mut self) {
        unsafe {
            // Destroy the swapchain before the surface (spec §34.10).
            // ash 0.38: extension loaders store the device/instance handle
            // internally — callers no longer pass it as the first argument.
            self.swapchain_fn.destroy_swapchain(self.swapchain, None);
            self.surface_fn.destroy_surface(self.surface, None);
        }
    }
}

impl VulkanSwapchain {
    /// Create or recreate the swapchain for the given raw window handle.
    ///
    /// `raw_display` and `raw_window` come from `raw-window-handle`; the
    /// caller is responsible for keeping the underlying OS window alive for
    /// the lifetime of this swapchain.
    ///
    /// Passing the same `VulkanDevice` that was used for decode/interop is
    /// correct — the device was created with the DMA-BUF extensions and those
    /// are a superset of the swapchain requirements.
    pub fn create_or_resize(
        device: &super::device::VulkanDevice,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuVulkanError> {
        #[cfg(not(feature = "vulkan"))]
        {
            let _ = (device, width, height);
            return Err(GpuVulkanError::NotBuilt);
        }

        #[cfg(feature = "vulkan")]
        {
            Self::create_inner(device, width, height)
        }
    }

    /// Create swapchain from a `raw-window-handle` display+window pair.
    ///
    /// This is the primary entry point for the presenter.  On Linux it
    /// dispatches on the display handle type (Xcb, Xlib, Wayland).
    #[cfg(feature = "vulkan")]
    pub fn create_with_window(
        device: &super::device::VulkanDevice,
        display: &raw_window_handle::RawDisplayHandle,
        window: &raw_window_handle::RawWindowHandle,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuVulkanError> {
        let surface = create_surface_from_window(
            &device.inner._entry,
            &device.inner.instance,
            display,
            window,
        )?;
        build_swapchain(device, surface, width, height)
    }

    /// The `VkFormat` the swapchain images use.
    #[cfg(feature = "vulkan")]
    pub fn format(&self) -> vk::Format {
        self.inner.format
    }

    /// The `VkExtent2D` the swapchain was created with.
    #[cfg(feature = "vulkan")]
    pub fn extent(&self) -> vk::Extent2D {
        self.inner.extent
    }

    /// Acquire the next presentable image index from the swapchain.
    ///
    /// Signals `image_ready` when the image is available.
    /// Returns `Err(GpuVulkanError::Swapchain("out-of-date"))` on resize;
    /// callers should call [`create_or_resize`][Self::create_or_resize] and retry.
    #[cfg(feature = "vulkan")]
    pub fn acquire_next_image(
        &self,
        image_ready: vk::Semaphore,
        timeout_ns: u64,
    ) -> Result<u32, GpuVulkanError> {
        let result = unsafe {
            // ash 0.38: device handle is stored in the loader, not passed here.
            self.inner.swapchain_fn.acquire_next_image(
                self.inner.swapchain,
                timeout_ns,
                image_ready,
                vk::Fence::null(),
            )
        };
        match result {
            Ok((idx, false)) => Ok(idx),
            Ok((idx, true)) => {
                // Suboptimal — still usable this frame but should recreate soon.
                tracing::debug!(
                    idx,
                    "swapchain suboptimal; should recreate after this frame"
                );
                Ok(idx)
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Err(GpuVulkanError::Swapchain(
                "out-of-date — recreate swapchain".into(),
            )),
            Err(e) => Err(GpuVulkanError::Swapchain(format!(
                "vkAcquireNextImageKHR failed: {e}"
            ))),
        }
    }

    /// Present image `index` on `queue`, waiting for `render_finished`.
    #[cfg(feature = "vulkan")]
    pub fn present(
        &self,
        queue: vk::Queue,
        image_index: u32,
        render_finished: vk::Semaphore,
    ) -> Result<(), GpuVulkanError> {
        let wait_semaphores = [render_finished];
        let swapchains = [self.inner.swapchain];
        let image_indices = [image_index];

        let present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait_semaphores)
            .swapchains(&swapchains)
            .image_indices(&image_indices);

        let result = unsafe { self.inner.swapchain_fn.queue_present(queue, &present_info) };
        match result {
            Ok(false) => Ok(()),
            Ok(true) => {
                tracing::debug!("queue_present: suboptimal KHR");
                Ok(())
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Err(GpuVulkanError::Swapchain(
                "out-of-date on present — recreate swapchain".into(),
            )),
            Err(e) => Err(GpuVulkanError::Swapchain(format!(
                "vkQueuePresentKHR failed: {e}"
            ))),
        }
    }

    /// The raw swapchain image handles (one per swapchain slot).
    #[cfg(feature = "vulkan")]
    pub fn images(&self) -> &[vk::Image] {
        &self.inner.images
    }

    // ── Internal constructor (no window handle — creates a headless surface) ──

    #[cfg(feature = "vulkan")]
    fn create_inner(
        device: &super::device::VulkanDevice,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuVulkanError> {
        // Without a real window handle we can't create a surface; return an
        // error rather than panic so callers can fall back gracefully.
        Err(GpuVulkanError::Swapchain(
            "VulkanSwapchain::create_or_resize requires a window handle; \
             use create_with_window instead"
                .into(),
        ))
    }
}

// ── Surface creation from raw-window-handle ───────────────────────────────────

#[cfg(feature = "vulkan")]
fn create_surface_from_window(
    entry: &ash::Entry,
    instance: &ash::Instance,
    display: &raw_window_handle::RawDisplayHandle,
    window: &raw_window_handle::RawWindowHandle,
) -> Result<vk::SurfaceKHR, GpuVulkanError> {
    use raw_window_handle::{RawDisplayHandle as D, RawWindowHandle as W};

    match (display, window) {
        // ── Xcb (X11, modern) ─────────────────────────────────────────────
        #[cfg(target_os = "linux")]
        (D::Xcb(dpy), W::Xcb(win)) => {
            let surface_fn = ash::khr::xcb_surface::Instance::new(entry, instance);
            let create_info = vk::XcbSurfaceCreateInfoKHR::default()
                .connection(
                    dpy.connection
                        .map(|p| p.as_ptr())
                        .unwrap_or(std::ptr::null_mut()),
                )
                .window(win.window.into());
            unsafe {
                surface_fn
                    .create_xcb_surface(&create_info, None)
                    .map_err(|e| {
                        GpuVulkanError::Swapchain(format!("vkCreateXcbSurfaceKHR failed: {e}"))
                    })
            }
        }

        // ── Xlib (X11, legacy) ────────────────────────────────────────────
        #[cfg(target_os = "linux")]
        (D::Xlib(dpy), W::Xlib(win)) => {
            let surface_fn = ash::khr::xlib_surface::Instance::new(entry, instance);
            let create_info = vk::XlibSurfaceCreateInfoKHR::default()
                .dpy(
                    dpy.display
                        .map(|p| p.as_ptr())
                        .unwrap_or(std::ptr::null_mut()) as *mut _,
                )
                .window(win.window);
            unsafe {
                surface_fn
                    .create_xlib_surface(&create_info, None)
                    .map_err(|e| {
                        GpuVulkanError::Swapchain(format!("vkCreateXlibSurfaceKHR failed: {e}"))
                    })
            }
        }

        // ── Wayland ───────────────────────────────────────────────────────
        #[cfg(target_os = "linux")]
        (D::Wayland(dpy), W::Wayland(win)) => {
            let surface_fn = ash::khr::wayland_surface::Instance::new(entry, instance);
            let create_info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(dpy.display.as_ptr())
                .surface(win.surface.as_ptr());
            unsafe {
                surface_fn
                    .create_wayland_surface(&create_info, None)
                    .map_err(|e| {
                        GpuVulkanError::Swapchain(format!("vkCreateWaylandSurfaceKHR failed: {e}"))
                    })
            }
        }

        // ── macOS Metal (Phase 3) ─────────────────────────────────────────
        #[cfg(target_os = "macos")]
        (D::AppKit(_), W::AppKit(win)) => {
            // Phase 3: create a CAMetalLayer-backed surface.
            // Requires VK_EXT_metal_surface or VK_MVK_macos_surface.
            let _ = win;
            Err(GpuVulkanError::Swapchain(
                "macOS Metal surface creation is Phase 3".into(),
            ))
        }

        _ => Err(GpuVulkanError::Swapchain(format!(
            "unsupported window system combination: display={display:?} window={window:?}"
        ))),
    }
}

// ── Swapchain construction ────────────────────────────────────────────────────

#[cfg(feature = "vulkan")]
fn build_swapchain(
    device: &super::device::VulkanDevice,
    surface: vk::SurfaceKHR,
    width: u32,
    height: u32,
) -> Result<VulkanSwapchain, GpuVulkanError> {
    use crate::device::VulkanDeviceInner;
    let VulkanDeviceInner {
        _entry: entry,
        instance,
        physical_device,
        device: raw_device,
        queues,
        ..
    } = &device.inner;

    let surface_fn = ash::khr::surface::Instance::new(entry, instance);
    let swapchain_fn = ash::khr::swapchain::Device::new(instance, raw_device);

    // ── 1. Verify the graphics queue supports present on this surface ─────
    let supported = unsafe {
        surface_fn
            .get_physical_device_surface_support(*physical_device, queues.graphics, surface)
            .map_err(|e| {
                GpuVulkanError::Swapchain(format!(
                    "vkGetPhysicalDeviceSurfaceSupportKHR failed: {e}"
                ))
            })?
    };
    if !supported {
        return Err(GpuVulkanError::Swapchain(
            "graphics queue family does not support presentation on this surface".into(),
        ));
    }

    // ── 2. Select surface format ─────────────────────────────────────────
    let available_formats = unsafe {
        surface_fn
            .get_physical_device_surface_formats(*physical_device, surface)
            .map_err(|e| {
                GpuVulkanError::Swapchain(format!(
                    "vkGetPhysicalDeviceSurfaceFormatsKHR failed: {e}"
                ))
            })?
    };

    let chosen_format = available_formats
        .iter()
        // Prefer B8G8R8A8_SRGB + SRGB_NONLINEAR (standard SDR target).
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_SRGB
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        // Fall back to R8G8B8A8_SRGB.
        .or_else(|| {
            available_formats.iter().find(|f| {
                f.format == vk::Format::R8G8B8A8_SRGB
                    && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            })
        })
        // Last resort: whatever the driver offers first.
        .or_else(|| available_formats.first())
        .copied()
        .ok_or_else(|| GpuVulkanError::Swapchain("no surface formats available".into()))?;

    tracing::debug!(
        format = ?chosen_format.format,
        color_space = ?chosen_format.color_space,
        "selected swapchain surface format"
    );

    // ── 3. Select present mode ────────────────────────────────────────────
    let present_modes = unsafe {
        surface_fn
            .get_physical_device_surface_present_modes(*physical_device, surface)
            .map_err(|e| {
                GpuVulkanError::Swapchain(format!(
                    "vkGetPhysicalDeviceSurfacePresentModesKHR failed: {e}"
                ))
            })?
    };

    // MAILBOX (triple buffering, lowest latency without tearing) > FIFO.
    let chosen_present_mode = if present_modes.contains(&vk::PresentModeKHR::MAILBOX) {
        vk::PresentModeKHR::MAILBOX
    } else {
        vk::PresentModeKHR::FIFO // always supported per spec
    };

    tracing::debug!(mode = ?chosen_present_mode, "selected present mode");

    // ── 4. Query surface capabilities ────────────────────────────────────
    let caps = unsafe {
        surface_fn
            .get_physical_device_surface_capabilities(*physical_device, surface)
            .map_err(|e| {
                GpuVulkanError::Swapchain(format!(
                    "vkGetPhysicalDeviceSurfaceCapabilitiesKHR failed: {e}"
                ))
            })?
    };

    // Clamp extent to caps.
    let extent = if caps.current_extent.width != u32::MAX {
        caps.current_extent
    } else {
        vk::Extent2D {
            width: width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
            height: height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
        }
    };

    // Request one more than the minimum so we can queue up a frame while the
    // previous one is being presented, but stay within the maximum.
    let image_count = {
        let desired = caps.min_image_count + 1;
        if caps.max_image_count > 0 {
            desired.min(caps.max_image_count)
        } else {
            desired
        }
    };

    // ── 5. Create the swapchain ───────────────────────────────────────────
    // TRANSFER_DST usage allows blitting the processed VulkanFrame into the
    // swapchain image.  COLOR_ATTACHMENT is also requested for pipelines that
    // render directly.
    let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST;

    let swapchain_ci = vk::SwapchainCreateInfoKHR::default()
        .surface(surface)
        .min_image_count(image_count)
        .image_format(chosen_format.format)
        .image_color_space(chosen_format.color_space)
        .image_extent(extent)
        .image_array_layers(1)
        .image_usage(usage)
        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
        .pre_transform(caps.current_transform)
        .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
        .present_mode(chosen_present_mode)
        .clipped(true);

    let swapchain = unsafe {
        // ash 0.38: device handle stored in loader, not passed as first arg.
        swapchain_fn
            .create_swapchain(&swapchain_ci, None)
            .map_err(|e| GpuVulkanError::Swapchain(format!("vkCreateSwapchainKHR failed: {e}")))?
    };

    // ── 6. Retrieve swapchain images ──────────────────────────────────────
    let images = unsafe {
        // ash 0.38: device handle stored in loader, not passed as first arg.
        swapchain_fn.get_swapchain_images(swapchain).map_err(|e| {
            GpuVulkanError::Swapchain(format!("vkGetSwapchainImagesKHR failed: {e}"))
        })?
    };

    tracing::info!(
        format            = ?chosen_format.format,
        present_mode      = ?chosen_present_mode,
        extent_w          = extent.width,
        extent_h          = extent.height,
        image_count       = images.len(),
        "swapchain created"
    );

    Ok(VulkanSwapchain {
        inner: VulkanSwapchainInner {
            surface_fn,
            swapchain_fn,
            surface,
            swapchain,
            images,
            format: chosen_format.format,
            extent,
            instance: instance.clone(),
            device: raw_device.clone(),
            physical_device: *physical_device,
            graphics_queue_family: queues.graphics,
        },
        width: extent.width,
        height: extent.height,
    })
}

// ── Requirement-table tests ───────────────────────────────────────────────────

#[cfg(test)]
mod requirement_tests {
    use super::*;

    /// WSI tables stay non-empty so the present-path query never reports an
    /// empty set. Runs on every config.
    #[test]
    fn wsi_tables_are_complete() {
        assert!(VULKAN_WSI_INSTANCE_EXTENSIONS.contains(&"VK_KHR_surface"));
        assert!(VULKAN_WSI_INSTANCE_EXTENSIONS.contains(&"VK_KHR_xcb_surface"));
        assert!(VULKAN_WSI_INSTANCE_EXTENSIONS.contains(&"VK_KHR_xlib_surface"));
        assert!(VULKAN_WSI_INSTANCE_EXTENSIONS.contains(&"VK_KHR_wayland_surface"));
        assert_eq!(VULKAN_SWAPCHAIN_DEVICE_EXTENSIONS.len(), 1);
        assert!(VULKAN_SWAPCHAIN_DEVICE_EXTENSIONS.contains(&"VK_KHR_swapchain"));
    }
}
