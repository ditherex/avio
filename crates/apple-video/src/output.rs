use std::borrow::Cow;
use std::ptr::NonNull;

use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSError, NSString};
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat,
    MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSize, MTLStorageMode, MTLStoreAction,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::CAMetalDrawable;
use playback_core::{
    ColorMatrix, ColorRange, Error, PixelFormat, Renderer, Result, VideoData, VideoFormat,
    VideoFrame, VideoPlane,
};

use crate::valid_dimensions;
use crate::window::Window;

type Device = ProtocolObject<dyn MTLDevice>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub(super) struct MetalOutput {
    window: Window,
    device: Retained<Device>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    rgb: Pipeline,
    planar: Pipeline,
    nv12: Pipeline,
    picture: Option<Picture>,
    redraw: bool,
}

impl MetalOutput {
    pub(super) fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        check_dimensions(width, height)?;
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            Error::InvalidState("Metal window must be created on the macOS main thread".into())
        })?;
        autoreleasepool(|_| {
            let device = MTLCreateSystemDefaultDevice()
                .ok_or_else(|| Error::Backend("no Metal device is available".into()))?;
            let queue = device
                .newCommandQueue()
                .ok_or_else(|| Error::Backend("create the Metal command queue".into()))?;
            let source = NSString::from_str(include_str!("video.metal"));
            let library = device
                .newLibraryWithSource_options_error(&source, None)
                .map_err(|error| metal_error("compile the video shaders", &error))?;
            let rgb = create_pipeline(&device, &library, "packed_rgb")?;
            let planar = create_pipeline(&device, &library, "planar_yuv")?;
            let nv12 = create_pipeline(&device, &library, "nv12_yuv")?;
            let window = Window::new(mtm, width, height, title, &device)?;
            Ok(Self {
                window,
                device,
                queue,
                rgb,
                planar,
                nv12,
                picture: None,
                redraw: false,
            })
        })
    }

    fn upload(&mut self, frame: &VideoFrame) -> Result<()> {
        frame.validate()?;
        check_dimensions(frame.format.width, frame.format.height)?;
        let VideoData::Cpu(planes) = &frame.data else {
            return Err(Error::Unsupported("Metal requires CPU video frames".into()));
        };
        let formats: &[_] = match frame.format.pixel_format {
            PixelFormat::Rgba8 => &[(MTLPixelFormat::RGBA8Unorm, 4)],
            PixelFormat::Bgra8 => &[(MTLPixelFormat::BGRA8Unorm, 4)],
            PixelFormat::Yuv420p => &[
                (MTLPixelFormat::R8Unorm, 1),
                (MTLPixelFormat::R8Unorm, 1),
                (MTLPixelFormat::R8Unorm, 1),
            ],
            PixelFormat::Nv12 => &[(MTLPixelFormat::R8Unorm, 1), (MTLPixelFormat::RG8Unorm, 2)],
        };
        if self.picture.as_ref().is_none_or(|picture| {
            let old = picture.format;
            old.width != frame.format.width
                || old.height != frame.format.height
                || old.pixel_format != frame.format.pixel_format
        }) {
            let textures = planes
                .iter()
                .zip(formats)
                .map(|(plane, &(format, _))| allocate_texture(&self.device, plane, format))
                .collect::<Result<Vec<_>>>()?;
            self.picture = Some(Picture {
                format: frame.format,
                textures,
            });
        }
        let picture = self.picture.as_mut().expect("picture textures allocated");
        for ((plane, texture), &(_, bytes_per_pixel)) in
            planes.iter().zip(&picture.textures).zip(formats)
        {
            upload_plane(plane, texture, bytes_per_pixel)?;
        }
        picture.format = frame.format;
        self.redraw = true;
        Ok(())
    }

    fn draw_if_needed(&mut self) -> Result<()> {
        if !self.window.is_visible() {
            return Ok(());
        }
        self.redraw |= self.window.update_drawable_size();
        if !self.redraw {
            return Ok(());
        }
        let Some(drawable) = self.window.layer.nextDrawable() else {
            return Ok(());
        };
        let target = drawable.texture();
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: Attachment zero always exists in a Metal render pass descriptor.
        let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(&target));
        color.setLoadAction(MTLLoadAction::Clear);
        color.setStoreAction(MTLStoreAction::Store);
        color.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        });
        let commands = self
            .queue
            .commandBuffer()
            .ok_or_else(|| Error::Backend("create a Metal command buffer".into()))?;
        let encoder = commands
            .renderCommandEncoderWithDescriptor(&pass)
            .ok_or_else(|| Error::Backend("create a Metal render encoder".into()))?;
        if let Some(picture) = &self.picture {
            let pipeline = match picture.format.pixel_format {
                PixelFormat::Rgba8 | PixelFormat::Bgra8 => &self.rgb,
                PixelFormat::Yuv420p => &self.planar,
                PixelFormat::Nv12 => &self.nv12,
            };
            encoder.setRenderPipelineState(pipeline);
            encoder.setViewport(fit(
                picture.format,
                target.width() as f64,
                target.height() as f64,
            ));
            for (index, texture) in picture.textures.iter().enumerate() {
                // SAFETY: Each pipeline declares the matching texture slots for its format.
                // All textures belong to this device and are alive until command completion.
                unsafe { encoder.setFragmentTexture_atIndex(Some(texture), index) };
            }
            if matches!(
                picture.format.pixel_format,
                PixelFormat::Yuv420p | PixelFormat::Nv12
            ) {
                let uniforms = conversion(picture.format.matrix, picture.format.range);
                // SAFETY: Metal copies the eight floats from this stack array during the call.
                // Both YUV shaders declare a matching conversion structure in buffer slot zero.
                unsafe {
                    encoder.setFragmentBytes_length_atIndex(
                        NonNull::from(&uniforms).cast(),
                        size_of_val(&uniforms),
                        0,
                    );
                }
            }
            // SAFETY: The pipeline uses a vertex-ID-only shader with exactly three vertices
            // and all the fragment resources for the selected format are bound.
            unsafe {
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3)
            };
        }
        encoder.endEncoding();
        commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
        commands.commit();
        commands.waitUntilCompleted();
        if let Some(error) = commands.error() {
            return Err(metal_error("present a Metal frame", &error));
        }
        if commands.status() != MTLCommandBufferStatus::Completed {
            return Err(Error::Backend(
                "Metal did not complete the presentation".into(),
            ));
        }
        self.redraw = false;
        Ok(())
    }
}

