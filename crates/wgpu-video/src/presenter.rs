use std::sync::{Arc, mpsc};

use playback_core::{Error, Renderer, Result, VideoData, VideoFormat, VideoFrame, VideoPlane};
use wgpu::{CurrentSurfaceTexture, TextureFormat};

use crate::{backend, picture::Picture};

pub(crate) struct Presenter {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    errors: mpsc::Receiver<String>,
    picture: Picture,
    format: VideoFormat,
    pending: Option<Vec<VideoPlane>>,
    reconfigure: bool,
    redraw: bool,
    have_frame: bool,
}

impl Presenter {
    pub fn new(
        surface: wgpu::Surface<'static>,
        instance: &wgpu::Instance,
        format: VideoFormat,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|error| {
            Error::Unsupported(format!("no compatible wgpu Vulkan adapter: {error}"))
        })?;
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| Error::Unsupported("wgpu surface configuration".into()))?;
        let capabilities = surface.get_capabilities(&adapter);
        config.format = [
            TextureFormat::Bgra8Unorm,
            TextureFormat::Rgba8Unorm,
            TextureFormat::Bgra8UnormSrgb,
            TextureFormat::Rgba8UnormSrgb,
        ]
        .into_iter()
        .find(|format| capabilities.formats.contains(format))
        .ok_or_else(|| Error::Unsupported("wgpu surface has no 8-bit SDR format".into()))?;
        config.present_mode = wgpu::PresentMode::Fifo;

        let limits = wgpu::Limits::default().using_resolution(adapter.limits());
        check_size(format.width, format.height, limits.max_texture_dimension_2d)?;
        check_size(width, height, limits.max_texture_dimension_2d)?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("Video device"),
            required_limits: limits,
            ..Default::default()
        }))
        .map_err(|error| backend("open wgpu Vulkan device", error))?;
        let (send_error, errors) = mpsc::sync_channel(1);
        let device_lost = send_error.clone();
        device.set_device_lost_callback(move |reason, message| {
            let _ = device_lost.try_send(format!("device lost ({reason:?}): {message}"));
        });
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            let _ = send_error.try_send(error.to_string());
        }));
        let picture = Picture::new(&device, format, config.format);
        let mut presenter = Self {
            surface,
            device,
            queue,
            config,
            errors,
            picture,
            format,
            pending: None,
            reconfigure: true,
            redraw: false,
            have_frame: false,
        };
        presenter.configure()?;
        Ok(presenter)
    }

    fn check_device(&self) -> Result<()> {
        if let Ok(error) = self.errors.try_recv() {
            return Err(backend("wgpu video", error));
        }
        Ok(())
    }

    fn configure(&mut self) -> Result<()> {
        if self.config.width != 0 && self.config.height != 0 {
            self.surface.configure(&self.device, &self.config);
            self.reconfigure = false;
        }
        self.check_device()
    }

    fn draw_pending(&mut self) -> Result<()> {
        let pending = self.pending.take();
        self.draw(pending.as_deref())?;
        if self.redraw {
            self.pending = pending;
        }
        Ok(())
    }

    fn draw(&mut self, planes: Option<&[VideoPlane]>) -> Result<()> {
        if self.config.width == 0 || self.config.height == 0 {
            return Ok(());
        }
        if self.reconfigure {
            self.configure()?;
        }
        let output = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(texture) => texture,
            CurrentSurfaceTexture::Suboptimal(texture) => {
                self.reconfigure = true;
                texture
            }
            CurrentSurfaceTexture::Outdated => {
                self.reconfigure = true;
                return Ok(());
            }
            CurrentSurfaceTexture::Timeout | CurrentSurfaceTexture::Occluded => return Ok(()),
            CurrentSurfaceTexture::Lost => {
                return Err(Error::Backend("wgpu presentation surface was lost".into()));
            }
            CurrentSurfaceTexture::Validation => {
                self.check_device()?;
                return Err(Error::Backend(
                    "wgpu surface texture acquisition failed validation".into(),
                ));
            }
        };
        if let Some(planes) = planes {
            self.picture.upload(&self.queue, planes)?;
            self.have_frame = true;
        }
        let view = output.texture.create_view(&Default::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Video presentation"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if self.have_frame {
                let size = output.texture.size();
                let (x, y, width, height) = aspect_fit(self.format, size.width, size.height)?;
                pass.set_viewport(x as f32, y as f32, width as f32, height as f32, 0.0, 1.0);
                pass.set_scissor_rect(x, y, width, height);
                self.picture.draw(&mut pass);
            }
        }
        self.queue.submit([encoder.finish()]);
        // wgpu reports surface loss during presentation on a later acquisition.
        self.queue.present(output);
        self.redraw = false;
        self.check_device()
    }
}

impl Renderer for Presenter {
    fn presentation_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        if frame.format != self.format {
            return Err(Error::InvalidData("wgpu video format changed".into()));
        }
        frame.validate()?;
        let VideoData::Cpu(planes) = &frame.data else {
            return Err(Error::Unsupported(
                "wgpu presentation requires CPU-visible frames".into(),
            ));
        };
        self.pending = None;
        self.redraw = true;
        self.draw(Some(planes))?;
        // A skipped draw retains only the latest CPU frame. Queue writes are
        // staged only after acquisition, when they can be submitted.
        if self.redraw {
            self.pending = Some(planes.clone());
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        check_size(width, height, self.device.limits().max_texture_dimension_2d)?;
        if (width, height) != (self.config.width, self.config.height) {
            (self.config.width, self.config.height) = (width, height);
            self.reconfigure = true;
        }
        self.redraw = true;
        self.draw_pending()
    }

    fn flush(&mut self) -> Result<()> {
        self.pending = None;
        self.have_frame = false;
        self.redraw = true;
        self.draw(None)
    }

    fn pump(&mut self) -> Result<()> {
        self.device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| backend("poll wgpu video device", error))?;
        self.check_device()?;
        if self.redraw {
            self.draw_pending()?;
        }
        Ok(())
    }
}

fn check_size(width: u32, height: u32, maximum: u32) -> Result<()> {
    if width.max(height) > maximum {
        return Err(Error::Unsupported(format!(
            "wgpu video dimensions exceed the device limit of {maximum}"
        )));
    }
    Ok(())
}

fn aspect_fit(format: VideoFormat, width: u32, height: u32) -> Result<(u32, u32, u32, u32)> {
    let invalid = || Error::InvalidData("invalid wgpu aspect-fit dimensions".into());
    if width == 0 || height == 0 || format.width == 0 || format.height == 0 {
        return Err(invalid());
    }
    let width_for_height = u64::from(height)
        .checked_mul(u64::from(format.width))
        .and_then(|value| value.checked_div(u64::from(format.height)))
        .ok_or_else(invalid)?;
    let (image_width, image_height) = if width_for_height <= u64::from(width) {
        (
            u32::try_from(width_for_height)
                .map_err(|_| invalid())?
                .max(1),
            height,
        )
    } else {
        let height_for_width = u64::from(width)
            .checked_mul(u64::from(format.height))
            .and_then(|value| value.checked_div(u64::from(format.width)))
            .ok_or_else(invalid)?;
        (
            width,
            u32::try_from(height_for_width)
                .map_err(|_| invalid())?
                .max(1),
        )
    };
    Ok((
        width.checked_sub(image_width).ok_or_else(invalid)? / 2,
        height.checked_sub(image_height).ok_or_else(invalid)? / 2,
        image_width,
        image_height,
    ))
}
