//! High-level presenter: drives the acquire → blit → present loop per frame.
//!
//! The presenter owns the swapchain and is the last link in the
//! decode → interop → render → **present** pipeline.
//!
//! # Frame lifecycle
//!
//! 1. `acquire_next_image` — asks the swapchain for an available back-buffer
//!    index, returning a semaphore that will be signalled when the image is
//!    ready to write.
//! 2. Record a blit command buffer: `VkCmdBlitImage` from the rendered
//!    `VulkanFrame.inner.image` (TRANSFER_SRC) into the swapchain image
//!    (TRANSFER_DST).
//! 3. Submit the command buffer, waiting on the `image_ready` semaphore and
//!    signalling a `render_finished` semaphore.
//! 4. `queue_present` — hand the swapchain image back to the presentation
//!    engine, waiting on `render_finished`.
//!
//! # Phase 1 scope
//!
//! The blit path is code-complete behind the `vulkan` feature on Linux; unexecuted here (no device).
//! Metal (Phase 3) and D3D11/12 (Phase 4) are stubs.

use crate::{surface::Surface, PresentError};

/// Drives the per-frame acquire→blit→present loop.
pub struct Presenter {
    /// The OS surface this presenter renders into.
    pub surface: Surface,

    #[cfg(feature = "vulkan")]
    inner: Option<VulkanPresenterInner>,
}

#[cfg(feature = "vulkan")]
struct VulkanPresenterInner {
    swapchain: engine_gpu_vulkan::swapchain::VulkanSwapchain,
    /// Command pool for per-frame blit command buffers.
    command_pool: ash::vk::CommandPool,
    /// Pre-allocated command buffers (one per swapchain image).
    command_buffers: Vec<ash::vk::CommandBuffer>,
    /// Semaphore: swapchain image is ready to receive a blit.
    image_ready: ash::vk::Semaphore,
    /// Semaphore: blit is complete, image ready to present.
    render_finished: ash::vk::Semaphore,
    /// Fence to serialise CPU submission (ensures no double-submission).
    in_flight: ash::vk::Fence,
    /// Back-reference to the Vulkan device for command submission.
    device: ash::Device,
    /// The graphics queue used for blits and presentation.
    graphics_queue: ash::vk::Queue,
}

#[cfg(feature = "vulkan")]
impl Drop for VulkanPresenterInner {
    fn drop(&mut self) {
        unsafe {
            let d = &self.device;
            // Wait for all in-flight work to finish before tearing down.
            let _ = d.device_wait_idle();
            d.destroy_semaphore(self.image_ready, None);
            d.destroy_semaphore(self.render_finished, None);
            d.destroy_fence(self.in_flight, None);
            d.free_command_buffers(self.command_pool, &self.command_buffers);
            d.destroy_command_pool(self.command_pool, None);
        }
    }
}

impl Presenter {
    /// Create a presenter for the given surface.
    ///
    /// Without a Vulkan backend built in, this always succeeds but `present()`
    /// will return [`PresentError::NotBuilt`].
    pub fn new(surface: Surface) -> Result<Self, PresentError> {
        Ok(Self {
            surface,
            #[cfg(feature = "vulkan")]
            inner: None,
        })
    }

    /// Initialise the Vulkan swapchain and per-frame synchronisation objects.
    ///
    /// Must be called once before [`present`][Self::present] when using the
    /// Vulkan backend.  Consumes the `device` reference to create the
    /// swapchain; the device must outlive this presenter.
    #[cfg(feature = "vulkan")]
    pub fn init_vulkan(
        &mut self,
        device: &engine_gpu_vulkan::VulkanDevice,
    ) -> Result<(), PresentError> {
        use ash::vk;

        let swapchain = engine_gpu_vulkan::swapchain::VulkanSwapchain::create_with_window(
            device,
            &self.surface.display_handle,
            &self.surface.window_handle,
            self.surface.width,
            self.surface.height,
        )
        .map_err(|e| PresentError::Vulkan(e.to_string()))?;

        let raw_device = device.raw();
        let image_count = swapchain.images().len();

        // ── Command pool ──────────────────────────────────────────────────
        let pool_ci = vk::CommandPoolCreateInfo::default()
            .queue_family_index(device.graphics_queue_family())
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);

        let command_pool = unsafe {
            raw_device
                .create_command_pool(&pool_ci, None)
                .map_err(|e| PresentError::Vulkan(format!("create_command_pool: {e}")))?
        };

        let alloc_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(image_count as u32);

        let command_buffers = unsafe {
            raw_device
                .allocate_command_buffers(&alloc_info)
                .map_err(|e| PresentError::Vulkan(format!("allocate_command_buffers: {e}")))?
        };

