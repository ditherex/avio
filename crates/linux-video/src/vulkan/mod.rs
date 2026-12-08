mod context;
mod resources;

use crate::{backend, window::Window};
use ash::vk;
use context::{Device, Instance, Surface};
use playback_core::{Result, VideoFormat};
use resources::{Commands, Swapchain, Upload};

const UPLOAD_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const ACQUIRE_TIMEOUT_NS: u64 = 10_000_000;
const COLOR: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};
const LAYER: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

pub(crate) struct Presenter {
    // Drop device children before the device and surface, then the instance.
    chain: Option<Swapchain>,
    upload: Upload,
    commands: Commands,
    device: Device,
    surface: Surface,
    instance: Instance,
    rebuild: bool,
    pending: bool,
}

impl Presenter {
    pub fn new(window: &Window, format: VideoFormat) -> Result<Self> {
        let instance = Instance::new(window)?;
        let surface = Surface::new(&instance, window)?;
        let device = Device::new(&instance, &surface)?;
        let commands = Commands::new(&device)?;
        let upload = Upload::new(&device, format.width, format.height)?;
        let mut presenter = Self {
            chain: None,
            upload,
            commands,
            device,
            surface,
            instance,
            rebuild: true,
            pending: false,
        };
        presenter.resize(window)?;
        Ok(presenter)
    }

    pub fn resize(&mut self, window: &Window) -> Result<()> {
        let (caps, extent) = Swapchain::extent(&self.device, &self.surface, window)?;
        if extent.width == 0 || extent.height == 0 {
            self.rebuild = true;
            return Ok(());
        }
        if !self.rebuild
            && self
                .chain
                .as_ref()
                .is_some_and(|chain| chain.extent == extent)
        {
            return Ok(());
        }
        self.idle()?;
        let old = self
            .chain
            .as_ref()
            .map_or(vk::SwapchainKHR::null(), |chain| chain.handle);
        self.chain = Some(Swapchain::new(
            &self.instance,
            &self.surface,
            &self.device,
            caps,
            extent,
            old,
        )?);
        self.rebuild = false;
        Ok(())
    }

    pub fn needs_redraw(&self) -> bool {
        self.pending
    }

    pub fn discard_redraw(&mut self) -> Result<()> {
        self.pending = false;
        self.idle()
    }