impl Renderer for MetalOutput {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        autoreleasepool(|_| {
            self.upload(frame)?;
            self.draw_if_needed()
        })
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        check_dimensions(width, height)?;
        autoreleasepool(|_| {
            self.window.resize(width, height);
            self.draw_if_needed()
        })
    }

    fn flush(&mut self) -> Result<()> {
        self.picture = None;
        self.redraw = true;
        // The next pump or frame replaces the last displayed image.
        Ok(())
    }

    fn pump(&mut self) -> Result<()> {
        autoreleasepool(|_| {
            self.window.pump()?;
            self.draw_if_needed()
        })
    }
}

struct Picture {
    format: VideoFormat,
    textures: Vec<Texture>,
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if !valid_dimensions(width, height) {
        return Err(Error::Unsupported(format!(
            "unsupported Metal dimensions {width} × {height}"
        )));
    }
    Ok(())
}

fn create_pipeline(
    device: &Device,
    library: &ProtocolObject<dyn MTLLibrary>,
    fragment: &str,
) -> Result<Pipeline> {
    let descriptor = MTLRenderPipelineDescriptor::new();
    let function = |name| {
        library
            .newFunctionWithName(&NSString::from_str(name))
            .ok_or_else(|| Error::Backend(format!("Metal shader {name} is missing")))
    };
    let vertex = function("playback_vertex")?;
    let fragment = function(fragment)?;
    descriptor.setVertexFunction(Some(&vertex));
    descriptor.setFragmentFunction(Some(&fragment));
    // SAFETY: Attachment zero always exists in a Metal pipeline descriptor.
    let color = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .map_err(|error| metal_error("create the Metal render pipeline", &error))
}

fn allocate_texture(
    device: &Device,
    plane: &VideoPlane,
    format: MTLPixelFormat,
) -> Result<Texture> {
    // SAFETY: The validated plane dimensions are positive and fit the maximum texture
    // extent. The requested format is a supported, uncompressed CPU upload format.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format,
            plane.width as usize,
            plane.height as usize,
            false,
        )
    };
    descriptor.setStorageMode(if device.hasUnifiedMemory() {
        MTLStorageMode::Shared
    } else {
        MTLStorageMode::Managed
    });
    descriptor.setUsage(MTLTextureUsage::ShaderRead);
    device
        .newTextureWithDescriptor(&descriptor)
        .ok_or_else(|| Error::Backend("allocate a Metal video texture".into()))
}

fn upload_plane(plane: &VideoPlane, texture: &Texture, bytes_per_pixel: usize) -> Result<()> {
    let row_bytes = plane.width as usize * bytes_per_pixel;
    let bytes = if plane.stride == row_bytes {
        Cow::Borrowed(plane.bytes.as_slice())
    } else {
        let mut packed = Vec::new();
        packed
            .try_reserve_exact(row_bytes * plane.height as usize)
            .map_err(|error| {
                Error::Backend(format!("allocate tight Metal upload rows: {error}"))
            })?;
        for row in 0..plane.height as usize {
            let start = row * plane.stride;
            packed.extend_from_slice(&plane.bytes[start..start + row_bytes]);
        }
        Cow::Owned(packed)
    };
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: plane.width as usize,
            height: plane.height as usize,
            depth: 1,
        },
    };
    // SAFETY: The validated plane and optional row packing provide all bytes in the
    // specified region. The texture matches the plane format and size, has a single
    // mip level, and the previous command has finished using it. Metal copies the
    // bytes during replaceRegion.
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::from(bytes.as_ref()).cast(),
            row_bytes,
        );
    }
    Ok(())
}

fn fit(format: VideoFormat, width: f64, height: f64) -> MTLViewport {
    let source_width = f64::from(format.width);
    let source_height = f64::from(format.height);
    let scale = (width / source_width).min(height / source_height);
    let fit_width = source_width * scale;
    let fit_height = source_height * scale;
    MTLViewport {
        originX: (width - fit_width) / 2.0,
        originY: (height - fit_height) / 2.0,
        width: fit_width,
        height: fit_height,
        znear: 0.0,
        zfar: 1.0,
    }
}

fn conversion(matrix: ColorMatrix, range: ColorRange) -> [f32; 8] {
    let (kr, kb) = match matrix {
        ColorMatrix::Bt601 => (0.299, 0.114),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
        ColorMatrix::Bt2020 => (0.2627, 0.0593),
    };
    let (y_offset, y_scale, c_scale) = match range {
        ColorRange::Limited => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
        ColorRange::Full => (0.0, 1.0, 1.0),
    };
    let kg = 1.0 - kr - kb;
    let red = 2.0 * (1.0 - kr);
    let blue = 2.0 * (1.0 - kb);
    [
        y_offset,
        y_scale,
        c_scale,
        0.0,
        red,
        kb * blue / kg,
        kr * red / kg,
        blue,
    ]
}

fn metal_error(operation: &str, error: &NSError) -> Error {
    Error::Backend(format!("{operation}: {}", error.localizedDescription()))
}