        // ── Synchronisation objects ───────────────────────────────────────
        let sem_ci = vk::SemaphoreCreateInfo::default();
        let image_ready = unsafe {
            raw_device
                .create_semaphore(&sem_ci, None)
                .map_err(|e| PresentError::Vulkan(format!("create_semaphore (image_ready): {e}")))?
        };
        let render_finished = unsafe {
            raw_device
                .create_semaphore(&sem_ci, None)
                .map_err(|e| PresentError::Vulkan(format!(
                    "create_semaphore (render_finished): {e}"
                )))?
        };

        let fence_ci = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
        let in_flight = unsafe {
            raw_device
                .create_fence(&fence_ci, None)
                .map_err(|e| PresentError::Vulkan(format!("create_fence: {e}")))?
        };

        let graphics_queue = device.graphics_queue();

        self.inner = Some(VulkanPresenterInner {
            swapchain,
            command_pool,
            command_buffers,
            image_ready,
            render_finished,
            in_flight,
            device: raw_device.clone(),
            graphics_queue,
        });

        tracing::info!("Vulkan presenter initialised");
        Ok(())
    }

    /// Present a processed frame to the window.
    ///
    /// The frame (`VulkanFrame`) is blitted from its `VkImage` into the
    /// current swapchain back-buffer using `VkCmdBlitImage`.
    pub fn present(&mut self, frame: &engine_gpu_vulkan::VulkanFrame) -> Result<(), PresentError> {
        #[cfg(not(feature = "vulkan"))]
        {
            let _ = frame;
            return Err(PresentError::NotBuilt);
        }

        #[cfg(feature = "vulkan")]
        {
            self.present_vulkan(frame)
        }
    }

    #[cfg(feature = "vulkan")]
    fn present_vulkan(
        &mut self,
        frame: &engine_gpu_vulkan::VulkanFrame,
    ) -> Result<(), PresentError> {
        use ash::vk;

        let inner = self
            .inner
            .as_mut()
            .ok_or_else(|| PresentError::Vulkan("presenter not initialised; call init_vulkan first".into()))?;

        let d = &inner.device;

        // ── Wait for the previous frame's fence ───────────────────────────
        unsafe {
            d.wait_for_fences(&[inner.in_flight], true, u64::MAX)
                .map_err(|e| PresentError::Vulkan(format!("wait_for_fences: {e}")))?;
            d.reset_fences(&[inner.in_flight])
                .map_err(|e| PresentError::Vulkan(format!("reset_fences: {e}")))?;
        }

        // ── Acquire next swapchain image ───────────────────────────────────
        let image_idx = inner
            .swapchain
            .acquire_next_image(inner.image_ready, u64::MAX)
            .map_err(|e| PresentError::Vulkan(e.to_string()))?;

        let cmd = inner.command_buffers[image_idx as usize];
        let swapchain_image = inner.swapchain.images()[image_idx as usize];

        // ── Record blit command buffer ────────────────────────────────────
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);

        unsafe {
            d.begin_command_buffer(cmd, &begin_info)
                .map_err(|e| PresentError::Vulkan(format!("begin_command_buffer: {e}")))?;

            // Transition swapchain image: UNDEFINED → TRANSFER_DST_OPTIMAL
            let barrier = vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(swapchain_image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);

            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );

            // Blit the frame image into the swapchain image.
            let src_offsets = [
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D {
                    x: frame.width as i32,
                    y: frame.height as i32,
                    z: 1,
                },
            ];
            let dst_offsets = [
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D {
                    x: inner.swapchain.extent().width as i32,
                    y: inner.swapchain.extent().height as i32,
                    z: 1,
                },
            ];
            let blit = vk::ImageBlit::default()
                .src_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .src_offsets(src_offsets)
                .dst_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .dst_offsets(dst_offsets);

            d.cmd_blit_image(
                cmd,
                frame.vk_image(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                swapchain_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[blit],
                vk::Filter::LINEAR,
            );

            // Transition swapchain image: TRANSFER_DST_OPTIMAL → PRESENT_SRC_KHR
            let present_barrier = vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(swapchain_image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty());

            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[present_barrier],
            );

            d.end_command_buffer(cmd)
                .map_err(|e| PresentError::Vulkan(format!("end_command_buffer: {e}")))?;
        }

        // ── Submit ────────────────────────────────────────────────────────
        let wait_semaphores = [inner.image_ready];
        let wait_stages = [vk::PipelineStageFlags::TRANSFER];
        let signal_semaphores = [inner.render_finished];
        let cmd_bufs = [cmd];

        let submit_info = vk::SubmitInfo::default()
            .wait_semaphores(&wait_semaphores)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(&cmd_bufs)
            .signal_semaphores(&signal_semaphores);

        unsafe {
            d.queue_submit(inner.graphics_queue, &[submit_info], inner.in_flight)
                .map_err(|e| PresentError::Vulkan(format!("queue_submit: {e}")))?;
        }

        // ── Present ───────────────────────────────────────────────────────
        inner
            .swapchain
            .present(inner.graphics_queue, image_idx, inner.render_finished)
            .map_err(|e| PresentError::Vulkan(e.to_string()))?;

        Ok(())
    }
}