    pub fn draw(&mut self, window: &Window, rgba: &[u8]) -> Result<()> {
        if self.rebuild {
            self.resize(window)?;
            if self.rebuild {
                self.pending = true;
                return Ok(());
            }
        }
        let Some(chain) = &self.chain else {
            return Ok(());
        };
        self.commands.wait()?;
        // SAFETY: The swapchain and semaphore are live. Waiting for the
        // previous fence proves the previous acquire semaphore wait completed.
        let acquired = unsafe {
            self.device.swaps.acquire_next_image(
                chain.handle,
                ACQUIRE_TIMEOUT_NS,
                self.commands.acquired,
                vk::Fence::null(),
            )
        };
        let (index, suboptimal) = match acquired {
            Ok(acquired) => acquired,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.rebuild = true;
                self.pending = true;
                return Ok(());
            }
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                self.pending = true;
                return Ok(());
            }
            Err(error) => return Err(backend("acquire Vulkan swapchain image", error)),
        };
        self.upload.stage(rgba)?;
        self.record(chain.images[index as usize], chain.extent)?;
        let presented = [chain.presented[index as usize]];
        self.submit(&presented)?;
        let chains = [chain.handle];
        let indices = [index];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&presented)
            .swapchains(&chains)
            .image_indices(&indices);
        // SAFETY: This image is acquired from the live swapchain. The queued
        // command transitions it to PRESENT_SRC_KHR and signals its semaphore.
        let result = unsafe { self.device.swaps.queue_present(self.device.queue, &info) };
        match result {
            Ok(outdated) => {
                self.rebuild = outdated || suboptimal;
                self.pending = false;
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.rebuild = true;
                self.pending = true;
            }
            Err(error) => return Err(backend("present Vulkan swapchain image", error)),
        }
        Ok(())
    }

    fn submit(&self, presented: &[vk::Semaphore]) -> Result<()> {
        let acquired = [self.commands.acquired];
        let command = [self.commands.buffer];
        let stages = [vk::PipelineStageFlags::TRANSFER];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&acquired)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&command)
            .signal_semaphores(presented);
        // SAFETY: The previous wait on the fence returned, the command is fully
        // recorded, and the acquired image index identifies a presentation
        // semaphore that is free to signal again.
        unsafe {
            self.device
                .raw
                .reset_fences(&[self.commands.finished])
                .map_err(|error| backend("reset Vulkan rendering fence", error))?;
            self.device
                .raw
                .queue_submit(self.device.queue, &[submit], self.commands.finished)
                .map_err(|error| backend("submit Vulkan video commands", error))
        }
    }

    fn record(&self, image: vk::Image, extent: vk::Extent2D) -> Result<()> {
        let raw = &self.device.raw;
        let command = self.commands.buffer;
        let source = self.upload.image;
        let uploaded = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        let ready = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let transfer = vk::PipelineStageFlags::TRANSFER;
        let write = vk::AccessFlags::TRANSFER_WRITE;
        let read = vk::AccessFlags::TRANSFER_READ;
        let empty = vk::AccessFlags::empty();
        let init = [
            barrier(source, vk::ImageLayout::UNDEFINED, uploaded, empty, write),
            barrier(image, vk::ImageLayout::UNDEFINED, uploaded, empty, write),
        ];
        let copy = vk::BufferImageCopy::default()
            .image_subresource(LAYER)
            .image_extent(self.upload.extent);
        let full = vk::Offset3D {
            x: extent.width as i32,
            y: extent.height as i32,
            z: 1,
        };
        let target = fitted_bounds(self.upload.extent, extent);
        let letterboxed = target[0] != vk::Offset3D::default() || target[1] != full;
        let blit = vk::ImageBlit::default()
            .src_subresource(LAYER)
            .src_offsets([
                vk::Offset3D::default(),
                vk::Offset3D {
                    x: self.upload.extent.width as i32,
                    y: self.upload.extent.height as i32,
                    z: 1,
                },
            ])
            .dst_subresource(LAYER)
            .dst_offsets(target);
        // SAFETY: The command buffer is no longer pending. The source and
        // acquired swapchain image are live, distinct, transfer-capable, and
        // all ranges describe their sole color layer. Barriers protect each
        // dependent access and transition to the presentation layout.
        unsafe {
            raw.reset_command_buffer(command, vk::CommandBufferResetFlags::empty())
                .map_err(|error| backend("reset Vulkan video commands", error))?;
            raw.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|error| backend("begin Vulkan video commands", error))?;
            // The first transition must be in the acquire semaphore wait's
            // transfer-stage scope, including the barrier's source stage.
            raw.cmd_pipeline_barrier(
                command,
                transfer,
                transfer,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &init,
            );
            raw.cmd_copy_buffer_to_image(command, self.upload.buffer, source, uploaded, &[copy]);
            let source_ready = barrier(source, uploaded, ready, write, read);
            if letterboxed {
                let clear = vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                };
                raw.cmd_clear_color_image(command, image, uploaded, &clear, &[COLOR]);
                let cleared = barrier(image, uploaded, uploaded, write, write);
                raw.cmd_pipeline_barrier(
                    command,
                    transfer,
                    transfer,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[source_ready, cleared],
                );
            } else {
                raw.cmd_pipeline_barrier(
                    command,
                    transfer,
                    transfer,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[source_ready],
                );
            }
            raw.cmd_blit_image(
                command,
                source,
                ready,
                image,
                uploaded,
                &[blit],
                self.device.blit_filter,
            );
            let display = barrier(
                image,
                uploaded,
                vk::ImageLayout::PRESENT_SRC_KHR,
                write,
                empty,
            );
            raw.cmd_pipeline_barrier(
                command,
                transfer,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[display],
            );
            raw.end_command_buffer(command)
                .map_err(|error| backend("record Vulkan video commands", error))
        }
    }

    fn idle(&self) -> Result<()> {
        // SAFETY: This thread owns access to the live device and its queue.
        unsafe { self.device.raw.device_wait_idle() }
            .map_err(|error| backend("retire Vulkan video work", error))
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        let _ = self.idle();
    }
}

fn barrier(
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    prior: vk::AccessFlags,
    next: vk::AccessFlags,
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .image(image)
        .subresource_range(COLOR)
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(prior)
        .dst_access_mask(next)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
}

fn fitted_bounds(source: vk::Extent3D, target: vk::Extent2D) -> [vk::Offset3D; 2] {
    let (source_width, source_height) = (u64::from(source.width), u64::from(source.height));
    let (width, height) = (u64::from(target.width), u64::from(target.height));
    let (inner_width, inner_height) = if width * source_height > height * source_width {
        ((height * source_width / source_height).max(1), height)
    } else {
        (width, (width * source_height / source_width).max(1))
    };
    let x = (width - inner_width) / 2;
    let y = (height - inner_height) / 2;
    [
        vk::Offset3D {
            x: x as i32,
            y: y as i32,
            z: 0,
        },
        vk::Offset3D {
            x: (x + inner_width) as i32,
            y: (y + inner_height) as i32,
            z: 1,
        },
    ]
}
