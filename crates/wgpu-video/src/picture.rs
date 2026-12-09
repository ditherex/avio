use playback_core::{ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoPlane};
use wgpu::{Device, Extent3d, Queue, Texture, TextureFormat};

pub(crate) struct Picture {
    textures: Vec<Texture>,
    pipeline: wgpu::RenderPipeline,
    bindings: wgpu::BindGroup,
}

impl Picture {
    pub fn new(
        device: &Device,
        format: playback_core::VideoFormat,
        output_format: TextureFormat,
    ) -> Self {
        use TextureFormat::{Bgra8Unorm, R8Unorm, Rg8Unorm, Rgba8Unorm};

        let (fragment, plane_formats): (_, &[_]) = match format.pixel_format {
            PixelFormat::Yuv420p => ("planar", &[R8Unorm, R8Unorm, R8Unorm]),
            PixelFormat::Nv12 => ("nv12", &[R8Unorm, Rg8Unorm]),
            PixelFormat::Rgba8 => ("packed", &[Rgba8Unorm]),
            PixelFormat::Bgra8 => ("packed", &[Bgra8Unorm]),
        };
        let textures: Vec<_> = plane_formats
            .iter()
            .enumerate()
            .map(|(index, &plane_format)| {
                let size = if index == 0 {
                    (format.width, format.height)
                } else {
                    (format.width.div_ceil(2), format.height.div_ceil(2))
                };
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("Video plane"),
                    size: extent(size.0, size.1),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    texture_binding_view_dimension: None,
                    format: plane_format,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            })
            .collect();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Video presentation"),
            source: wgpu::ShaderSource::Wgsl(include_str!("picture.wgsl").into()),
        });
        let (kr, kb) = match format.matrix {
            ColorMatrix::Bt601 => (0.299, 0.114),
            ColorMatrix::Bt709 => (0.2126, 0.0722),
            ColorMatrix::Bt2020 => (0.2627, 0.0593),
        };
        let (y_offset, y_scale, chroma_scale) = match format.range {
            ColorRange::Limited => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0.0, 1.0, 1.0),
        };
        let output_srgb = matches!(
            output_format,
            TextureFormat::Bgra8UnormSrgb | TextureFormat::Rgba8UnormSrgb
        );
        let constants = [
            ("output_srgb", f64::from(u8::from(output_srgb))),
            ("kr", kr),
            ("kb", kb),
            ("y_offset", y_offset),
            ("y_scale", y_scale),
            ("chroma_scale", chroma_scale),
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Video presentation"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(fragment),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    ..Default::default()
                },
                targets: &[Some(output_format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let views: Vec<_> = textures
            .iter()
            .map(|texture| texture.create_view(&Default::default()))
            .collect();
        let entries: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(binding, view)| wgpu::BindGroupEntry {
                binding: binding as u32,
                resource: wgpu::BindingResource::TextureView(view),
            })
            .collect();
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Video planes"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        Self {
            textures,
            pipeline,
            bindings,
        }
    }

    pub fn upload(&self, queue: &Queue, planes: &[VideoPlane]) -> Result<()> {
        for (texture, plane) in self.textures.iter().zip(planes) {
            let bytes_per_row =
                if plane.height > 1 {
                    Some(u32::try_from(plane.stride).map_err(|_| {
                        Error::InvalidData("video stride exceeds wgpu limit".into())
                    })?)
                } else {
                    None
                };
            queue.write_texture(
                texture.as_image_copy(),
                &plane.bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row,
                    rows_per_image: None,
                },
                texture.size(),
            );
        }
        Ok(())
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bindings, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn extent(width: u32, height: u32) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}
